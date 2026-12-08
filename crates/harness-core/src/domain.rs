use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{HarnessError, Result};
use crate::ids::{
    AcceptanceId, ApprovalId, ArtifactId, AttemptId, DefectId, GitSha, LeaseId, OperationId,
    PlanId, ProjectId, RequirementId, RunId, SessionId, Sha256Digest, TicketId,
};
use crate::role::{Capability, Role, SafePathPattern};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketStatus {
    Draft,
    Approved,
    Queued,
    Running,
    ImplementationReady,
    Testing,
    ReviewReady,
    Done,
    Blocked,
    Failed,
    Canceled,
}

impl TicketStatus {
    /// Authoritative ticket lifecycle state machine transitions (R-05, R-08).
    pub fn can_transition_to(self, next: TicketStatus) -> bool {
        use TicketStatus::*;
        matches!(
            (self, next),
            (Draft, Approved | Canceled)
                | (Approved, Queued | Blocked | Canceled)
                | (Queued, Running | Blocked | Canceled)
                | (
                    Running,
                    ImplementationReady | Blocked | Failed | Canceled | Queued
                )
                | (ImplementationReady, Testing | Blocked | Canceled)
                | (Testing, ReviewReady | Queued | Blocked | Failed | Canceled)
                | (ReviewReady, Done | Queued | Blocked | Canceled)
                | (Blocked, Queued | Approved | Canceled | Failed)
                | (Failed, Queued | Canceled)
        )
    }

