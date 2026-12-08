use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use harness_core::{
    ActionKind, ApprovalRecord, Capability, HarnessError, PolicyDecision, PolicyEngine,
    PolicyRequest, ProjectId, Result, Role, SafePathPattern, Sha256Digest, TicketScope,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::profiles::RoleProfile;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyLayer {
    pub allowed_capabilities: Option<BTreeSet<Capability>>,
    pub denied_capabilities: BTreeSet<Capability>,
    pub allowed_tools: Option<BTreeSet<String>>,
    pub denied_tools: BTreeSet<String>,
    pub allowed_command_profiles: Option<BTreeSet<String>>,
}

/// Optional trusted runtime scope context for a ticket/session.
#[derive(Debug, Clone, Default)]
pub struct PolicyContext {
    pub ticket_scope: Option<TicketScope>,
    pub adapter_capabilities: Option<BTreeSet<Capability>>,
    pub effective_role_scope: Option<Role>,
    pub active_policy_revision: u32,
}

#[derive(Debug, Clone)]
pub struct DefaultPolicyEngine {
    profiles: BTreeMap<Role, RoleProfile>,
    operator_policy: PolicyLayer,
    project_policies: BTreeMap<ProjectId, PolicyLayer>,
    context_by_project: BTreeMap<ProjectId, PolicyContext>,
}

impl DefaultPolicyEngine {
    pub fn with_defaults() -> Result<Self> {
        Ok(Self {
            profiles: RoleProfile::load_embedded_defaults()?,
            operator_policy: PolicyLayer::default(),
            project_policies: BTreeMap::new(),
            context_by_project: BTreeMap::new(),
        })
    }

    pub fn set_operator_policy(&mut self, layer: PolicyLayer) {
        self.operator_policy = layer;
    }

    pub fn set_project_policy(&mut self, project_id: ProjectId, layer: PolicyLayer) {
        self.project_policies.insert(project_id, layer);
    }

    pub fn set_project_context(&mut self, project_id: ProjectId, ctx: PolicyContext) {
        self.context_by_project.insert(project_id, ctx);
    }

    pub fn role_profile(&self, role: Role) -> Option<&RoleProfile> {
        self.profiles.get(&role)
    }

    pub fn with_override_profile(mut self, profile: RoleProfile) -> Self {
        self.profiles.insert(profile.role, profile);
        self
    }

    /// Computes canonical SHA-256 digest of JSON values with recursively sorted keys.
    pub fn canonical_json_digest(val: &Value) -> Sha256Digest {
        let canonical = canonicalize_json(val);
        let serialized = serde_json::to_vec(&canonical).unwrap_or_default();
        Sha256Digest::from_bytes(&serialized)
    }

    pub fn is_protected_path(path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        let protected_prefixes = [
            ".git/",
            ".harness/",
            "config/roles/",
            "config/mcp/",
            "to-create/requests/",
            "to-create/examples/",
        ];
        if lower == ".git"
            || lower == ".harness"
            || protected_prefixes.iter().any(|p| lower.starts_with(p))
        {
            return true;
        }
        let filename = lower.rsplit('/').next().unwrap_or(&lower);
        filename == ".env"
            || filename.starts_with(".env.")
            || filename.ends_with(".pem")
            || filename.ends_with(".key")
            || filename.contains("secret")
            || filename.contains("credentials")
    }

    fn effective_profile(
        &self,
        req: &PolicyRequest,
        ctx: Option<&PolicyContext>,
    ) -> Result<&RoleProfile> {
        // God Mode direct actions can only use an explicit, narrow effective-role scope,
        // and never escalate into unrestricted capabilities.
        let effective_role = match (req.role, ctx.and_then(|c| c.effective_role_scope)) {
            (Role::GodMode, Some(scoped)) if scoped != Role::GodMode => scoped,
            (role, _) => role,
        };
        self.profiles.get(&effective_role).ok_or_else(|| {
            HarnessError::PolicyDenied(format!("missing profile for role {effective_role}"))
        })
    }

    fn check_capability(
        &self,
        req: &PolicyRequest,
        profile: &RoleProfile,
        project_layer: Option<&PolicyLayer>,
        ctx: Option<&PolicyContext>,
    ) -> std::result::Result<(), (String, String)> {
        let cap = req.required_capability;

        // Unconditional safety invariant: automatic production deployment is never permitted.
        if cap == Capability::DeployProduction {
            return Err((
                "DENY_AUTO_PRODUCTION_DEPLOY".into(),
                "automatic production deployment is unconditionally forbidden by OhMyFAVE policy"
                    .into(),
            ));
        }

        // Explicit denies always win over any allow.
        if self.operator_policy.denied_capabilities.contains(&cap) {
            return Err((
                "DENY_OPERATOR_POLICY".into(),
                format!("capability {cap:?} denied by operator policy"),
            ));
        }
        if let Some(proj) = project_layer
            && proj.denied_capabilities.contains(&cap)
        {
            return Err((
                "DENY_PROJECT_POLICY".into(),
                format!("capability {cap:?} denied by project policy"),
            ));
        }
        if profile.denied_capabilities.contains(&cap) {
            return Err((
                "DENY_ROLE_POLICY".into(),
                format!(
                    "capability {cap:?} explicitly denied for role {}",
                    profile.role
                ),
            ));
        }

        // Intersection of allowed capabilities across layers.
        if let Some(allowed) = &self.operator_policy.allowed_capabilities
            && !allowed.contains(&cap)
        {
            return Err((
                "DENY_NOT_IN_OPERATOR_ALLOW".into(),
                format!("capability {cap:?} not allowed by operator policy"),
            ));
        }
        if let Some(proj) = project_layer
            && let Some(allowed) = &proj.allowed_capabilities
            && !allowed.contains(&cap)
        {
            return Err((
                "DENY_NOT_IN_PROJECT_ALLOW".into(),
                format!("capability {cap:?} not allowed by project policy"),
            ));
        }
        if !profile.allowed_capabilities.contains(&cap) {
            return Err((
                "DENY_CAPABILITY_MISSING".into(),
                format!("role {} lacks capability {cap:?}", profile.role),
            ));
        }
        if let Some(adapter_caps) = ctx.and_then(|c| c.adapter_capabilities.as_ref())
            && !adapter_caps.contains(&cap)
        {
            return Err((
                "DENY_ADAPTER_CAPABILITY".into(),
                format!("adapter does not allow capability {cap:?}"),
            ));
        }
        Ok(())
    }

    fn verify_approval(
        req: &PolicyRequest,
        approval: Option<&ApprovalRecord>,
    ) -> std::result::Result<(), (String, String)> {
        let Some(apr) = approval else {
            return Err((
                "NEEDS_APPROVAL".into(),
                format!(
                    "operation {:?} requires explicit human approval",
                    req.required_capability
                ),
            ));
        };
        let Some(req_apr_id) = &req.approval_id else {
            return Err((
                "DENY_APPROVAL_ID_MISSING".into(),
                "request did not reference an approval ID".into(),
            ));
        };
        if &apr.id != req_apr_id {
            return Err((
                "DENY_APPROVAL_MISMATCH".into(),
                "approval ID does not match request".into(),
            ));
        }
        if apr.actor.eq_ignore_ascii_case("model") || apr.actor.starts_with("agent:") {
            return Err((
                "DENY_MODEL_FORGED_APPROVAL".into(),
                "model-generated approvals are never accepted".into(),
            ));
        }
        if apr.project_id != req.project_id {
            return Err((
                "DENY_APPROVAL_PROJECT_MISMATCH".into(),
                "approval belongs to another project".into(),
            ));
        }
        if apr.consumed_at.is_some() {
            return Err((
                "DENY_APPROVAL_REPLAY".into(),
                "approval has already been consumed".into(),
            ));
        }
        if apr.expires_at < Utc::now() {
            return Err((
                "DENY_APPROVAL_EXPIRED".into(),
                "approval has expired".into(),
            ));
        }
        if apr.nonce.trim().len() < 8 {
            return Err((
                "DENY_APPROVAL_INVALID_NONCE".into(),
                "approval nonce is missing or too short".into(),
            ));
        }
        if apr.canonical_arg_digest != req.arg_digest {
            return Err((
                "DENY_APPROVAL_DIGEST_MISMATCH".into(),
                "approval argument digest does not match request arguments".into(),
            ));
        }
        Ok(())
    }
}

impl PolicyEngine for DefaultPolicyEngine {
    fn evaluate(
        &self,
        req: &PolicyRequest,
        approval: Option<&ApprovalRecord>,
    ) -> Result<PolicyDecision> {
        let ctx = self.context_by_project.get(&req.project_id);
        if let Some(c) = ctx
            && c.active_policy_revision > 0
            && req.policy_revision != c.active_policy_revision
        {
            return Ok(PolicyDecision::Deny {
                reason_code: "DENY_STALE_POLICY_REVISION".into(),
                reason: format!(
                    "request policy revision {} != active {}",
                    req.policy_revision, c.active_policy_revision
                ),
            });
        }

        let profile = match self.effective_profile(req, ctx) {
            Ok(p) => p,
            Err(e) => {
                return Ok(PolicyDecision::Deny {
                    reason_code: "DENY_INVALID_ROLE".into(),
                    reason: e.to_string(),
                });
            }
        };
        let proj_layer = self.project_policies.get(&req.project_id);

        if let Err((code, reason)) = self.check_capability(req, profile, proj_layer, ctx) {
            return Ok(PolicyDecision::Deny {
                reason_code: code,
                reason,
            });
        }

        match &req.action {
            ActionKind::ToolCall { tool_name, .. } => {
                if self.operator_policy.denied_tools.contains(tool_name)
                    || proj_layer
                        .map(|p| p.denied_tools.contains(tool_name))
                        .unwrap_or(false)
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_TOOL_BLACKLISTED".into(),
                        reason: format!("tool '{tool_name}' is denied by policy"),
                    });
                }
                if !profile.allowed_tools.contains(tool_name) {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_UNKNOWN_OR_FORBIDDEN_TOOL".into(),
                        reason: format!(
                            "tool '{tool_name}' not permitted for role {}",
                            profile.role
                        ),
                    });
                }
                if let Some(allowed) = &self.operator_policy.allowed_tools
                    && !allowed.contains(tool_name)
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_TOOL_OPERATOR_FILTER".into(),
                        reason: format!("tool '{tool_name}' excluded by operator allowlist"),
                    });
                }
                if let Some(proj) = proj_layer
                    && let Some(allowed) = &proj.allowed_tools
                    && !allowed.contains(tool_name)
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_TOOL_PROJECT_FILTER".into(),
                        reason: format!("tool '{tool_name}' excluded by project allowlist"),
                    });
                }
            }
            ActionKind::ReadPath { path } => {
                if Self::is_protected_path(path.as_str())
                    && !matches!(req.required_capability, Capability::ReadPlanningInputs)
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_PROTECTED_PATH".into(),
                        reason: format!("cannot read protected path '{}'", path),
                    });
                }
                if let Some(scope) = ctx.and_then(|c| c.ticket_scope.as_ref()) {
                    let in_read = scope
                        .read_paths
                        .iter()
                        .any(|pat| pat.matches(path.as_str()));
                    let in_write = scope
                        .write_paths
                        .iter()
                        .any(|pat| pat.matches(path.as_str()));
                    if !scope.read_paths.is_empty() && !in_read && !in_write {
                        return Ok(PolicyDecision::Deny {
                            reason_code: "DENY_READ_OUT_OF_SCOPE".into(),
                            reason: format!("read path '{}' outside ticket scope", path),
                        });
                    }
                }
            }
            ActionKind::WritePath { path } => {
                if Self::is_protected_path(path.as_str()) {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_PROTECTED_PATH".into(),
                        reason: format!("writes to protected path '{}' are forbidden", path),
                    });
                }
                if !profile
                    .allowed_write_globs
                    .iter()
                    .any(|g| g.matches(path.as_str()))
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_ROLE_WRITE_SCOPE".into(),
                        reason: format!(
                            "role {} cannot write to '{}'",
                            profile.role,
                            path.as_str()
                        ),
                    });
                }
                if let Some(scope) = ctx.and_then(|c| c.ticket_scope.as_ref())
                    && !scope
                        .write_paths
                        .iter()
                        .any(|pat| pat.matches(path.as_str()))
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_TICKET_WRITE_SCOPE".into(),
                        reason: format!("write path '{}' outside ticket write_paths", path),
                    });
                }
            }
            ActionKind::RunCommandProfile {
                profile: cmd_profile,
            } => {
                if !profile.allowed_command_profiles.contains(cmd_profile) {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_COMMAND_PROFILE".into(),
                        reason: format!(
                            "command profile '{cmd_profile}' not allowed for role {}",
                            profile.role
                        ),
                    });
                }
                if let Some(allowed) = &self.operator_policy.allowed_command_profiles
                    && !allowed.contains(cmd_profile)
                {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_COMMAND_OPERATOR_FILTER".into(),
                        reason: format!("command profile '{cmd_profile}' excluded by operator"),
                    });
                }
            }
            ActionKind::McpInvoke {
                tool_name,
                resource_uri,
                ..
            } => {
                if !profile.allowed_tools.contains(tool_name) {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_MCP_TOOL".into(),
                        reason: format!("MCP tool '{tool_name}' not allowed for {}", profile.role),
                    });
                }
                if let Some(uri) = resource_uri {
                    // Reject path traversal or private file URIs outside relative workspace paths.
                    if uri.contains("..")
                        || uri.starts_with("file:///etc")
                        || uri.starts_with("file:///C:")
                        || uri.contains(".env")
                        || uri.contains(".git")
                    {
                        return Ok(PolicyDecision::Deny {
                            reason_code: "DENY_MCP_RESOURCE_URI".into(),
                            reason: format!("forbidden MCP resource URI '{uri}'"),
                        });
                    }
                    if let Ok(rel) = SafePathPattern::new(uri.trim_start_matches("workspace://"))
                        && Self::is_protected_path(rel.as_str())
                    {
                        return Ok(PolicyDecision::Deny {
                            reason_code: "DENY_MCP_PROTECTED_RESOURCE".into(),
                            reason: format!("forbidden protected resource '{uri}'"),
                        });
                    }
                }
            }
            ActionKind::GitHubSync { .. } | ActionKind::CreateDraftPr { .. } => {}
            ActionKind::DelegateRole { target_role, .. } => {
                if !profile.can_spawn_specialists {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_DELEGATION".into(),
                        reason: format!("role {} cannot delegate", profile.role),
                    });
                }
                // Prevent recursive God Mode spawning.
                if *target_role == Role::GodMode {
                    return Ok(PolicyDecision::Deny {
                        reason_code: "DENY_RECURSIVE_GOD_MODE".into(),
                        reason: "recursive god-mode spawning is forbidden".into(),
                    });
                }
            }
        }

        if profile.requires_approval.contains(&req.required_capability)
            && let Err((code, reason)) = Self::verify_approval(req, approval)
        {
            if code == "NEEDS_APPROVAL" {
                return Ok(PolicyDecision::NeedsApproval {
                    reason_code: code,
                    reason,
                    scope_digest: req.arg_digest.clone(),
                });
            }
            return Ok(PolicyDecision::Deny {
                reason_code: code,
                reason,
            });
        }

        Ok(PolicyDecision::Allow {
            reason_code: "ALLOW_POLICY_CHECK".into(),
        })
    }
}

fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut sorted: Vec<(&String, &Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}
