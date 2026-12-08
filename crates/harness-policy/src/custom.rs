use std::collections::BTreeSet;

use harness_core::{
    ActionKind, Capability, HarnessError, PolicyDecision, PolicyEngine, PolicyRequest, ProjectId,
    Result, Role, RunId, SafePathPattern, SessionId, Sha256Digest,
};
use serde::{Deserialize, Serialize};

use crate::engine::DefaultPolicyEngine;
use crate::profiles::RoleProfile;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolePolicyTestCase {
    pub name: String,
    pub required_capability: Capability,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub write_path: Option<SafePathPattern>,
    pub expected_allow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomRoleSpec {
    pub schema_version: u32,
    pub name: String,
    pub inherits_from: Role,
    pub description: String,
    pub allowed_capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub denied_capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub requires_approval: BTreeSet<Capability>,
    #[serde(default)]
    pub allowed_tools: BTreeSet<String>,
    #[serde(default)]
    pub allowed_write_globs: Vec<SafePathPattern>,
    #[serde(default)]
    pub allowed_command_profiles: BTreeSet<String>,
    #[serde(default)]
    pub can_spawn_specialists: bool,
    pub policy_tests: Vec<RolePolicyTestCase>,
}

impl CustomRoleSpec {
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        toml::from_str(raw)
            .map_err(|e| HarnessError::Validation(format!("invalid custom role TOML: {e}")))
    }

    /// Validates strict non-escalation against `inherits_from` and runs the mandatory pre-enable
    /// positive/negative policy test suite before compiling an active `RoleProfile`.
    pub fn validate_and_compile(&self) -> Result<RoleProfile> {
        if self.schema_version != 1 {
            return Err(HarnessError::Validation(format!(
                "unsupported custom role schema_version {}; expected 1",
                self.schema_version
            )));
        }
        validate_custom_role_name(&self.name)?;
        if self.description.trim().is_empty() {
            return Err(HarnessError::Validation(
                "custom role description must not be empty".into(),
            ));
        }

        let defaults = RoleProfile::load_embedded_defaults()?;
        let parent = defaults.get(&self.inherits_from).ok_or_else(|| {
            HarnessError::NotFound(format!(
                "parent role profile '{}' missing",
                self.inherits_from
            ))
        })?;

        if self.can_spawn_specialists && !parent.can_spawn_specialists {
            return Err(HarnessError::PolicyDenied(format!(
                "custom role '{}' cannot escalate can_spawn_specialists over '{}'",
                self.name, self.inherits_from
            )));
        }

        for cap in &self.allowed_capabilities {
            if !parent.allowed_capabilities.contains(cap)
                || parent.denied_capabilities.contains(cap)
            {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' cannot grant capability {:?} absent or denied in parent '{}'",
                    self.name, cap, self.inherits_from
                )));
            }
            if self.denied_capabilities.contains(cap) {
                return Err(HarnessError::Validation(format!(
                    "custom role '{}' lists {:?} in both allowed and denied",
                    self.name, cap
                )));
            }
            if parent.requires_approval.contains(cap) && !self.requires_approval.contains(cap) {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' cannot strip requires_approval for {:?}",
                    self.name, cap
                )));
            }
        }

        for tool in &self.allowed_tools {
            if !parent.allowed_tools.contains(tool) {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' cannot grant tool '{}' absent from parent '{}'",
                    self.name, tool, self.inherits_from
                )));
            }
        }

        for prof in &self.allowed_command_profiles {
            if !parent.allowed_command_profiles.contains(prof) {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' cannot grant command profile '{}' absent from parent '{}'",
                    self.name, prof, self.inherits_from
                )));
            }
        }

        if !self.allowed_write_globs.is_empty() && parent.allowed_write_globs.is_empty() {
            return Err(HarnessError::PolicyDenied(format!(
                "custom role '{}' cannot add write globs onto read-only parent '{}'",
                self.name, self.inherits_from
            )));
        }
        for glob in &self.allowed_write_globs {
            let trimmed = glob.as_str().trim_end_matches("/**");
            if DefaultPolicyEngine::is_protected_path(trimmed)
                || trimmed.starts_with("config/policy")
            {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' cannot allow protected path glob '{}'",
                    self.name, glob
                )));
            }
            let covered_by_parent = parent
                .allowed_write_globs
                .iter()
                .any(|p| glob_narrowed_by_parent(glob.as_str(), p.as_str()));
            if !covered_by_parent {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' write glob '{}' widens parent '{}'",
                    self.name, glob, self.inherits_from
                )));
            }
        }

        let mut merged_denied = parent.denied_capabilities.clone();
        merged_denied.extend(self.denied_capabilities.iter().copied());

        let compiled = RoleProfile {
            role: self.inherits_from,
            description: self.description.clone(),
            allowed_capabilities: self.allowed_capabilities.clone(),
            denied_capabilities: merged_denied,
            requires_approval: self.requires_approval.clone(),
            allowed_tools: self.allowed_tools.clone(),
            allowed_write_globs: self.allowed_write_globs.clone(),
            allowed_command_profiles: self.allowed_command_profiles.clone(),
            can_spawn_specialists: self.can_spawn_specialists,
        };

        self.run_pre_enable_policy_tests(&compiled)?;
        Ok(compiled)
    }

    fn run_pre_enable_policy_tests(&self, compiled: &RoleProfile) -> Result<()> {
        let has_positive = self.policy_tests.iter().any(|t| t.expected_allow);
        let has_negative = self.policy_tests.iter().any(|t| !t.expected_allow);
        if !has_positive || !has_negative {
            return Err(HarnessError::PolicyDenied(format!(
                "custom role '{}' must define at least one positive allow and one negative deny pre-enable policy test",
                self.name
            )));
        }

        let engine = DefaultPolicyEngine::with_defaults()?.with_override_profile(compiled.clone());
        let proj = ProjectId::new("proj-custom-role-test")?;
        let run_id = RunId::new("run-custom-role-test")?;
        let session_id = SessionId::new("sess-custom-role-test")?;

        for case in &self.policy_tests {
            let action = if let Some(ref tool) = case.tool_name {
                ActionKind::ToolCall {
                    tool_name: tool.clone(),
                    is_indirect: false,
                }
            } else if let Some(ref wp) = case.write_path {
                ActionKind::WritePath { path: wp.clone() }
            } else {
                ActionKind::ToolCall {
                    tool_name: "read_file".into(),
                    is_indirect: false,
                }
            };

            let req = PolicyRequest {
                project_id: proj.clone(),
                run_id: run_id.clone(),
                session_id: session_id.clone(),
                role: self.inherits_from,
                ticket_id: None,
                policy_revision: 0,
                required_capability: case.required_capability,
                action,
                arg_digest: Sha256Digest::from_bytes(case.name.as_bytes()),
                approval_id: None,
            };

            let decision = engine.evaluate(&req, None)?;
            let actual_allow = matches!(decision, PolicyDecision::Allow { .. });
            if actual_allow != case.expected_allow {
                return Err(HarnessError::PolicyDenied(format!(
                    "custom role '{}' pre-enable policy test '{}' failed: expected allow={}, got {:?}",
                    self.name, case.name, case.expected_allow, decision
                )));
            }
        }
        Ok(())
    }
}

fn validate_custom_role_name(name: &str) -> Result<()> {
    if !(2..=48).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(HarnessError::Validation(format!(
            "invalid custom role slug '{name}'"
        )));
    }
    if Role::ALL.iter().any(|r| r.as_str() == name) {
        return Err(HarnessError::Validation(format!(
            "custom role '{name}' cannot shadow built-in role"
        )));
    }
    Ok(())
}

fn glob_narrowed_by_parent(child: &str, parent: &str) -> bool {
    if child == parent {
        return true;
    }
    let parent_prefix = parent.trim_end_matches("/**");
    let child_prefix = child.trim_end_matches("/**");
    child_prefix == parent_prefix || child_prefix.starts_with(&format!("{parent_prefix}/"))
}
