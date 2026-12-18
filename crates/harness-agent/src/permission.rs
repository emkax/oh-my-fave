//! Permission modes. The full gate (path confinement, protected paths,
//! role scopes, shell risk classifier and approvals) builds on this.

use serde::{Deserialize, Serialize};

use crate::error::{AgentError, Result};

/// How much the agent may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Read-only: no file changes, only read-only shell commands.
    Plan,
    /// Ask before every change and every non-read-only command.
    #[default]
    Ask,
    /// File edits inside the workspace run freely; risky commands still ask.
    AutoEdit,
    /// Everything runs except commands classified as catastrophic.
    Yolo,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Self::Plan, Self::Ask, Self::AutoEdit, Self::Yolo];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Ask => "ask",
            Self::AutoEdit => "auto-edit",
            Self::Yolo => "yolo",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "PLAN",
            Self::Ask => "ASK",
            Self::AutoEdit => "AUTO-EDIT",
            Self::Yolo => "YOLO",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str() == s || m.label().eq_ignore_ascii_case(s))
            .ok_or_else(|| {
                AgentError::Invalid(format!(
                    "unknown permission mode '{s}' (plan, ask, auto-edit, yolo)"
                ))
            })
    }

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}
