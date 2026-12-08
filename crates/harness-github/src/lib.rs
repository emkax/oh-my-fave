//! GitHub Issues & Projects v2 adapter, dry-run previews, and durable outbox reconciliation.

pub mod mock;

pub use mock::{MockGitHubAdapter, MockGitHubBehavior, MockIssueRecord};
