use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    ApprovalRecord, ArtifactRef, Handoff, PlanRevision, PolicyDecision, PolicyRequest, Ticket,
    VerificationResult,
};
use crate::error::Result;
use crate::ids::{ArtifactId, GitSha, PlanId, ProjectId, RunId, SessionId, Sha256Digest, TicketId};
use crate::role::Role;

/// Heap-allocated Send future alias so boundary traits stay object-safe with zero macro deps.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiSessionSpec {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: SessionId,
    pub role: Role,
    pub ticket_id: Option<TicketId>,
    pub worktree_path: String,
    pub system_prompt: String,
    pub expected_tools: Vec<String>,
    pub skill_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiPromptResult {
    pub session_id: SessionId,
    pub settled: bool,
    pub assistant_text: Option<String>,
    pub stop_reason: Option<String>,
    pub usage_tokens_total: Option<u64>,
    pub cost_usd: Option<String>,
}

/// Pinned Pi runtime boundary (implemented by `harness-pi`).
pub trait PiRuntime: Send + Sync {
    fn start_session(&self, spec: PiSessionSpec) -> BoxFuture<'_, SessionId>;
    fn send_prompt<'a>(
        &'a self,
        session_id: &'a SessionId,
        message: &'a str,
    ) -> BoxFuture<'a, PiPromptResult>;
    fn abort_session<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, ()>;
    fn shutdown_session<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, ()>;
}

/// Deny-by-default authorization boundary (implemented by `harness-policy`).
pub trait PolicyEngine: Send + Sync {
    fn evaluate(
        &self,
        request: &PolicyRequest,
        approval: Option<&ApprovalRecord>,
    ) -> Result<PolicyDecision>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokeredToolCall {
    pub request: PolicyRequest,
    pub tool_name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrokeredToolResult {
    pub content: Value,
    pub truncated: bool,
    pub artifact_ref: Option<ArtifactId>,
}

/// Authenticated tool & command broker boundary (implemented by `harness-workspace` / `harness-mcp`).
pub trait ToolBroker: Send + Sync {
    fn invoke(&self, call: BrokeredToolCall) -> BoxFuture<'_, BrokeredToolResult>;
}

#[derive(Debug, Clone)]
pub struct PutArtifactRequest<'a> {
    pub project_id: &'a ProjectId,
    pub owner_role: Role,
    pub run_id: &'a RunId,
    pub relative_path: &'a str,
    pub media_type: &'a str,
    pub provenance: &'a str,
    pub bytes: &'a [u8],
}

/// Content-addressed artifact store boundary (implemented by `harness-store`).
pub trait ArtifactStore: Send + Sync {
    fn put_bytes<'a>(&'a self, req: PutArtifactRequest<'a>) -> BoxFuture<'a, ArtifactRef>;

    fn get_bytes<'a>(
        &'a self,
        project_id: &'a ProjectId,
        artifact_id: &'a ArtifactId,
    ) -> BoxFuture<'a, Vec<u8>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubMutationPreview {
    pub ticket_id: TicketId,
    pub action: String,
    pub title: String,
    pub labels: Vec<String>,
    pub project_fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubSyncReport {
    pub plan_id: PlanId,
    pub dry_run: bool,
    pub previews: Vec<GitHubMutationPreview>,
    pub synced_issues: Vec<(TicketId, u64)>,
    pub conflicts: Vec<String>,
}

/// GitHub Issues & Projects v2 boundary (implemented by `harness-github`).
pub trait GitHubAdapter: Send + Sync {
    fn preview_sync<'a>(&'a self, plan: &'a PlanRevision) -> BoxFuture<'a, GitHubSyncReport>;
    fn apply_sync<'a>(
        &'a self,
        plan: &'a PlanRevision,
        approval: &'a ApprovalRecord,
    ) -> BoxFuture<'a, GitHubSyncReport>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRequest {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub ticket: Ticket,
    pub git_sha: GitSha,
    pub worktree_path: String,
    pub profiles: Vec<String>,
    pub handoff: Option<Handoff>,
}

/// Independent verification gate boundary (implemented by `harness-workflow`).
pub trait VerificationRunner: Send + Sync {
    fn run_verification(&self, req: VerificationRequest) -> BoxFuture<'_, VerificationResult>;
    fn compute_digest(bytes: &[u8]) -> Sha256Digest
    where
        Self: Sized,
    {
        Sha256Digest::from_bytes(bytes)
    }
}
