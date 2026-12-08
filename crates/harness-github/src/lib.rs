//! GitHub Issues & Projects v2 adapter, dry-run previews, and durable outbox reconciliation.

pub mod client;
pub mod mock;
pub mod sync;
pub mod webhooks;

pub use client::{
    GitHubClient, GitHubConfig, GitHubHttpResponse, GitHubToken, GitHubTransport, HttpMethod,
    PermissionProbeReport, ProjectFieldDef, ProjectSchema, RemoteIssueSummary,
    ReqwestGitHubTransport, ResolvedProjectFieldValue, body_sha256, extract_ticket_markers,
    parse_project_schema, render_issue_body, render_ticket_marker, resolve_ticket_project_fields,
    translate_labels, validate_endpoint_url,
};
pub use mock::{MockGitHubAdapter, MockGitHubBehavior, MockIssueRecord};
pub use sync::{
    DraftPrSummary, GitHubOutboxPublisher, SyncPolicyConfig, SyncTicketOutcome,
    deterministic_op_id, make_sync_approval_digest,
};
pub use webhooks::{
    WebhookConflict, WebhookHeaders, WebhookProcessor, WebhookReconcileOutcome,
    compute_github_signature, verify_github_signature,
};
