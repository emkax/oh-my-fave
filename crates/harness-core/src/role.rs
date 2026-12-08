use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{HarnessError, Result};

/// The eight selectable software-house harness roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    ProjectManager,
    BackEnd,
    FrontEnd,
    Testing,
    GodMode,
    Reviewer,
    Security,
    #[serde(rename = "devops")]
    DevOps,
}

impl Role {
    pub const ALL: [Role; 8] = [
        Role::ProjectManager,
        Role::BackEnd,
        Role::FrontEnd,
        Role::Testing,
        Role::GodMode,
        Role::Reviewer,
        Role::Security,
        Role::DevOps,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::ProjectManager => "project-manager",
            Role::BackEnd => "back-end",
            Role::FrontEnd => "front-end",
            Role::Testing => "testing",
            Role::GodMode => "god-mode",
            Role::Reviewer => "reviewer",
            Role::Security => "security",
            Role::DevOps => "devops",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Role::ProjectManager => {
                "Requirements discovery, architecture/contract drafts, ticket DAG, and approved GitHub planning sync"
            }
            Role::BackEnd => {
                "Scoped backend and migration implementation against approved tickets and API contracts"
            }
            Role::FrontEnd => {
                "Scoped UI/UX implementation, state handling, accessibility, and typed contract integration"
            }
            Role::Testing => {
                "Risk-based test plans, defect reproduction, and independent SHA-bound verification"
            }
            Role::GodMode => {
                "Bounded supervisor coordinating specialists, dependencies, repairs, and approvals"
            }
            Role::Reviewer => {
                "Read-only code review, diff audit, and architectural feedback without source edits"
            }
            Role::Security => {
                "Security audit, SAST/dependency checks, and threat-model verification without source edits"
            }
            Role::DevOps => {
                "CI/CD and infra preview checks with separate scope and no auto-production deployment"
            }
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = HarnessError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "project-manager" => Ok(Role::ProjectManager),
            "back-end" => Ok(Role::BackEnd),
            "front-end" => Ok(Role::FrontEnd),
            "testing" => Ok(Role::Testing),
            "god-mode" => Ok(Role::GodMode),
            "reviewer" => Ok(Role::Reviewer),
            "security" => Ok(Role::Security),
            "devops" => Ok(Role::DevOps),
            _ => Err(HarnessError::Validation(format!("unknown role: {s:?}"))),
        }
    }
}

/// Capabilities enforced deny-by-default across roles and tool invocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadProjectSource,
    ReadPlanningInputs,
    WritePlanningArtifacts,
    WriteBackendSource,
    WriteFrontendSource,
    ProposeSharedContract,
    WriteSharedContract,
    WriteTestArtifacts,
    RunScopedCommand,
    PublishGitHubPlan,
    UpdateOwnIssueProgress,
    ReportGitHubDefect,
    RequestPullRequest,
    CreateDraftPullRequest,
    ScheduleDelegation,
    DiscoverTools,
    InspectCatalog,
    ReviewDiff,
    RunSecurityAudit,
    PreviewInfra,
    DeployProduction,
}

/// Canonical relative path pattern (no traversal, absolute paths, drive letters, or NUL).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SafePathPattern(String);

impl SafePathPattern {
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let s = raw.into();
        if s.is_empty() || s.len() > 260 {
            return Err(HarnessError::Validation(format!(
                "path pattern length invalid: {}",
                s.len()
            )));
        }
        if s.contains('\0') || s.contains('\\') || s.contains(':') {
            return Err(HarnessError::Validation(format!(
                "path pattern contains forbidden characters ('\\', ':', or NUL): {s:?}"
            )));
        }
        if s.starts_with('/') {
            return Err(HarnessError::Validation(format!(
                "path pattern must be relative, not absolute: {s:?}"
            )));
        }
        if s.split('/').any(|seg| seg == ".." || seg.is_empty()) {
            return Err(HarnessError::Validation(format!(
                "path pattern contains traversal or empty segment: {s:?}"
            )));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Simple glob matching supporting trailing `/**`, `*` wildcard segments, or exact prefix.
    pub fn matches(&self, candidate: &str) -> bool {
        let pat = self.0.as_str();
        if let Some(prefix) = pat.strip_suffix("/**") {
            return candidate == prefix || candidate.starts_with(&format!("{prefix}/"));
        }
        if let Some(prefix) = pat.strip_suffix("/*") {
            return match candidate.strip_prefix(&format!("{prefix}/")) {
                Some(rest) => !rest.is_empty() && !rest.contains('/'),
                None => false,
            };
        }
        pat == candidate
    }
}

impl fmt::Display for SafePathPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for SafePathPattern {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SafePathPattern {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::new(s).map_err(serde::de::Error::custom)
    }
}

/// Static role metadata previewed in CLI and policy checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleDescriptor {
    pub role: Role,
    pub description: String,
    pub allowed_capabilities: Vec<Capability>,
    pub default_tools: Vec<String>,
    pub default_skills: Vec<String>,
    pub can_spawn_specialists: bool,
}
