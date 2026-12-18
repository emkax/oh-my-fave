//! Error types shared across the agent.

use std::time::Duration;

/// What went wrong talking to a model provider. Drives retry and recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    /// Missing or rejected credentials (401/403).
    Auth,
    /// Rate limited (429).
    RateLimit,
    /// Provider overloaded (529, 503).
    Overloaded,
    /// Other 5xx.
    Server,
    /// The request was larger than the model's context window.
    ContextOverflow,
    /// Any other 4xx.
    BadRequest,
    /// Connection, DNS or TLS failure, or a dropped stream.
    Network,
    /// The provider sent something we could not parse.
    Protocol,
}

impl ProviderErrorKind {
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::RateLimit | Self::Overloaded | Self::Server | Self::Network
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("{kind:?} error from provider{}: {message}", status.map(|s| format!(" (HTTP {s})")).unwrap_or_default())]
    Provider {
        kind: ProviderErrorKind,
        message: String,
        status: Option<u16>,
        retry_after: Option<Duration>,
    },
    #[error("aborted")]
    Aborted,
    #[error("configuration error: {0}")]
    Config(String),
    #[error("session error: {0}")]
    Session(String),
    #[error("{0}")]
    Invalid(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl AgentError {
    pub fn provider(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        Self::Provider {
            kind,
            message: message.into(),
            status: None,
            retry_after: None,
        }
    }

    pub fn provider_kind(&self) -> Option<ProviderErrorKind> {
        match self {
            Self::Provider { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    pub fn is_retryable(&self) -> bool {
        self.provider_kind()
            .is_some_and(ProviderErrorKind::is_retryable)
    }

    pub fn is_context_overflow(&self) -> bool {
        self.provider_kind() == Some(ProviderErrorKind::ContextOverflow)
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Provider { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

pub type Result<T, E = AgentError> = std::result::Result<T, E>;
