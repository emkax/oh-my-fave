use std::collections::{BTreeMap, BTreeSet};

use harness_core::{Capability, HarnessError, Result, Role};
use serde::{Deserialize, Serialize};

use crate::profiles::RoleProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowPhase {
    Intake,
    Plan,
    Implement,
    Verify,
    Review,
    Repair,
    Integrate,
    Coordinate,
}

/// Declarative per-role, per-phase runtime narrowing profile (pure data, zero executable hooks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseProfile {
    pub role: Role,
    pub phase: WorkflowPhase,
    pub allowed_capabilities: BTreeSet<Capability>,
    pub default_direct_tools: BTreeSet<String>,
    pub max_repair_iterations: u32,
    pub require_approval_before_write: bool,
    pub verification_profile: Option<String>,
}

impl PhaseProfile {
    /// Enforces strictly fail-closed subsetting against the authoritative `RoleProfile`.
    pub fn validate_against_role_profile(&self, profile: &RoleProfile) -> Result<()> {
        if self.role != profile.role {
            return Err(HarnessError::PolicyDenied(format!(
                "phase profile role {} != role profile role {}",
                self.role, profile.role
            )));
        }

        for cap in &self.allowed_capabilities {
            if profile.denied_capabilities.contains(cap)
                || !profile.allowed_capabilities.contains(cap)
            {
                return Err(HarnessError::PolicyDenied(format!(
                    "phase profile {:?} for {} cannot escalate capability {:?}",
                    self.phase, self.role, cap
                )));
            }
        }

        for tool in &self.default_direct_tools {
            if !is_control_tool(tool) && !profile.allowed_tools.contains(tool) {
                return Err(HarnessError::PolicyDenied(format!(
                    "phase profile {:?} for {} cannot expose non-allowed tool '{tool}'",
                    self.phase, self.role
                )));
            }
        }

        if let Some(ref prof) = self.verification_profile
            && !profile.allowed_command_profiles.is_empty()
            && !profile.allowed_command_profiles.contains(prof)
        {
            return Err(HarnessError::PolicyDenied(format!(
                "phase profile {:?} for {} references disallowed verification profile '{prof}'",
                self.phase, self.role
            )));
        }

        Ok(())
    }

    /// Derives default phase profiles for a given role strictly inside its `RoleProfile` envelope.
    pub fn defaults_for_role(role: Role, profile: &RoleProfile) -> Vec<Self> {
        type PhaseSpecRow<'a> = (WorkflowPhase, &'a [Capability], u32, bool, Option<&'a str>);
        let specs: Vec<PhaseSpecRow<'_>> = match role {
            Role::ProjectManager => vec![
                (
                    WorkflowPhase::Intake,
                    &[
                        Capability::ReadPlanningInputs,
                        Capability::ReadProjectSource,
                    ],
                    0,
                    false,
                    None,
                ),
                (
                    WorkflowPhase::Plan,
                    &[
                        Capability::ReadPlanningInputs,
                        Capability::ReadProjectSource,
                        Capability::WritePlanningArtifacts,
                        Capability::ProposeSharedContract,
                    ],
                    1,
                    false,
                    None,
                ),
                (
                    WorkflowPhase::Integrate,
                    &[
                        Capability::ReadPlanningInputs,
                        Capability::PublishGitHubPlan,
                    ],
                    0,
                    true,
                    None,
                ),
            ],
            Role::BackEnd => vec![
                (
                    WorkflowPhase::Implement,
                    &[
                        Capability::ReadProjectSource,
                        Capability::WriteBackendSource,
                        Capability::ProposeSharedContract,
                        Capability::RunScopedCommand,
                        Capability::UpdateOwnIssueProgress,
                    ],
                    2,
                    false,
                    profile
                        .allowed_command_profiles
                        .iter()
                        .next()
                        .map(String::as_str),
                ),
                (
                    WorkflowPhase::Repair,
                    &[
                        Capability::ReadProjectSource,
                        Capability::WriteBackendSource,
                        Capability::RunScopedCommand,
                    ],
                    2,
                    false,
                    profile
                        .allowed_command_profiles
                        .iter()
                        .next()
                        .map(String::as_str),
                ),
            ],
            Role::FrontEnd => vec![
                (
                    WorkflowPhase::Implement,
                    &[
                        Capability::ReadProjectSource,
                        Capability::WriteFrontendSource,
                        Capability::ProposeSharedContract,
                        Capability::RunScopedCommand,
                        Capability::UpdateOwnIssueProgress,
                    ],
                    2,
                    false,
                    profile
                        .allowed_command_profiles
                        .iter()
                        .next()
                        .map(String::as_str),
                ),
                (
                    WorkflowPhase::Repair,
                    &[
                        Capability::ReadProjectSource,
                        Capability::WriteFrontendSource,
                        Capability::RunScopedCommand,
                    ],
                    2,
                    false,
                    profile
                        .allowed_command_profiles
                        .iter()
                        .next()
                        .map(String::as_str),
                ),
            ],
            Role::Testing => vec![(
                WorkflowPhase::Verify,
                &[
                    Capability::ReadProjectSource,
                    Capability::WriteTestArtifacts,
                    Capability::RunScopedCommand,
                    Capability::ReportGitHubDefect,
                ],
                0,
                false,
                profile
                    .allowed_command_profiles
                    .iter()
                    .next()
                    .map(String::as_str),
            )],
            Role::GodMode => vec![(
                WorkflowPhase::Coordinate,
                &[
                    Capability::ReadProjectSource,
                    Capability::ReadPlanningInputs,
                    Capability::ScheduleDelegation,
                    Capability::DiscoverTools,
                    Capability::InspectCatalog,
                ],
                2,
                false,
                None,
            )],
            Role::Reviewer => vec![(
                WorkflowPhase::Review,
                &[
                    Capability::ReadProjectSource,
                    Capability::ReviewDiff,
                    Capability::InspectCatalog,
                ],
                0,
                false,
                None,
            )],
            Role::Security => vec![(
                WorkflowPhase::Review,
                &[
                    Capability::ReadProjectSource,
                    Capability::RunSecurityAudit,
                    Capability::InspectCatalog,
                ],
                0,
                false,
                None,
            )],
            Role::DevOps => vec![(
                WorkflowPhase::Verify,
                &[
                    Capability::ReadProjectSource,
                    Capability::PreviewInfra,
                    Capability::RunScopedCommand,
                ],
                1,
                true,
                profile
                    .allowed_command_profiles
                    .iter()
                    .next()
                    .map(String::as_str),
            )],
        };

