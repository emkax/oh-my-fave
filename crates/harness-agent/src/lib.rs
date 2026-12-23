//! OhMyFAVE native coding agent.
//!
//! A Rust rewrite of the Pi coding agent's core: streaming model
//! providers, coding tools, an agent loop with steering and follow-up
//! queues, tree-structured JSONL sessions, compaction, and a
//! Pi-compatible RPC mode. Unlike Pi, every tool call passes a permission
//! gate in the same process before it runs.

pub mod abort;
pub mod agent;
pub mod auth;
pub mod budget;
pub mod checks;
pub mod compaction;
pub mod context;
pub mod diff;
pub mod error;
pub mod glob;
pub mod lsp;
pub mod model;
pub mod nav;
pub mod parallel;
pub mod patch_intel;
pub mod permission;
pub mod provider;
pub mod redact;
pub mod repo;
pub mod resources;
pub mod router;
pub mod rpc;
pub mod runtime;
pub mod session;
pub mod settings;
pub mod shell_risk;
pub mod state;
pub mod stop;
pub mod subagent;
pub mod tools;
pub mod tui;
pub mod types;
pub mod verify;
pub mod walk;
pub mod worktree;

pub use abort::AbortSignal;
pub use error::{AgentError, ProviderErrorKind, Result};
pub use model::{Api, ModelInfo, ModelRegistry, ThinkingLevel};
pub use permission::Mode;
pub use settings::Settings;
pub use types::{
    AssistantMessage, Content, Message, StopReason, ToolCall, ToolResultMessage, ToolSpec, Usage,
    UserMessage,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
