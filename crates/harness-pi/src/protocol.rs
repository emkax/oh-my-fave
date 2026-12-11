use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use harness_core::{GitSha, HarnessError, ProjectId, Result, Role, RunId, SessionId, TicketId};
use harness_policy::Redactor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::rpc::PiStreamEvent;

pub const RUNTIME_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePhase {
    Prepare,
    AssembleContext,
    Execute,
    AwaitingApproval,
    Settled,
    Verify,
    Handoff,
    Repair,
    Blocked,
    Canceled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeErrorKind {
    UserCanceled,
    ProviderRetryable,
    ToolFailure,
    QuotaExceeded,
    DependencyUnavailable,
    ProtocolFailure,
    PolicyDenied,
}

impl RuntimeErrorKind {
    pub fn from_harness_error(err: &HarnessError) -> Self {
        match err {
            HarnessError::PolicyDenied(_) | HarnessError::ApprovalRequired(_) => Self::PolicyDenied,
            HarnessError::IsolationUnavailable(_) | HarnessError::NotFound(_) => {
                Self::DependencyUnavailable
            }
            HarnessError::StateConflict(_) | HarnessError::Validation(_) => Self::ProtocolFailure,
            HarnessError::Runtime(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("cancel") || lower.contains("abort") {
                    Self::UserCanceled
                } else if lower.contains("429")
                    || lower.contains("rate limit")
                    || lower.contains("retry")
                {
                    Self::ProviderRetryable
                } else if lower.contains("quota") || lower.contains("budget") {
                    Self::QuotaExceeded
                } else {
                    Self::ProtocolFailure
                }
            }
            HarnessError::Io(_) => Self::DependencyUnavailable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSessionMetadata {
    pub schema_version: u32,
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub task_id: Option<TicketId>,
    pub ticket_revision: Option<u32>,
    pub role: Role,
    pub session_id: SessionId,
    pub attempt_id: String,
    pub base_sha: GitSha,
    pub worktree_path: String,
    pub policy_revision: u32,
    pub skill_revision: String,
    pub runtime_version: String,
    pub budget_usd_cents: Option<u64>,
    pub allowed_resource_handles: Vec<String>,
}

/// Validates that a persisted session checkpoint matches current trusted host metadata before resume.
pub fn validate_resume_compatibility(
    saved: &RuntimeSessionMetadata,
    current: &RuntimeSessionMetadata,
) -> Result<()> {
    if saved.schema_version != RUNTIME_PROTOCOL_VERSION
        || current.schema_version != RUNTIME_PROTOCOL_VERSION
    {
        return Err(HarnessError::StateConflict(
            "incompatible runtime metadata schema version on resume".into(),
        ));
    }
    if saved.project_id != current.project_id {
        return Err(HarnessError::PolicyDenied(format!(
            "cannot resume session across projects ({} != {})",
            saved.project_id, current.project_id
        )));
    }
    if saved.role != current.role {
        return Err(HarnessError::PolicyDenied(format!(
            "cannot resume session across roles ({} != {})",
            saved.role, current.role
        )));
    }
    if saved.policy_revision != current.policy_revision {
        return Err(HarnessError::StateConflict(format!(
            "policy revision drift on resume ({} != {})",
            saved.policy_revision, current.policy_revision
        )));
    }
    if saved.ticket_revision != current.ticket_revision || saved.task_id != current.task_id {
        return Err(HarnessError::StateConflict(
            "ticket or ticket revision changed; stale session resume blocked".into(),
        ));
    }
    if saved.base_sha != current.base_sha {
        return Err(HarnessError::StateConflict(format!(
            "base SHA drift on resume ({} != {})",
            saved.base_sha, current.base_sha
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventKind {
    SessionReady,
    TurnStarted,
    MessageDelta,
    ToolRequested,
    ToolStarted,
    ToolFinished,
    CapabilitiesChanged,
    ContextUpdated,
    CompactionFinished,
    ApprovalRequested,
    ApprovalResolved,
    UiRequestReceived,
    TurnSettled,
    VerificationFinished,
    TaskPhaseChanged,
    WorkerExited,
    UsageUpdated,
    ProtocolError,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeEventEnvelope {
    pub schema_version: u32,
    pub event_id: String,
    pub sequence: u64,
    pub run_id: RunId,
    pub task_id: Option<TicketId>,
    pub session_id: SessionId,
    pub attempt_id: String,
    pub timestamp: DateTime<Utc>,
    pub kind: RuntimeEventKind,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum RpcUiRequest {
    Select {
        id: String,
        title: String,
        options: Vec<String>,
        timeout: Option<u64>,
    },
    Confirm {
        id: String,
        title: String,
        message: String,
        timeout: Option<u64>,
    },
    Input {
        id: String,
        title: String,
        placeholder: Option<String>,
        timeout: Option<u64>,
    },
    Editor {
        id: String,
        title: String,
        prefill: Option<String>,
    },
    Notify {
        id: String,
        message: String,
        #[serde(rename = "notifyType")]
        notify_type: Option<String>,
    },
    #[serde(rename = "setStatus")]
    SetStatus {
        id: String,
        #[serde(rename = "statusKey")]
        status_key: String,
        #[serde(rename = "statusText")]
        status_text: Option<String>,
    },
    #[serde(rename = "setWidget")]
    SetWidget {
        id: String,
        #[serde(rename = "widgetKey")]
        widget_key: String,
        #[serde(rename = "widgetLines")]
        widget_lines: Option<Vec<String>>,
    },
    #[serde(rename = "setTitle")]
    SetTitle { id: String, title: String },
    #[serde(rename = "set_editor_text")]
    SetEditorText { id: String, text: String },
}

impl RpcUiRequest {
    pub fn parse_from_raw(raw: &Value) -> Result<Self> {
        let method = raw.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "custom" {
            return Err(HarnessError::PolicyDenied(
                "unsupported custom UI component factory rejected in headless RPC mode".into(),
            ));
        }
        serde_json::from_value(raw.clone())
            .map_err(|e| HarnessError::Validation(format!("malformed extension_ui_request: {e}")))
    }

    pub fn request_id(&self) -> &str {
        match self {
            Self::Select { id, .. }
            | Self::Confirm { id, .. }
            | Self::Input { id, .. }
            | Self::Editor { id, .. }
            | Self::Notify { id, .. }
            | Self::SetStatus { id, .. }
            | Self::SetWidget { id, .. }
            | Self::SetTitle { id, .. }
            | Self::SetEditorText { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcUiResponse {
    Value { id: String, value: String },
    Confirm { id: String, confirmed: bool },
    Cancelled { id: String, cancelled: bool },
}

impl RpcUiResponse {
    pub fn to_wire_json(&self) -> Value {
        let mut obj = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(map) = obj.as_object_mut() {
            map.insert("type".into(), Value::String("extension_ui_response".into()));
        }
        obj
    }
}

/// Converts low-level `PiStreamEvent` frames into sequenced, secret-redacted `RuntimeEventEnvelope`s
/// with event-ID deduplication and sequence-gap tracking.
pub struct RuntimeEventNormalizer {
    run_id: RunId,
    task_id: Option<TicketId>,
    session_id: SessionId,
    attempt_id: String,
    next_seq: u64,
    last_received_seq: u64,
    seen_event_ids: BTreeSet<String>,
    redactor: Redactor,
}

impl RuntimeEventNormalizer {
    pub fn new(
        run_id: RunId,
        task_id: Option<TicketId>,
        session_id: SessionId,
        attempt_id: impl Into<String>,
    ) -> Self {
        Self {
            run_id,
            task_id,
            session_id,
            attempt_id: attempt_id.into(),
            next_seq: 1,
            last_received_seq: 0,
            seen_event_ids: BTreeSet::new(),
            redactor: Redactor::new(),
        }
    }

    pub fn emit_custom(&mut self, kind: RuntimeEventKind, payload: Value) -> RuntimeEventEnvelope {
        let seq = self.next_seq;
        self.next_seq += 1;
        let event_id = format!("evt-{}-{seq}", Uuid::new_v4().simple());
        self.seen_event_ids.insert(event_id.clone());
        self.last_received_seq = seq;
        RuntimeEventEnvelope {
            schema_version: RUNTIME_PROTOCOL_VERSION,
            event_id,
            sequence: seq,
            run_id: self.run_id.clone(),
            task_id: self.task_id.clone(),
            session_id: self.session_id.clone(),
            attempt_id: self.attempt_id.clone(),
            timestamp: Utc::now(),
            kind,
            payload: self.redact_value(payload),
        }
    }

    /// Deduplicates an incoming `RuntimeEventEnvelope` and signals whether a sequence gap
    /// occurred (requiring snapshot recovery rather than assuming missing events succeeded).
    pub fn accept_envelope(&mut self, env: &RuntimeEventEnvelope) -> (bool, bool) {
        if !self.seen_event_ids.insert(env.event_id.clone()) {
            return (false, false);
        }
        let gap = env.sequence > self.last_received_seq + 1;
        if env.sequence > self.last_received_seq {
            self.last_received_seq = env.sequence;
        }
        (true, gap)
    }

    pub fn normalize_stream_event(&mut self, ev: &PiStreamEvent) -> Vec<RuntimeEventEnvelope> {
        let mut out = Vec::new();
        match ev {
            PiStreamEvent::AgentStart => {
                out.push(self.emit_custom(
                    RuntimeEventKind::SessionReady,
                    json!({ "status": "agent_start" }),
                ));
            }
            PiStreamEvent::TurnStart => {
                out.push(self.emit_custom(RuntimeEventKind::TurnStarted, json!({})));
            }
            PiStreamEvent::MessageDelta(delta) => {
                out.push(
                    self.emit_custom(RuntimeEventKind::MessageDelta, json!({ "delta": delta })),
                );
            }
            PiStreamEvent::MessageEnd {
                text,
                stop_reason,
                tokens_total,
                cost_total,
            } => {
                if tokens_total.is_some() || cost_total.is_some() {
                    out.push(self.emit_custom(
                        RuntimeEventKind::UsageUpdated,
                        json!({
                            "tokens_total": tokens_total,
                            "cost_total": cost_total,
                            "usage_source": "provider_reported"
                        }),
                    ));
                }
                if let Some(txt) = text {
                    out.push(self.emit_custom(
                        RuntimeEventKind::ContextUpdated,
                        json!({
                            "assistant_text_preview": txt,
                            "stop_reason": stop_reason
                        }),
                    ));
                }
            }
            PiStreamEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ToolStarted,
                    json!({
                        "tool_call_id": tool_call_id,
                        "tool_name": tool_name,
                        "args": args
                    }),
                ));
            }
            PiStreamEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                partial_preview,
            } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ToolStarted,
                    json!({
                        "tool_call_id": tool_call_id,
                        "tool_name": tool_name,
                        "partial": partial_preview
                    }),
                ));
            }
            PiStreamEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                is_error,
                result_preview,
            } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ToolFinished,
                    json!({
                        "tool_call_id": tool_call_id,
                        "tool_name": tool_name,
                        "is_error": is_error,
                        "result_preview": result_preview
                    }),
                ));
            }
            PiStreamEvent::AutoCompactionEnd {
                aborted,
                will_retry,
                tokens_before,
            } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::CompactionFinished,
                    json!({
                        "aborted": aborted,
                        "will_retry": will_retry,
                        "tokens_before": tokens_before
                    }),
                ));
            }
            PiStreamEvent::AgentEnd { will_retry } => {
                if *will_retry {
                    out.push(self.emit_custom(
                        RuntimeEventKind::TaskPhaseChanged,
                        json!({ "phase": "retrying" }),
                    ));
                }
            }
            PiStreamEvent::AgentSettled => {
                out.push(
                    self.emit_custom(RuntimeEventKind::TurnSettled, json!({ "settled": true })),
                );
            }
            PiStreamEvent::ExtensionUiRequest { raw } => match RpcUiRequest::parse_from_raw(raw) {
                Ok(req) => {
                    out.push(self.emit_custom(
                        RuntimeEventKind::UiRequestReceived,
                        serde_json::to_value(&req).unwrap_or_else(|_| raw.clone()),
                    ));
                }
                Err(err) => {
                    out.push(self.emit_custom(
                        RuntimeEventKind::ProtocolError,
                        json!({ "error": err.to_string() }),
                    ));
                }
            },
            PiStreamEvent::AutoRetryStart {
                attempt,
                error_message,
            } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ProtocolError,
                    json!({
                        "kind": "provider_retryable",
                        "attempt": attempt,
                        "message": error_message
                    }),
                ));
            }
            PiStreamEvent::AutoRetryEnd { success } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::TaskPhaseChanged,
                    json!({ "retry_succeeded": success }),
                ));
            }
            PiStreamEvent::ExtensionError {
                extension_path,
                error,
            } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ProtocolError,
                    json!({
                        "kind": "extension_error",
                        "extension_path": extension_path,
                        "error": error
                    }),
                ));
            }
            PiStreamEvent::MalformedLine { reason } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ProtocolError,
                    json!({ "kind": "malformed_line", "reason": reason }),
                ));
            }
            PiStreamEvent::ProcessExited { code } => {
                out.push(
                    self.emit_custom(RuntimeEventKind::WorkerExited, json!({ "exit_code": code })),
                );
            }
            PiStreamEvent::AutoCompactionStart { reason } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::TaskPhaseChanged,
                    json!({ "compacting": true, "reason": reason }),
                ));
            }
            PiStreamEvent::UnknownEvent { event_type, .. } => {
                out.push(self.emit_custom(
                    RuntimeEventKind::ProtocolError,
                    json!({ "kind": "unknown_event", "event_type": event_type }),
                ));
            }
        }
        out
    }

    fn redact_value(&self, val: Value) -> Value {
        match val {
            Value::String(s) => Value::String(self.redactor.redact_str(&s)),
            Value::Array(arr) => {
                Value::Array(arr.into_iter().map(|v| self.redact_value(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, self.redact_value(v)))
                    .collect(),
            ),
            other => other,
        }
    }
}