    pub fn transition_to(self, next: TicketStatus) -> Result<TicketStatus> {
        if self.can_transition_to(next) {
            Ok(next)
        } else {
            Err(HarnessError::StateConflict(format!(
                "invalid ticket status transition: {self:?} -> {next:?}"
            )))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    Approved,
    Superseded,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Pending,
    Running,
    Paused,
    Completed,
    Blocked,
    Failed,
    Canceled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketScope {
    pub write_paths: Vec<SafePathPattern>,
    pub read_paths: Vec<SafePathPattern>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationKind {
    Unit,
    Integration,
    Contract,
    E2e,
    Security,
    Accessibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationExpectation {
    pub acceptance_id: AcceptanceId,
    pub kind: VerificationKind,
    pub expected: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub schema_version: u32,
    pub id: TicketId,
    pub plan_id: PlanId,
    pub revision: u32,
    pub title: String,
    pub role: Role,
    pub priority: Priority,
    pub requirement_ids: Vec<RequirementId>,
    pub acceptance_ids: Vec<AcceptanceId>,
    pub description: String,
    pub dependencies: Vec<TicketId>,
    pub scope: TicketScope,
    pub contract_refs: Vec<String>,
    pub verification: Vec<VerificationExpectation>,
    pub deliverables: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub status: TicketStatus,
}

impl Ticket {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(HarnessError::Validation(format!(
                "unsupported ticket schema_version: {}",
                self.schema_version
            )));
        }
        if self.revision == 0 {
            return Err(HarnessError::Validation(
                "ticket revision must be >= 1".into(),
            ));
        }
        if self.title.trim().is_empty() || self.description.trim().is_empty() {
            return Err(HarnessError::Validation(
                "ticket title and description must be non-empty".into(),
            ));
        }
        if self.requirement_ids.is_empty() || self.acceptance_ids.is_empty() {
            return Err(HarnessError::Validation(format!(
                "ticket {} must link at least one requirement and acceptance ID",
                self.id
            )));
        }
        if self.verification.is_empty() {
            return Err(HarnessError::Validation(format!(
                "ticket {} must include planned verification",
                self.id
            )));
        }
        if self.dependencies.contains(&self.id) {
            return Err(HarnessError::Validation(format!(
                "ticket {} cannot depend on itself",
                self.id
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceCriterion {
    pub id: AcceptanceId,
    pub requirement_id: RequirementId,
    pub description: String,
    pub verification_kind: VerificationKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    pub id: RequirementId,
    pub title: String,
    pub motivation: String,
    pub priority: Priority,
    pub actors: Vec<String>,
    pub preconditions: Vec<String>,
    pub expected_behavior: String,
    pub nonfunctional_constraints: Vec<String>,
    pub acceptance_ids: Vec<AcceptanceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenDecision {
    pub id: String,
    pub question: String,
    pub blocking: bool,
    pub resolved: bool,
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRevision {
    pub schema_version: u32,
    pub plan_id: PlanId,
    pub project_id: ProjectId,
    pub revision: u32,
    pub digest: Sha256Digest,
    pub requirements: Vec<Requirement>,
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    pub assumptions: Vec<String>,
    pub open_decisions: Vec<OpenDecision>,
    pub exclusions: Vec<String>,
    pub tickets: Vec<Ticket>,
    pub status: PlanStatus,
    pub created_at: DateTime<Utc>,
}

/// Security-sensitive capability action request evaluated by `PolicyEngine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ActionKind {
    ToolCall {
        tool_name: String,
        is_indirect: bool,
    },
    ReadPath {
        path: SafePathPattern,
    },
    WritePath {
        path: SafePathPattern,
    },
    RunCommandProfile {
        profile: String,
    },
    McpInvoke {
        server_id: String,
        tool_name: String,
        resource_uri: Option<String>,
    },
    GitHubSync {
        operation: String,
    },
    CreateDraftPr {
        base_branch: String,
        head_branch: String,
    },
    DelegateRole {
        target_role: Role,
        ticket_id: Option<TicketId>,
    },
}

/// Trusted runtime identity minted exclusively by the Rust controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyRequest {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: SessionId,
    pub role: Role,
    pub ticket_id: Option<TicketId>,
    pub policy_revision: u32,
    pub required_capability: Capability,
    pub action: ActionKind,
    pub arg_digest: Sha256Digest,
    pub approval_id: Option<ApprovalId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PolicyDecision {
    Allow {
        reason_code: String,
    },
    Deny {
        reason_code: String,
        reason: String,
    },
    NeedsApproval {
        reason_code: String,
        reason: String,
        scope_digest: Sha256Digest,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecord {
    pub schema_version: u32,
    pub id: ApprovalId,
    pub project_id: ProjectId,
    pub actor: String,
    pub operation_type: String,
    pub canonical_arg_digest: Sha256Digest,
    pub scope: String,
    pub plan_id: Option<PlanId>,
    pub plan_revision: Option<u32>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub nonce: String,
    pub consumed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Local,
    Mock,
    Live,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub schema_version: u32,
    pub id: ArtifactId,
    pub project_id: ProjectId,
    pub owner_role: Role,
    pub run_id: RunId,
    pub relative_path: SafePathPattern,
    pub media_type: String,
    pub sha256: Sha256Digest,
    pub size_bytes: u64,
    pub provenance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandExecutionEvidence {
    pub profile: String,
    pub exit_code: i32,
    pub log_artifact_id: ArtifactId,
    pub passed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffOutcome {
    ReadyForIntegration,
    ContractRevisionProposed,
    Blocked,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    pub schema_version: u32,
    pub ticket_id: TicketId,
    pub run_id: RunId,
    pub role: Role,
    pub base_sha: GitSha,
    pub head_sha: GitSha,
    pub artifact_ids: Vec<ArtifactId>,
    pub changed_files: Vec<SafePathPattern>,
    pub tests: Vec<CommandExecutionEvidence>,
    pub unresolved_risks: Vec<String>,
    pub next_role_needs: Vec<String>,
    pub outcome: HandoffOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefectSeverity {
    Critical,
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefectReport {
    pub id: DefectId,
    pub ticket_id: TicketId,
    pub responsible_role: Role,
    pub severity: DefectSeverity,
    pub summary: String,
    pub reproduction: String,
    pub acceptance_id: Option<AcceptanceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    pub schema_version: u32,
    pub ticket_id: TicketId,
    pub run_id: RunId,
    pub git_sha: GitSha,
    pub profile: String,
    pub exit_code: i32,
    pub log_artifact_id: ArtifactId,
    pub passed: bool,
    pub evidence_kind: EvidenceKind,
    pub invalidated_by_sha: Option<GitSha>,
    pub defects: Vec<DefectReport>,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeLease {
    pub id: LeaseId,
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub ticket_id: TicketId,
    pub role: Role,
    pub write_paths: Vec<SafePathPattern>,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub released_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DomainEvent {
    PlanApproved {
        project_id: ProjectId,
        plan_id: PlanId,
        revision: u32,
        digest: Sha256Digest,
    },
    TicketTransitioned {
        project_id: ProjectId,
        ticket_id: TicketId,
        from: TicketStatus,
        to: TicketStatus,
    },
    PolicyEvaluated {
        project_id: ProjectId,
        run_id: RunId,
        role: Role,
        reason_code: String,
        allowed: bool,
    },
    ApprovalConsumed {
        project_id: ProjectId,
        approval_id: ApprovalId,
        operation_type: String,
    },
    VerificationRecorded {
        project_id: ProjectId,
        ticket_id: TicketId,
        git_sha: GitSha,
        passed: bool,
    },
    OutboxScheduled {
        project_id: ProjectId,
        operation_id: OperationId,
        payload: Value,
    },
    RunAttemptStarted {
        project_id: ProjectId,
        run_id: RunId,
        attempt_id: AttemptId,
        role: Role,
    },
}
