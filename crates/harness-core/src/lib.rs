//! Pure domain contracts, typed identifiers, schemas, and boundary traits
//! for the Software House Harness. Contains no IO, HTTP, SQLite, or Pi dependencies.

pub mod domain;
pub mod error;
pub mod ids;
pub mod role;
pub mod schema;
pub mod traits;

pub use domain::{
    AcceptanceCriterion, ActionKind, ApprovalRecord, ArtifactRef, CURRENT_SCHEMA_VERSION,
    CommandExecutionEvidence, DefectReport, DefectSeverity, DomainEvent, EvidenceKind, Handoff,
    HandoffOutcome, OpenDecision, PlanRevision, PlanStatus, PolicyDecision, PolicyRequest,
    Priority, Requirement, RunStatus, ScopeLease, Ticket, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind, VerificationResult,
};
pub use error::{HarnessError, Result};
pub use ids::{
    AcceptanceId, ApprovalId, ArtifactId, AttemptId, DefectId, GitSha, LeaseId, OperationId,
    PlanId, ProjectId, RequirementId, RunId, SessionId, Sha256Digest, TicketId,
};
pub use role::{Capability, Role, RoleDescriptor, SafePathPattern};
pub use schema::{ContractSchema, validate_against_schema};
pub use traits::{
    ArtifactStore, BoxFuture, BrokeredToolCall, BrokeredToolResult, GitHubAdapter,
    GitHubMutationPreview, GitHubSyncReport, PiPromptResult, PiRuntime, PiSessionSpec,
    PolicyEngine, PutArtifactRequest, ToolBroker, VerificationRequest, VerificationRunner,
};
