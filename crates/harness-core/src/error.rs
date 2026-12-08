use thiserror::Error;

/// Canonical result alias for harness crates.
pub type Result<T> = std::result::Result<T, HarnessError>;

/// Typed domain and control-plane errors across the harness workspace.
#[derive(Debug, Error)]
pub enum HarnessError {
    #[error("validation failed: {0}")]
    Validation(String),

    #[error("policy denied: {0}")]
    PolicyDenied(String),

    #[error("approval required: {0}")]
    ApprovalRequired(String),

    #[error("isolation unavailable: {0}")]
    IsolationUnavailable(String),

    #[error("state conflict: {0}")]
    StateConflict(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("runtime error: {0}")]
    Runtime(String),

    #[error("io error: {0}")]
    Io(String),
}
