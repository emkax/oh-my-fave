use std::collections::{BTreeMap, BTreeSet};

use harness_core::{Capability, HarnessError, Result, Role, SafePathPattern};
use serde::{Deserialize, Serialize};

const PM_TOML: &str = include_str!("../../../config/roles/project-manager.toml");
const BE_TOML: &str = include_str!("../../../config/roles/back-end.toml");
const FE_TOML: &str = include_str!("../../../config/roles/front-end.toml");
const QA_TOML: &str = include_str!("../../../config/roles/testing.toml");
const GM_TOML: &str = include_str!("../../../config/roles/god-mode.toml");
const REV_TOML: &str = include_str!("../../../config/roles/reviewer.toml");
const SEC_TOML: &str = include_str!("../../../config/roles/security.toml");
const OPS_TOML: &str = include_str!("../../../config/roles/devops.toml");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleProfile {
    pub role: Role,
    pub description: String,
    pub allowed_capabilities: BTreeSet<Capability>,
    pub denied_capabilities: BTreeSet<Capability>,
    pub requires_approval: BTreeSet<Capability>,
    pub allowed_tools: BTreeSet<String>,
    pub allowed_write_globs: Vec<SafePathPattern>,
    pub allowed_command_profiles: BTreeSet<String>,
    pub can_spawn_specialists: bool,
}

impl RoleProfile {
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let profile: Self = toml::from_str(raw)
            .map_err(|e| HarnessError::Validation(format!("invalid role profile TOML: {e}")))?;
        // Deny overrides allow: verify profile itself doesn't contradict silently, or keep intersection.
        Ok(profile)
    }

    pub fn load_embedded_defaults() -> Result<BTreeMap<Role, Self>> {
        let mut map = BTreeMap::new();
        for (expected, raw) in [
            (Role::ProjectManager, PM_TOML),
            (Role::BackEnd, BE_TOML),
            (Role::FrontEnd, FE_TOML),
            (Role::Testing, QA_TOML),
            (Role::GodMode, GM_TOML),
            (Role::Reviewer, REV_TOML),
            (Role::Security, SEC_TOML),
            (Role::DevOps, OPS_TOML),
        ] {
            let profile = Self::from_toml_str(raw)?;
            if profile.role != expected {
                return Err(HarnessError::Validation(format!(
                    "role profile mismatch: expected {expected}, got {}",
                    profile.role
                )));
            }
            map.insert(expected, profile);
        }
        Ok(map)
    }
}
