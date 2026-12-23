//! The agent loop: send the conversation to the model, stream the reply,
//! run the tool calls it asks for (through the permission gate), append
//! the results and repeat until the model stops calling tools.
//!
//! Scheduling: consecutive read-only calls in one assistant message run
//! in parallel; anything that edits files or runs commands runs alone, in
//! order. Steering messages are injected after the current tool batch,
//! before the next model call; follow-ups run after the agent would
//! otherwise stop. Events use Pi's JSON event names so RPC and JSON
//! clients can consume them unchanged.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::abort::AbortSignal;
use crate::error::{AgentError, Result};
use crate::model::{ModelInfo, ThinkingLevel};
use crate::permission::{CallFacts, Decision, Gate};
use crate::provider::{Provider, ProviderRequest, StreamEvent, retry_delay};
use crate::settings::{QueueMode, RetrySettings};
use crate::tools::{CallScope, Tool, ToolContext, ToolKind, ToolOutput, engine};
use crate::types::{
    AssistantMessage, Content, Message, StopReason, ToolCall, ToolResultMessage, ToolSpec, Usage,
    now_ms,
};

/// Everything the loop reports. Serialized with Pi event names in `to_json`.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    AgentStart,
    TurnStart {
        turn: u32,
    },
    MessageStart {
        message: Message,
    },
    Stream {
        event: StreamEvent,
        usage: Usage,
    },
    MessageEnd {
        message: Message,
    },
    ToolExecutionStart {
        call: ToolCall,
        summary: String,
    },
    ToolExecutionUpdate {
        call_id: String,
        tool_name: String,
        partial: String,
    },
    ToolExecutionEnd {
        call: ToolCall,
        result: ToolResultMessage,
    },
    PermissionRequest {
        id: String,
        call: ToolCall,
        summary: String,
        reason: String,
        preview: Option<String>,
        suggested_rule: String,
    },
    PermissionResolved {
        id: String,
        approved: bool,
    },
    TurnEnd {
        message: AssistantMessage,
        tool_results: Vec<ToolResultMessage>,
    },
    QueueUpdate {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    AutoRetryStart {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    AutoRetryEnd {
        attempt: u32,
        success: bool,
    },
    AutoCompactionStart {
        reason: String,
    },
    AutoCompactionEnd {
        summary: Option<String>,
        tokens_before: u64,
        aborted: bool,
        error: Option<String>,
    },
    Notice {
        level: &'static str,
        message: String,
    },
    AgentEnd {
        messages: Vec<Message>,
        aborted: bool,
        error: Option<String>,
    },
    AgentSettled {
        aborted: bool,
    },
}

fn stream_event_json(e: &StreamEvent) -> Value {
    match e {
        StreamEvent::Start => json!({"type": "start"}),
        StreamEvent::TextStart { index } => json!({"type": "text_start", "contentIndex": index}),
        StreamEvent::TextDelta { index, delta } => {
            json!({"type": "text_delta", "contentIndex": index, "delta": delta})
        }
        StreamEvent::TextEnd { index, content } => {
            json!({"type": "text_end", "contentIndex": index, "content": content})
        }
        StreamEvent::ThinkingStart { index } => {
            json!({"type": "thinking_start", "contentIndex": index})
        }
        StreamEvent::ThinkingDelta { index, delta } => {
            json!({"type": "thinking_delta", "contentIndex": index, "delta": delta})
        }
        StreamEvent::ThinkingEnd { index, content } => {
            json!({"type": "thinking_end", "contentIndex": index, "content": content})
        }
        StreamEvent::ToolCallStart { index, id, name } => {
            json!({"type": "toolcall_start", "contentIndex": index, "id": id, "toolName": name})
        }
        StreamEvent::ToolCallDelta { index, delta } => {
            json!({"type": "toolcall_delta", "contentIndex": index, "delta": delta})
        }
        StreamEvent::ToolCallEnd { index, tool_call } => {
            json!({"type": "toolcall_end", "contentIndex": index, "toolCall": tool_call})
        }
        StreamEvent::Usage(u) => json!({"type": "usage", "usage": u}),
    }
}

impl AgentEvent {
    /// Pi JSON event stream record (`type` + fields).
    pub fn to_json(&self) -> Value {
        match self {
            Self::AgentStart => json!({"type": "agent_start"}),
            Self::TurnStart { turn } => json!({"type": "turn_start", "turn": turn}),
            Self::MessageStart { message } => json!({"type": "message_start", "message": message}),
            Self::Stream { event, usage } => {
                json!({"type": "message_update", "usage": usage, "assistantMessageEvent": stream_event_json(event)})
            }
            Self::MessageEnd { message } => json!({"type": "message_end", "message": message}),
            Self::ToolExecutionStart { call, summary } => {
                json!({"type": "tool_execution_start", "toolCallId": call.id, "toolName": call.name, "args": call.arguments, "summary": summary})
            }
            Self::ToolExecutionUpdate {
                call_id,
                tool_name,
                partial,
            } => {
                json!({"type": "tool_execution_update", "toolCallId": call_id, "toolName": tool_name, "partialResult": {"content": [{"type": "text", "text": partial}]}})
            }
            Self::ToolExecutionEnd { call, result } => json!({
                "type": "tool_execution_end", "toolCallId": call.id, "toolName": call.name,
                "result": {"content": result.content, "details": result.details}, "isError": result.is_error
            }),
            Self::PermissionRequest {
                id,
                call,
                summary,
                reason,
                preview,
                suggested_rule,
            } => json!({
                "type": "permission_request", "id": id, "toolCallId": call.id, "toolName": call.name, "args": call.arguments,
                "summary": summary, "reason": reason, "preview": preview, "suggestedRule": suggested_rule
            }),
            Self::PermissionResolved { id, approved } => {
                json!({"type": "permission_resolved", "id": id, "approved": approved})
            }
            Self::TurnEnd {
                message,
                tool_results,
            } => {
                json!({"type": "turn_end", "message": Message::Assistant(message.clone()), "toolResults": tool_results})
            }
            Self::QueueUpdate {
                steering,
                follow_up,
            } => json!({"type": "queue_update", "steering": steering, "followUp": follow_up}),
            Self::AutoRetryStart {
                attempt,
                max_attempts,
                delay_ms,
                error,
            } => {
                json!({"type": "auto_retry_start", "attempt": attempt, "maxAttempts": max_attempts, "delayMs": delay_ms, "errorMessage": error})
            }
            Self::AutoRetryEnd { attempt, success } => {
                json!({"type": "auto_retry_end", "attempt": attempt, "success": success})
            }
            Self::AutoCompactionStart { reason } => {
                json!({"type": "auto_compaction_start", "reason": reason})
            }
            Self::AutoCompactionEnd {
                summary,
                tokens_before,
                aborted,
                error,
            } => json!({
                "type": "auto_compaction_end", "aborted": aborted, "willRetry": false, "errorMessage": error,
                "result": summary.as_ref().map(|s| json!({"summary": s, "tokensBefore": tokens_before}))
            }),
            Self::Notice { level, message } => {
                json!({"type": "notice", "level": level, "message": message})
            }
            Self::AgentEnd {
                messages,
                aborted,
                error,
            } => {
                json!({"type": "agent_end", "messages": messages, "willRetry": false, "aborted": aborted, "errorMessage": error})
            }
            Self::AgentSettled { aborted } => json!({"type": "agent_settled", "aborted": aborted}),
        }
    }
}

/// How the user answered a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Once,
    /// Allow and save the suggested rule for the rest of the session.
    Always,
    Deny,
}

