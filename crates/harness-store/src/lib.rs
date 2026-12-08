//! SQLite durable state store, migrations, leases, outbox, and content-addressed artifacts.

pub mod artifacts;
pub mod models;
pub mod sqlite;
pub mod tenant;

pub use artifacts::LocalArtifactStore;
pub use models::{
    AgentSessionRecord, GitHubMappingRecord, OutboxOperationRecord, OutboxStatus, ProjectRecord,
    RunRecord, ToolEventRecord,
};
pub use sqlite::SqliteStore;
pub use tenant::{AuthenticatedTenantMember, TenantManager, TenantRecord, TenantScopedStore};