        specs
            .into_iter()
            .map(
                |(phase, wanted_caps, max_repairs, req_approval, verif_prof)| {
                    let allowed_capabilities = wanted_caps
                        .iter()
                        .copied()
                        .filter(|cap| {
                            profile.allowed_capabilities.contains(cap)
                                && !profile.denied_capabilities.contains(cap)
                        })
                        .collect();
                    let mut default_direct_tools: BTreeSet<String> = profile
                        .allowed_tools
                        .iter()
                        .filter(|t| {
                            matches!(t.as_str(), "read_file" | "list_dir" | "github_dry_run")
                        })
                        .cloned()
                        .collect();
                    for ctrl in [
                        "search_tools",
                        "activate_tools",
                        "search_skills",
                        "load_skill",
                    ] {
                        default_direct_tools.insert(ctrl.to_string());
                    }

                    Self {
                        role,
                        phase,
                        allowed_capabilities,
                        default_direct_tools,
                        max_repair_iterations: max_repairs,
                        require_approval_before_write: req_approval,
                        verification_profile: verif_prof.map(ToOwned::to_owned),
                    }
                },
            )
            .collect()
    }

    pub fn all_defaults() -> Result<BTreeMap<(Role, WorkflowPhase), Self>> {
        let profiles = RoleProfile::load_embedded_defaults()?;
        let mut out = BTreeMap::new();
        for role in Role::ALL {
            let role_profile = profiles.get(&role).ok_or_else(|| {
                HarnessError::NotFound(format!("missing default profile for {role}"))
            })?;
            for phase_prof in Self::defaults_for_role(role, role_profile) {
                phase_prof.validate_against_role_profile(role_profile)?;
                out.insert((role, phase_prof.phase), phase_prof);
            }
        }
        Ok(out)
    }
}

fn is_control_tool(name: &str) -> bool {
    matches!(
        name,
        "search_tools" | "activate_tools" | "search_skills" | "load_skill"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_eight_roles_default_phase_profiles_are_strict_subsets() {
        let map = PhaseProfile::all_defaults().expect("all 8 roles valid");
        for role in Role::ALL {
            assert!(
                map.keys().any(|(r, _)| *r == role),
                "expected default phase profile for {role}"
            );
        }
    }

    #[test]
    fn phase_profile_cannot_escalate_denied_capability() {
        let profiles = RoleProfile::load_embedded_defaults().unwrap();
        let rev_profile = &profiles[&Role::Reviewer];
        let mut escalated = PhaseProfile::defaults_for_role(Role::Reviewer, rev_profile)[0].clone();
        escalated
            .allowed_capabilities
            .insert(Capability::WriteBackendSource);
        assert!(matches!(
            escalated.validate_against_role_profile(rev_profile),
            Err(HarnessError::PolicyDenied(_))
        ));
    }
}