pub type ApprovalSender = oneshot::Sender<Approval>;

/// Shared queues the UI or RPC client pushes into while the agent runs.
#[derive(Debug, Default)]
pub struct Queues {
    pub steering: Mutex<VecDeque<String>>,
    pub follow_up: Mutex<VecDeque<String>>,
}

impl Queues {
    pub fn snapshot(&self) -> (Vec<String>, Vec<String>) {
        let s = self
            .steering
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default();
        let f = self
            .follow_up
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default();
        (s, f)
    }

    pub fn clear(&self) -> (Vec<String>, Vec<String>) {
        let s = self
            .steering
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        let f = self
            .follow_up
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        (s, f)
    }

    fn take(q: &Mutex<VecDeque<String>>, mode: QueueMode) -> Vec<String> {
        let Ok(mut q) = q.lock() else {
            return Vec::new();
        };
        match mode {
            QueueMode::All => q.drain(..).collect(),
            QueueMode::OneAtATime => q.pop_front().into_iter().collect(),
        }
    }
}

/// Called before each model request with the current messages; may
/// replace them (compaction). Returns `None` to leave them unchanged.
pub type ContextHook = Arc<
    dyn for<'a> Fn(
            &'a [Message],
            &'a ModelInfo,
            &'a AbortSignal,
        ) -> crate::provider::BoxFuture<'a, Option<CompactionOutcome>>
        + Send
        + Sync,
>;

/// Called with every message as soon as it is final, in order, so a
/// session file can record the run as it happens.
pub type MessageSink = Arc<dyn Fn(&Message) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct CompactionOutcome {
    pub messages: Vec<Message>,
    pub summary: String,
    pub tokens_before: u64,
}

/// Static configuration for one agent.
#[derive(Clone)]
pub struct AgentConfig {
    pub model: ModelInfo,
    pub thinking: ThinkingLevel,
    pub system_prompt: String,
    pub max_turns: u32,
    pub retry: RetrySettings,
    pub steering_mode: QueueMode,
    pub follow_up_mode: QueueMode,
}

pub struct Agent {
    pub config: AgentConfig,
    pub provider: Arc<dyn Provider>,
    pub tools: Vec<Arc<dyn Tool>>,
    pub ctx: ToolContext,
    pub gate: Arc<Gate>,
    pub queues: Arc<Queues>,
    /// Hook that may compact the context before a model call.
    pub before_request: Option<ContextHook>,
    /// Receives every message added during a run (for session persistence).
    pub on_message: Option<MessageSink>,
}

pub struct RunHandles<'a> {
    pub events: &'a mpsc::UnboundedSender<AgentEvent>,
    /// Receives (request id, sender) for each permission request.
    pub approvals: &'a mpsc::UnboundedSender<(String, ApprovalSender)>,
    pub abort: &'a AbortSignal,
}

/// Result of one prompt run.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    /// Messages added during the run (user, assistant, tool results).
    pub new_messages: Vec<Message>,
    pub aborted: bool,
    pub error: Option<String>,
    pub turns: u32,
    pub usage: Usage,
    /// Set when compaction replaced earlier context during the run.
    pub compacted: Option<CompactionOutcome>,
}

fn tool_error(call: &ToolCall, text: impl Into<String>) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: vec![Content::text(text)],
        is_error: true,
        details: None,
        timestamp: now_ms(),
    }
}

fn to_result(call: &ToolCall, out: ToolOutput) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: out.content,
        is_error: out.is_error,
        details: out.details,
        timestamp: now_ms(),
    }
}

/// Tool arguments as a JSON object. Providers send an object or a JSON
/// string; anything else (including invalid JSON) is `None`. A missing
/// argument list is an empty object.
fn parse_args(raw: &Value) -> Option<Value> {
    match raw {
        Value::Object(_) => Some(raw.clone()),
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object),
        _ => Some(json!({})),
    }
}

impl Agent {
    fn record(&self, list: &mut Vec<Message>, m: Message) {
        if let Some(sink) = &self.on_message {
            sink(&m);
        }
        list.push(m);
    }

    /// Schemas sent to the model: the active tools (see `tools::loading`).
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        crate::tools::loading::active_specs(&self.tools, &self.ctx.tool_set)
    }

    pub fn find_tool(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.iter().find(|t| t.name() == name)
    }

    /// Runs one prompt to completion. `history` is the conversation so far
    /// (already compacted if needed); `prompt` is appended as a user message.
    pub async fn run(
        &self,
        history: &[Message],
        prompt: Vec<Content>,
        h: RunHandles<'_>,
    ) -> RunOutcome {
        let emit = |e: AgentEvent| {
            let _ = h.events.send(e);
        };
        let mut messages: Vec<Message> = history.to_vec();
        let mut new_messages: Vec<Message> = Vec::new();
        let mut usage = Usage::default();
        let mut compacted = None;
        let mut turns = 0u32;
        let mut error: Option<String> = None;

        emit(AgentEvent::AgentStart);
        let first = Message::User(crate::types::UserMessage {
            content: prompt,
            timestamp: now_ms(),
        });
        emit(AgentEvent::MessageStart {
            message: first.clone(),
        });
        emit(AgentEvent::MessageEnd {
            message: first.clone(),
        });
        messages.push(first.clone());
        self.record(&mut new_messages, first);

        'outer: loop {
            loop {
                if h.abort.is_aborted() {
                    break 'outer;
                }
                if turns >= self.config.max_turns {
                    error = Some(format!(
                        "stopped after {} turns (max_turns limit)",
                        self.config.max_turns
                    ));
                    emit(AgentEvent::Notice {
                        level: "warning",
                        message: error.clone().unwrap_or_default(),
                    });
                    break 'outer;
                }
                if let Some(hook) = &self.before_request
                    && let Some(outcome) = hook(&messages, &self.config.model, h.abort).await
                {
                    emit(AgentEvent::AutoCompactionStart {
                        reason: "threshold".into(),
                    });
                    emit(AgentEvent::AutoCompactionEnd {
                        summary: Some(outcome.summary.clone()),
                        tokens_before: outcome.tokens_before,
                        aborted: false,
                        error: None,
                    });
                    messages = outcome.messages.clone();
                    compacted = Some(outcome);
                }
                turns += 1;
                emit(AgentEvent::TurnStart { turn: turns });
                let assistant = match self.stream_with_retry(&messages, &h).await {
                    Ok(a) => a,
                    Err(e) => {
                        error = Some(e.to_string());
                        let mut failed = AssistantMessage::empty(&self.config.model);
                        failed.stop_reason = StopReason::Error;
                        failed.error_message = Some(e.to_string());
                        emit(AgentEvent::MessageEnd {
                            message: Message::Assistant(failed.clone()),
                        });
                        emit(AgentEvent::TurnEnd {
                            message: failed.clone(),
                            tool_results: Vec::new(),
                        });
                        self.record(&mut new_messages, Message::Assistant(failed));
                        break 'outer;
                    }
                };
                usage.add(&assistant.usage);
                let am = Message::Assistant(assistant.clone());
                emit(AgentEvent::MessageEnd {
                    message: am.clone(),
                });
                messages.push(am.clone());
                self.record(&mut new_messages, am);

                if assistant.stop_reason == StopReason::Aborted {
                    emit(AgentEvent::TurnEnd {
                        message: assistant,
                        tool_results: Vec::new(),
                    });
                    break 'outer;
                }
                let calls: Vec<ToolCall> = assistant.tool_calls().into_iter().cloned().collect();
                let results = if calls.is_empty() {
                    Vec::new()
                } else {
                    self.run_tools(&calls, &h).await
                };
                for r in &results {
                    // Subagents report what their own model calls cost.
                    if let Some(u) = crate::subagent::subagent_usage(r.details.as_ref()) {
                        usage.add(&u);
                    }
                    let m = Message::ToolResult(r.clone());
                    messages.push(m.clone());
                    self.record(&mut new_messages, m);
                }
                emit(AgentEvent::TurnEnd {
                    message: assistant.clone(),
                    tool_results: results,
                });
                if h.abort.is_aborted() {
                    break 'outer;
                }

                let steering = Queues::take(&self.queues.steering, self.config.steering_mode);
                if !steering.is_empty() {
                    let (s, f) = self.queues.snapshot();
                    emit(AgentEvent::QueueUpdate {
                        steering: s,
                        follow_up: f,
                    });
                }
                for s in &steering {
                    let m = Message::user(s.clone());
                    emit(AgentEvent::MessageStart { message: m.clone() });
                    emit(AgentEvent::MessageEnd { message: m.clone() });
                    messages.push(m.clone());
                    self.record(&mut new_messages, m);
                }
                let more = !calls.is_empty() || !steering.is_empty();
                if !more {
                    if assistant.stop_reason == StopReason::Length {
                        emit(AgentEvent::Notice {
                            level: "warning",
                            message:
                                "the model hit its output token limit; the reply may be cut off"
                                    .into(),
                        });
                    }
                    break;
                }
            }
            let follow = Queues::take(&self.queues.follow_up, self.config.follow_up_mode);
            if follow.is_empty() {
                break;
            }
            let (s, f) = self.queues.snapshot();
            emit(AgentEvent::QueueUpdate {
                steering: s,
                follow_up: f,
            });
            for text in follow {
                let m = Message::user(text);
                emit(AgentEvent::MessageStart { message: m.clone() });
                emit(AgentEvent::MessageEnd { message: m.clone() });
                messages.push(m.clone());
                self.record(&mut new_messages, m);
            }
        }
        let aborted = h.abort.is_aborted();
        emit(AgentEvent::AgentEnd {
            messages: new_messages.clone(),
            aborted,
            error: error.clone(),
        });
        emit(AgentEvent::AgentSettled { aborted });
        RunOutcome {
            new_messages,
            aborted,
            error,
            turns,
            usage,
            compacted,
        }
    }

    async fn stream_with_retry(
        &self,
        messages: &[Message],
        h: &RunHandles<'_>,
    ) -> Result<AssistantMessage> {
        let specs = self.tool_specs();
        let req = ProviderRequest {
            model: &self.config.model,
            system: &self.config.system_prompt,
            messages,
            tools: &specs,
            thinking: self.config.thinking,
            max_tokens: None,
        };
        let mut attempt = 0u32;
        loop {
            let events = h.events.clone();
            let mut live = Usage::default();
            let mut started = false;
            let model = self.config.model.clone();
            let mut sink = |e: StreamEvent| {
                if !started {
                    started = true;
                    let _ = events.send(AgentEvent::MessageStart {
                        message: Message::Assistant(AssistantMessage::empty(&model)),
                    });
                }
                if let StreamEvent::Usage(u) = &e {
                    live = *u;
                }
                let _ = events.send(AgentEvent::Stream {
                    event: e,
                    usage: live,
                });
            };
            match self.provider.stream(req, &mut sink, h.abort).await {
                Ok(msg) => {
                    if attempt > 0 {
                        let _ = h.events.send(AgentEvent::AutoRetryEnd {
                            attempt,
                            success: true,
                        });
                    }
                    return Ok(msg);
                }
                Err(e)
                    if self.config.retry.enabled
                        && e.is_retryable()
                        && attempt < self.config.retry.max_retries
                        && !h.abort.is_aborted() =>
                {
                    attempt += 1;
                    let Some(delay) = retry_delay(
                        attempt,
                        self.config.retry.base_delay_ms,
                        self.config.retry.max_delay_ms,
                        e.retry_after(),
                    ) else {
                        return Err(e);
                    };
                    let _ = h.events.send(AgentEvent::AutoRetryStart {
                        attempt,
                        max_attempts: self.config.retry.max_retries,
                        delay_ms: delay.as_millis() as u64,
                        error: e.to_string(),
                    });
                    tokio::select! {
                        () = tokio::time::sleep(delay) => {}
                        () = h.abort.cancelled() => return Err(AgentError::Aborted),
                    }
                }
                Err(e) => {
                    if attempt > 0 {
                        let _ = h.events.send(AgentEvent::AutoRetryEnd {
                            attempt,
                            success: false,
                        });
                    }
                    return Err(e);
                }
            }
        }
    }

    /// Runs one assistant message's tool calls. Results come back in call order.
    async fn run_tools(&self, calls: &[ToolCall], h: &RunHandles<'_>) -> Vec<ToolResultMessage> {
        let mut results: Vec<Option<ToolResultMessage>> = vec![None; calls.len()];
        let mut i = 0;
        let parallel = |c: &ToolCall| {
            let Some(t) = self.find_tool(&c.name) else {
                return false;
            };
            parse_args(&c.arguments).is_some_and(|a| t.parallel_safe(&a, self.gate.mode))
        };
        while i < calls.len() {
            if h.abort.is_aborted() {
                break;
            }
            if parallel(&calls[i]) {
                let mut j = i;
                while j < calls.len() && parallel(&calls[j]) {
                    j += 1;
                }
                let futs = calls[i..j].iter().map(|c| self.run_one(c, h));
                for (k, r) in futures_util::future::join_all(futs)
                    .await
                    .into_iter()
                    .enumerate()
                {
                    results[i + k] = Some(r);
                }
                i = j;
            } else {
                results[i] = Some(self.run_one(&calls[i], h).await);
                i += 1;
            }
        }
        calls
            .iter()
            .zip(results)
            .map(|(c, r)| {
                r.unwrap_or_else(|| {
                    tool_error(
                        c,
                        "Skipped: the run was aborted before this tool call started.",
                    )
                })
            })
            .collect()
    }

    /// Adds repository notes to a finished tool call: instructions from a
    /// nested AGENTS.md the first time a file below it is touched, and the
    /// impact of an edit. Marks edited files for re-indexing.
    async fn annotate(&self, kind: ToolKind, facts: &CallFacts, out: &mut ToolOutput) {
        if out.is_error || !matches!(kind, ToolKind::Read | ToolKind::Edit) {
            return;
        }
        let inside: Vec<std::path::PathBuf> = facts
            .paths
            .iter()
            .filter(|p| p.starts_with(&self.ctx.cwd) && **p != self.ctx.cwd)
            .cloned()
            .collect();
        let mut notes: Vec<String> = Vec::new();
        if kind == ToolKind::Edit && !inside.is_empty() {
            self.ctx.repo.mark_dirty(&inside);
            let diff = out
                .details
                .as_ref()
                .and_then(|d| d.get("diff"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let changed = crate::repo::notes::added_lines(&diff);
            if !changed.is_empty() {
                let idx = self.ctx.repo.get_async().await;
                for (path, lines) in changed.iter().take(3) {
                    let path = path.rsplit(" → ").next().unwrap_or(path);
                    if let Some(n) = crate::repo::notes::impact_note(&idx, path, lines) {
                        notes.push(if changed.len() > 1 {
                            format!("{path}: {n}")
                        } else {
                            n
                        });
                    }
                }
            }
        }
        let guides = crate::repo::notes::new_guides(&self.ctx.cwd, &inside, &self.ctx.guides_seen);
        if !guides.is_empty() {
            notes.push(
                self.ctx
                    .redactor
                    .redact(&crate::repo::notes::render_guides(&guides)),
            );
        }
        if !notes.is_empty() {
            out.content
                .push(Content::text(format!("\n{}", notes.join("\n\n"))));
        }
    }

    async fn run_one(&self, call: &ToolCall, h: &RunHandles<'_>) -> ToolResultMessage {
        let emit = |e: AgentEvent| {
            let _ = h.events.send(e);
        };
        let Some(tool) = self.find_tool(&call.name).cloned() else {
            let names: Vec<&str> = self.tools.iter().map(|t| t.name()).collect();
            let r = to_result(
                call,
                engine::error(
                    engine::ErrorKind::UnknownTool,
                    format!("unknown tool '{}'", call.name),
                    Some(&format!("available tools: {}", names.join(", "))),
                ),
            );
            emit(AgentEvent::ToolExecutionStart {
                call: call.clone(),
                summary: call.name.clone(),
            });
            emit(AgentEvent::ToolExecutionEnd {
                call: call.clone(),
                result: r.clone(),
            });
            return r;
        };
        let parsed = parse_args(&call.arguments)
            .ok_or_else(|| vec!["arguments were not valid JSON".to_string()]);
        let args = match parsed.and_then(|a| engine::validate(&tool.parameters(), &a)) {
            Ok(v) => v,
            Err(problems) => {
                let r = to_result(
                    call,
                    engine::error(
                        engine::ErrorKind::InvalidArguments,
                        problems.join("; "),
                        Some(&format!(
                            "{}({})",
                            tool.name(),
                            engine::signature(&tool.parameters())
                        )),
                    ),
                );
                emit(AgentEvent::ToolExecutionStart {
                    call: call.clone(),
                    summary: tool.name().into(),
                });
                emit(AgentEvent::ToolExecutionEnd {
                    call: call.clone(),
                    result: r.clone(),
                });
                return r;
            }
        };
        let summary = tool.summary(&args);
        let facts = CallFacts::from_call(tool.as_ref(), &args, &self.ctx);

        match self.gate.check(&facts) {
            Decision::Allow => {}
            Decision::Deny { reason } => {
                let r = tool_error(
                    call,
                    format!(
                        "Permission denied: {reason}. Do not retry this call; choose a different approach or ask the user."
                    ),
                );
                emit(AgentEvent::ToolExecutionStart {
                    call: call.clone(),
                    summary,
                });
                emit(AgentEvent::ToolExecutionEnd {
                    call: call.clone(),
                    result: r.clone(),
                });
                return r;
            }
            Decision::Ask { reason } => {
                let id = format!("perm-{}", uuid::Uuid::new_v4().simple());
                let rule = self.gate.suggest_rule(&facts);
                let (tx, rx) = oneshot::channel();
                emit(AgentEvent::PermissionRequest {
                    id: id.clone(),
                    call: call.clone(),
                    summary: summary.clone(),
                    reason,
                    preview: tool.preview(&args, &self.ctx),
                    suggested_rule: rule.to_string(),
                });
                let answer = if h.approvals.send((id.clone(), tx)).is_err() {
                    Approval::Deny
                } else {
                    tokio::select! {
                        a = rx => a.unwrap_or(Approval::Deny),
                        () = h.abort.cancelled() => Approval::Deny,
                    }
                };
                emit(AgentEvent::PermissionResolved {
                    id,
                    approved: answer != Approval::Deny,
                });
                match answer {
                    Approval::Deny => {
                        let r = tool_error(
                            call,
                            "The user declined this tool call. Do not retry it; ask what they want instead.",
                        );
                        emit(AgentEvent::ToolExecutionStart {
                            call: call.clone(),
                            summary,
                        });
                        emit(AgentEvent::ToolExecutionEnd {
                            call: call.clone(),
                            result: r.clone(),
                        });
                        return r;
                    }
                    Approval::Always => self.gate.add_rule(rule),
                    Approval::Once => {}
                }
            }
        }

        emit(AgentEvent::ToolExecutionStart {
            call: call.clone(),
            summary,
        });
        let events = h.events.clone();
        let (cid, cname) = (call.id.clone(), call.name.clone());
        let progress = move |chunk: &str| {
            let _ = events.send(AgentEvent::ToolExecutionUpdate {
                call_id: cid.clone(),
                tool_name: cname.clone(),
                partial: chunk.to_string(),
            });
        };
        // A call to a deferred tool loads it for the rest of the session.
        let loaded_now = self.ctx.tool_set.activate(&[tool.name()]);
        let limit = self.ctx.engine.timeout_for(tool.kind());
        let retries = if tool.kind() == ToolKind::Read {
            self.ctx.engine.read_retries
        } else {
            0
        };
        let mut attempt = 0u32;
        let mut out: ToolOutput = loop {
            let run = tool.execute_scoped(
                args.clone(),
                CallScope {
                    agent: self,
                    call_id: &call.id,
                    events: h.events,
                    approvals: h.approvals,
                    abort: h.abort,
                    progress: &progress,
                },
            );
            let o = match limit {
                Some(d) => match tokio::time::timeout(d, run).await {
                    Ok(o) => o,
                    Err(_) => engine::error(
                        engine::ErrorKind::Timeout,
                        format!(
                            "{} did not finish within {} s and was stopped",
                            tool.name(),
                            d.as_secs()
                        ),
                        Some(
                            "narrow the request (path, glob, limit) or use bash with an explicit timeout",
                        ),
                    ),
                },
                None => run.await,
            };
            if attempt < retries && engine::transient(&o) && !h.abort.is_aborted() {
                attempt += 1;
                continue;
            }
            break o;
        };
        self.annotate(tool.kind(), &facts, &mut out).await;
        engine::cap_output(&mut out, self.ctx.engine.max_output_chars);
        engine::tag_error(&mut out);
        if !loaded_now.is_empty() && self.ctx.tool_set.is_dynamic() {
            out.content.push(Content::text(format!(
                "\n[{} is now loaded for the rest of the session.]",
                tool.name()
            )));
        }
        if attempt > 0
            && let Some(Value::Object(d)) = out.details.as_mut()
        {
            d.insert("retries".into(), json!(attempt));
        }
        let result = ToolResultMessage {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            content: out.content,
            is_error: out.is_error,
            details: out.details,
            timestamp: now_ms(),
        };
        emit(AgentEvent::ToolExecutionEnd {
            call: call.clone(),
            result: result.clone(),
        });
        result
    }
}

/// Drains approval requests by answering each with `answer` (headless use).
pub fn auto_approver(
    answer: Approval,
) -> (
    mpsc::UnboundedSender<(String, ApprovalSender)>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
    let task = tokio::spawn(async move {
        while let Some((_, reply)) = rx.recv().await {
            let _ = reply.send(answer);
        }
    });
    (tx, task)
}

/// Upper bound for how long a headless caller waits on one run.
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(60 * 60);
