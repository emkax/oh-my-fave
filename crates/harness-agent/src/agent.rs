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
    /// The completion gate's decision: a verification round or the final status.
    Verification {
        status: CompletionStatus,
        round: u32,
        summary: String,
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
            Self::Verification {
                status,
                round,
                summary,
            } => {
                json!({"type": "verification", "status": status, "round": round, "summary": summary})
            }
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

/// What the router needs to know about the run for the next request.
struct Routing {
    class: crate::router::TaskClass,
    escalate: u8,
    run_spent_usd: f64,
}

/// Run-local state shared by the loop and its tool calls.
struct RunCtx<'a> {
    h: RunHandles<'a>,
    stop: std::sync::Mutex<crate::stop::StopController>,
}

impl<'a> std::ops::Deref for RunCtx<'a> {
    type Target = RunHandles<'a>;
    fn deref(&self) -> &RunHandles<'a> {
        &self.h
    }
}

/// What the completion gate concluded about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionStatus {
    /// Changes passed verification and every acceptance criterion has evidence.
    Verified,
    /// Verification is still failing after the last repair round.
    Failed,
    /// Checks passed but acceptance criteria are still open, or the model
    /// was asked to verify and did not.
    Unverified,
    /// No compiler, type checker or tests could be found for the changes.
    Unverifiable,
    /// The run changed no files.
    NoChanges,
    /// Verification could not run (denied, declined or aborted).
    NotChecked,
    /// A verification round failed; the model was asked to repair.
    Repairing,
    /// The stop controller ended the run (loop, no progress, budget).
    Stopped,
}

impl CompletionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Unverified => "unverified",
            Self::Unverifiable => "unverifiable",
            Self::NoChanges => "no_changes",
            Self::NotChecked => "not_checked",
            Self::Repairing => "repairing",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub status: CompletionStatus,
    /// Verification rounds run by the gate.
    pub rounds: u32,
    pub summary: String,
    /// Claims in the final reply that the evidence does not support.
    pub contradictions: Vec<String>,
    /// Why the stop controller ended the run.
    pub halt: Option<crate::stop::Halt>,
}

enum GateStep {
    /// Feedback was added; let the model continue.
    Continue,
    Done(Completion),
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
    /// The completion gate's verdict (when the gate is on and the run ended normally).
    pub completion: Option<Completion>,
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
        let h = RunCtx {
            h,
            stop: std::sync::Mutex::new(crate::stop::StopController::new(
                self.ctx.stop.as_ref().clone(),
            )),
        };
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
        if let Ok(mut st) = self.ctx.task.lock() {
            let text: String = prompt
                .iter()
                .filter_map(|c| match c {
                    Content::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            st.seed_objective(&text);
        }
        // Task class for routing: fixed by the caller, else from the prompt.
        let class = self.ctx.route.class.unwrap_or_else(|| {
            let text: String = prompt
                .iter()
                .filter_map(|c| match c {
                    Content::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            crate::router::classify(&text).class
        });
        let mut escalate = 0u8;
        let mut last_model: Option<String> = None;
        let mut tool_turns = 0u32;
        // Plan drift already reported in this run.
        let mut drift_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let gate_on = self.ctx.verify.gate && self.ctx.depth == 0;
        let edits_at_start = self.ctx.task.lock().map(|t| t.edit_count).unwrap_or(0);
        let git_before = if gate_on {
            self.git_snapshot().await
        } else {
            None
        };
        let mut rounds = 0u32;
        let mut completion: Option<Completion> = None;
        let mut pending_warning: Option<String> = None;
        let mut claims_corrected = false;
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
                if let Ok(mut st) = self.ctx.task.lock() {
                    st.turn += 1;
                }
                if let Some(w) = pending_warning.take() {
                    self.inject(
                        format!("<harness-loop-check>\n{w}\n</harness-loop-check>"),
                        &mut messages,
                        &mut new_messages,
                        &h,
                    );
                }
                let request = self.request_view(&messages, &h);
                let mut retries = 0u32;
                let routing = Routing {
                    class,
                    escalate,
                    run_spent_usd: usage.cost.total,
                };
                let streamed = self
                    .stream_routed(&request, &h.h, &mut retries, &routing, &mut last_model)
                    .await;
                if let Ok(mut st) = h.stop.lock() {
                    st.record_retries(retries);
                }
                let assistant = match streamed {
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
                let mut results = if calls.is_empty() {
                    Vec::new()
                } else {
                    self.run_tools(&calls, &h).await
                };
                // Recite the task state at the end of the context every few
                // tool turns, so the plan stays in view in long runs.
                if !results.is_empty() {
                    tool_turns += 1;
                    let every = self.ctx.context.recite_every;
                    if every > 0
                        && tool_turns.is_multiple_of(every)
                        && let Ok(st) = self.ctx.task.lock()
                        && !st.is_empty()
                        && let Some(last) = results.last_mut()
                    {
                        last.content
                            .push(Content::text(format!("\n{}", st.digest())));
                    }
                    // Facts that contradict the plan: ask for a revision once.
                    if self.ctx.context.adaptive_plan
                        && let Ok(st) = self.ctx.task.lock()
                        && let Some(d) = st.drift()
                        && drift_seen.insert(d.key)
                        && let Some(last) = results.last_mut()
                    {
                        last.content.push(Content::text(format!(
                            "\n<plan-check>{}</plan-check>",
                            d.message
                        )));
                    }
                }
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
                let fp = self
                    .ctx
                    .task
                    .lock()
                    .map(|t| crate::stop::fingerprint(&t))
                    .unwrap_or(0);
                let check = h
                    .stop
                    .lock()
                    .map(|mut st| st.after_turn(&assistant.text(), !calls.is_empty(), &usage, fp))
                    .unwrap_or(crate::stop::TurnCheck::Continue);
                match check {
                    crate::stop::TurnCheck::Continue => {}
                    crate::stop::TurnCheck::Warn(w) => {
                        pending_warning = Some(w);
                        escalate = (escalate + 1).min(2);
                    }
                    crate::stop::TurnCheck::Halt(halt) => {
                        let msg = format!("stopped by the stop controller: {}", halt.detail);
                        emit(AgentEvent::Notice {
                            level: "warning",
                            message: format!("Stopped: {}.", halt.detail),
                        });
                        emit(AgentEvent::Verification {
                            status: CompletionStatus::Stopped,
                            round: rounds,
                            summary: halt.detail.clone(),
                        });
                        completion = Some(Completion {
                            status: CompletionStatus::Stopped,
                            rounds,
                            summary: halt.detail.clone(),
                            contradictions: Vec::new(),
                            halt: Some(halt),
                        });
                        error = Some(msg);
                        break 'outer;
                    }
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
                    if gate_on && !h.abort.is_aborted() {
                        match self
                            .completion_gate(
                                &mut rounds,
                                edits_at_start,
                                &git_before,
                                &mut messages,
                                &mut new_messages,
                                &h,
                            )
                            .await
                        {
                            GateStep::Continue => {
                                let failed =
                                    self.ctx.task.lock().is_ok_and(|t| {
                                        t.last_check(None).is_some_and(|c| !c.passed)
                                    });
                                if failed {
                                    escalate = (escalate + 1).min(2);
                                }
                                continue;
                            }
                            GateStep::Done(c) => completion = Some(c),
                        }
                    }
                    // Claims in the final reply must match the evidence.
                    if self.ctx.stop.enabled && self.ctx.depth == 0 && !h.abort.is_aborted() {
                        let found = self
                            .ctx
                            .task
                            .lock()
                            .map(|t| crate::stop::contradictions(&assistant.text(), &t))
                            .unwrap_or_default();
                        let final_status = completion.as_ref().map(|c| c.status);
                        let severe: Vec<String> = found
                            .iter()
                            .filter(|c| c.severe)
                            .map(|c| c.detail.clone())
                            .collect();
                        if !severe.is_empty()
                            && !claims_corrected
                            && !matches!(
                                final_status,
                                Some(CompletionStatus::Failed | CompletionStatus::Stopped)
                            )
                        {
                            claims_corrected = true;
                            self.inject(
                                format!(
                                    "<harness-claim-check>\nYour reply {}. Either run the check that shows it (diagnostics, the tests, or verify) or correct the reply so it says what was and was not verified.\n</harness-claim-check>",
                                    severe.join("; it ")
                                ),
                                &mut messages,
                                &mut new_messages,
                                &h,
                            );
                            completion = None;
                            continue;
                        }
                        if !found.is_empty() {
                            let details: Vec<String> =
                                found.iter().map(|c| c.detail.clone()).collect();
                            emit(AgentEvent::Notice {
                                level: "warning",
                                message: format!("The final reply {}.", details.join("; it ")),
                            });
                            match completion.as_mut() {
                                Some(c) => c.contradictions = details,
                                None => completion = Some(Completion {
                                    status: CompletionStatus::Unverified,
                                    rounds,
                                    summary:
                                        "the final reply makes claims the evidence does not support"
                                            .into(),
                                    contradictions: details,
                                    halt: None,
                                }),
                            }
                        }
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
            completion,
        }
    }

    /// Streams one model request through the router: the chain is tried
    /// in order, each model with retries for transient errors, and a
    /// provider error moves to the next model.
    async fn stream_routed(
        &self,
        messages: &[Message],
        h: &RunHandles<'_>,
        retries: &mut u32,
        routing: &Routing,
        last_model: &mut Option<String>,
    ) -> Result<AssistantMessage> {
        let specs = self.tool_specs();
        let input_tokens = crate::types::estimate_tokens(messages)
            + (self.config.system_prompt.len() as u64
                + specs
                    .iter()
                    .map(|s| s.description.len() as u64 + s.parameters.to_string().len() as u64)
                    .sum::<u64>())
            .div_ceil(4);
        let route = self.ctx.router.route(&crate::router::RouteQuery {
            class: routing.class,
            current: &self.config.model,
            current_provider: &self.provider,
            input_tokens,
            run_spent_usd: routing.run_spent_usd,
            run_budget_usd: self.ctx.stop.max_cost_usd,
            escalate: routing.escalate,
            scope: &self.ctx.route,
        })?;
        let d = &route.decision;
        if last_model.as_deref() != Some(d.model.as_str()) {
            if last_model.is_some() || d.model != crate::router::spec_of(&self.config.model) {
                let _ = h.events.send(AgentEvent::Notice {
                    level: "info",
                    message: format!(
                        "Model {} for {} ({} profile{}).",
                        d.model,
                        d.class.as_str(),
                        d.profile.as_str(),
                        d.reasons
                            .iter()
                            .find(|r| r.starts_with("escalated") || r.contains("budget"))
                            .map(|r| format!(": {r}"))
                            .unwrap_or_default()
                    ),
                });
            }
            *last_model = Some(d.model.clone());
        }
        let fallback = self.ctx.router.settings().fallback;
        let n = route.candidates.len();
        let mut last_err = None;
        for (i, cand) in route.candidates.iter().enumerate() {
            let last = i + 1 == n;
            let max_retries = if last || !fallback {
                self.config.retry.max_retries
            } else {
                self.config
                    .retry
                    .max_retries
                    .min(self.ctx.router.settings().retries_before_fallback)
            };
            // Another model gets the thinking level only if it can reason.
            let thinking = if cand.model.reasoning
                || cand.spec() == crate::router::spec_of(&self.config.model)
            {
                self.config.thinking
            } else {
                ThinkingLevel::Off
            };
            let req = ProviderRequest {
                model: &cand.model,
                system: &self.config.system_prompt,
                messages,
                tools: &specs,
                thinking,
                max_tokens: None,
            };
            let started = std::time::Instant::now();
            match self
                .stream_with_retry(req, cand.provider.as_ref(), h, retries, max_retries)
                .await
            {
                Ok(msg) => {
                    self.ctx
                        .router
                        .record_success(&cand.model, started.elapsed(), &msg.usage);
                    if i > 0 {
                        *last_model = Some(cand.spec());
                    }
                    return Ok(msg);
                }
                Err(e) => {
                    self.ctx.router.record_failure(&cand.model, &e);
                    if last || h.abort.is_aborted() || !crate::router::fallback_worthy(&e) {
                        return Err(e);
                    }
                    let next = route.candidates[i + 1].spec();
                    let _ = h.events.send(AgentEvent::Notice {
                        level: "warning",
                        message: format!("{} failed ({e}); falling back to {next}.", cand.spec()),
                    });
                    *retries += 1;
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| AgentError::Config("no model to route to".into())))
    }

    async fn stream_with_retry(
        &self,
        req: ProviderRequest<'_>,
        provider: &dyn Provider,
        h: &RunHandles<'_>,
        retries: &mut u32,
        max_retries: u32,
    ) -> Result<AssistantMessage> {
        let mut attempt = 0u32;
        loop {
            let events = h.events.clone();
            let mut live = Usage::default();
            let mut started = false;
            let model = req.model.clone();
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
            match provider.stream(req, &mut sink, h.abort).await {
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
                        && attempt < max_retries
                        && !h.abort.is_aborted() =>
                {
                    attempt += 1;
                    *retries += 1;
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
                        max_attempts: max_retries,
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
    async fn run_tools(&self, calls: &[ToolCall], h: &RunCtx<'_>) -> Vec<ToolResultMessage> {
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

    /// Changed files in the git work tree, relative to cwd.
    async fn git_snapshot(&self) -> Option<std::collections::BTreeSet<String>> {
        let top = crate::worktree::toplevel(&self.ctx.cwd)?;
        let files = crate::worktree::dirty_files(&self.ctx.cwd).await?;
        Some(
            files
                .into_iter()
                .filter_map(|p| {
                    let abs = top.join(&p);
                    abs.strip_prefix(&self.ctx.cwd)
                        .ok()
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                })
                .filter(|p| !p.starts_with(".ohmyfave/"))
                .collect(),
        )
    }

    fn inject(
        &self,
        text: String,
        messages: &mut Vec<Message>,
        new_messages: &mut Vec<Message>,
        h: &RunCtx<'_>,
    ) {
        let m = Message::user(text);
        let _ = h
            .events
            .send(AgentEvent::MessageStart { message: m.clone() });
        let _ = h.events.send(AgentEvent::MessageEnd { message: m.clone() });
        messages.push(m.clone());
        self.record(new_messages, m);
    }

    /// Decides whether the run may finish: verifies changes and, while
    /// rounds remain, sends failures back to the model to repair.
    async fn completion_gate(
        &self,
        rounds: &mut u32,
        edits_at_start: usize,
        git_before: &Option<std::collections::BTreeSet<String>>,
        messages: &mut Vec<Message>,
        new_messages: &mut Vec<Message>,
        h: &RunCtx<'_>,
    ) -> GateStep {
        let cfg = self.ctx.verify.clone();
        let max = cfg.max_repair_rounds.max(1);
        // Files changed by commands or subagents count too.
        if let (Some(before), Some(now)) = (git_before, self.git_snapshot().await) {
            let new: Vec<String> = now.difference(before).cloned().collect();
            if !new.is_empty()
                && let Ok(mut st) = self.ctx.task.lock()
            {
                let unseen: Vec<String> = new
                    .into_iter()
                    .filter(|p| !st.files_modified.contains(p))
                    .collect();
                if !unseen.is_empty() {
                    st.record_edit(&unseen);
                }
            }
        }
        let (edited, verified_after_edit, acceptance_open) = match self.ctx.task.lock() {
            Ok(st) => (
                st.edit_count > edits_at_start,
                st.checks
                    .iter()
                    .rev()
                    .find(|c| c.kind == "verify")
                    .is_some_and(|c| c.passed && c.edits_at == st.edit_count),
                st.acceptance
                    .iter()
                    .filter(|c| c.status != crate::state::CriterionStatus::Passed)
                    .map(|c| c.text.clone())
                    .collect::<Vec<_>>(),
            ),
            Err(_) => (false, false, Vec::new()),
        };
        let done = |status: CompletionStatus, round: u32, summary: String| {
            let _ = h.events.send(AgentEvent::Verification {
                status,
                round,
                summary: summary.clone(),
            });
            GateStep::Done(Completion {
                status,
                rounds: round,
                summary,
                contradictions: Vec::new(),
                halt: None,
            })
        };
        if !edited {
            return done(
                CompletionStatus::NoChanges,
                *rounds,
                "no files changed".into(),
            );
        }
        let acceptance_ok = !cfg.require_acceptance || acceptance_open.is_empty();
        if verified_after_edit && acceptance_ok {
            return done(
                CompletionStatus::Verified,
                *rounds,
                "verified by the model's own verify run".into(),
            );
        }
        if *rounds >= max {
            let status = if verified_after_edit {
                CompletionStatus::Unverified
            } else {
                CompletionStatus::Failed
            };
            return done(
                status,
                *rounds,
                format!("stopped after {max} verification round(s)"),
            );
        }
        if !cfg.auto {
            *rounds += 1;
            self.inject(
                format!(
                    "<harness-verification round=\"{}/{max}\">\nYou changed files but have not verified them since the last change. Run verify (or diagnostics and the tests that cover the change), fix what fails, then finish. If verification is impossible here, say exactly why.\n</harness-verification>",
                    *rounds
                ),
                messages,
                new_messages,
                h,
            );
            return GateStep::Continue;
        }
        // Verified checks but open criteria: ask for evidence instead of re-running.
        if verified_after_edit && !acceptance_ok {
            *rounds += 1;
            let list: Vec<String> = acceptance_open
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{}. {c}", i + 1))
                .collect();
            self.inject(
                format!(
                    "<harness-verification round=\"{}/{max}\">\nChecks pass, but these acceptance criteria have no evidence yet:\n{}\nVerify each one (run the command that shows it) and record it with plan {{criterion: {{index, status, evidence}}}}, or explain why it cannot be verified.\n</harness-verification>",
                    *rounds,
                    list.join("\n")
                ),
                messages,
                new_messages,
                h,
            );
            let _ = h.events.send(AgentEvent::Verification {
                status: CompletionStatus::Unverified,
                round: *rounds,
                summary: "acceptance criteria open".into(),
            });
            return GateStep::Continue;
        }
        *rounds += 1;
        let call = ToolCall {
            id: format!("verify-auto-{}", uuid::Uuid::new_v4().simple()),
            name: "verify".into(),
            arguments: json!({}),
        };
        let result = self.run_one(&call, h).await;
        let verdict = result
            .details
            .as_ref()
            .and_then(|d| d.get("verdict"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let report = result.text();
        let first = report.lines().next().unwrap_or("").to_string();
        match verdict.as_str() {
            "pass" => {
                if acceptance_ok {
                    return done(CompletionStatus::Verified, *rounds, first);
                }
                if *rounds >= max {
                    return done(
                        CompletionStatus::Unverified,
                        *rounds,
                        "checks pass; acceptance criteria still open".into(),
                    );
                }
                self.inject(
                    format!(
                        "<harness-verification round=\"{}/{max}\">\n{report}\n\nThe checks pass, but the acceptance criteria above are not verified. Verify each one and record it with plan {{criterion: {{index, status, evidence}}}}, or explain why it cannot be verified.\n</harness-verification>",
                        *rounds
                    ),
                    messages,
                    new_messages,
                    h,
                );
                let _ = h.events.send(AgentEvent::Verification {
                    status: CompletionStatus::Unverified,
                    round: *rounds,
                    summary: first,
                });
                GateStep::Continue
            }
            "fail" => {
                if *rounds >= max {
                    return done(CompletionStatus::Failed, *rounds, first);
                }
                self.inject(
                    format!(
                        "<harness-verification round=\"{}/{max}\">\n{report}\n\nThe change is not done: fix the failures above with the smallest change that addresses their cause (do not weaken or delete tests), then finish. The harness verifies again when you stop.\n</harness-verification>",
                        *rounds
                    ),
                    messages,
                    new_messages,
                    h,
                );
                let _ = h.events.send(AgentEvent::Verification {
                    status: CompletionStatus::Repairing,
                    round: *rounds,
                    summary: first,
                });
                GateStep::Continue
            }
            "unverifiable" | "none" => done(
                CompletionStatus::Unverifiable,
                *rounds,
                if first.is_empty() {
                    "nothing to check".into()
                } else {
                    first
                },
            ),
            _ => done(
                CompletionStatus::NotChecked,
                *rounds,
                report
                    .lines()
                    .next()
                    .unwrap_or("verification did not run")
                    .to_string(),
            ),
        }
    }

    /// The messages for the next request after observation masking.
    fn request_view(&self, messages: &[Message], h: &RunCtx<'_>) -> Vec<Message> {
        let specs = self.tool_specs();
        let overhead = (self.config.system_prompt.len() as u64
            + specs
                .iter()
                .map(|s| s.description.len() as u64 + s.parameters.to_string().len() as u64)
                .sum::<u64>())
        .div_ceil(4);
        let summarize = |c: &ToolCall| {
            self.find_tool(&c.name)
                .map_or_else(|| c.name.clone(), |t| t.summary(&c.arguments))
        };
        let (view, newly) = crate::budget::view(
            messages,
            &self.ctx.observations,
            &self.ctx.context,
            self.config.model.context_window,
            overhead,
            &summarize,
        );
        if newly > 0 {
            let saved = self
                .ctx
                .observations
                .lock()
                .map(|s| s.saved_tokens)
                .unwrap_or(0);
            let _ = h.events.send(AgentEvent::Notice {
                level: "info",
                message: format!(
                    "Hid {newly} more old tool output(s) from the model to stay within the token budget (~{saved} tokens saved in total); recall brings them back."
                ),
            });
        }
        view
    }

    /// Records what a finished call means for the task state, and replaces
    /// an output identical to an earlier visible one by a pointer.
    fn record_call(
        &self,
        call: &ToolCall,
        tool: &dyn Tool,
        facts: &CallFacts,
        summary: &str,
        out: &mut ToolOutput,
    ) {
        let rel = |p: &std::path::PathBuf| self.ctx.display(p);
        let text = out.text_content();
        if let Ok(mut st) = self.ctx.task.lock() {
            if out.is_error {
                let kind = out
                    .details
                    .as_ref()
                    .and_then(|d| d["error"]["kind"].as_str())
                    .unwrap_or("failed")
                    .to_string();
                let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                st.record_error(tool.name(), &kind, &format!("{summary}: {first}"));
            } else if tool.kind() == ToolKind::Edit {
                let paths: Vec<String> = facts.paths.iter().map(rel).collect();
                st.record_edit(&paths);
            } else if tool.name() == "read" {
                let paths: Vec<String> = facts.paths.iter().map(rel).collect();
                st.record_read(&paths);
            }
            let details = out.details.clone().unwrap_or(Value::Null);
            match tool.name() {
                "bash"
                    if facts
                        .command
                        .as_deref()
                        .is_some_and(crate::state::is_test_command)
                        && details.get("background").is_none() =>
                {
                    let passed = details["exitCode"].as_i64() == Some(0);
                    st.record_check(
                        "test",
                        facts.command.as_deref().unwrap_or(""),
                        passed,
                        &crate::state::test_summary(&text),
                    );
                }
                "diagnostics" if details["passed"].is_boolean() => {
                    let first = text.lines().next().unwrap_or("");
                    st.record_check("diagnostics", summary, details["passed"] == true, first);
                }
                _ => {}
            }
        }
        let skip = matches!(
            tool.name(),
            "plan" | "recall" | "todo" | "tool_search" | "task"
        );
        if self.ctx.context.dedupe && !out.is_error && !skip && text.len() >= 400 {
            let prev = self
                .ctx
                .observations
                .lock()
                .ok()
                .and_then(|mut s| s.dedupe(&call.id, tool.name(), summary, &text));
            if let Some(prev) = prev {
                out.content = vec![Content::text(format!(
                    "[Same output as the earlier {} call (id \"{prev}\", {} chars); nothing changed since. Use recall with that id if it is no longer in view.]",
                    tool.name(),
                    text.len()
                ))];
            }
        }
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

    async fn run_one(&self, call: &ToolCall, h: &RunCtx<'_>) -> ToolResultMessage {
        let emit = |e: AgentEvent| {
            let _ = h.events.send(e);
        };
        let tool = self.find_tool(&call.name).cloned().or_else(|| {
            // The completion gate verifies even when --tools left verify out.
            (call.name == "verify" && call.id.starts_with("verify-auto-"))
                .then(|| Arc::new(crate::tools::verify::VerifyTool) as Arc<dyn Tool>)
        });
        let Some(tool) = tool else {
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
        // The harness's own verification calls are not loop-checked.
        let loop_checked = !call.id.starts_with("verify-auto-");
        if loop_checked
            && let Ok(mut st) = h.stop.lock()
            && let crate::stop::CallCheck::Block(msg) = st.before_call(tool.name(), &args)
        {
            let r = to_result(
                call,
                engine::error(engine::ErrorKind::LoopBlocked, msg, None),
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
        // Content before the change, for undo and the format review.
        let journaled = tool.kind() == ToolKind::Edit && tool.name() != "undo";
        let before = if journaled {
            crate::patch_intel::snapshot(&facts.paths)
        } else {
            Vec::new()
        };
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
        let call_summary = tool.summary(&args);
        if !before.is_empty() {
            let notes = if out.is_error {
                Vec::new()
            } else {
                crate::patch_intel::review(&self.ctx.cwd, &before)
            };
            let change = self
                .ctx
                .journal
                .lock()
                .ok()
                .and_then(|mut j| j.record(tool.name(), &call_summary, before));
            if let (Some(id), Some(Value::Object(d))) = (change, out.details.as_mut()) {
                d.insert("change".into(), json!(id));
            }
            if !notes.is_empty() {
                out.content.push(Content::text(format!(
                    "\nFormat check: {}.",
                    notes.join("; ")
                )));
            }
        }
        let raw_text = out.text_content();
        let raw_error = out.is_error;
        self.annotate(tool.kind(), &facts, &mut out).await;
        engine::cap_output(&mut out, self.ctx.engine.max_output_chars);
        engine::tag_error(&mut out);
        self.record_call(call, tool.as_ref(), &facts, &call_summary, &mut out);
        if loop_checked
            && let Some(note) = h
                .stop
                .lock()
                .ok()
                .and_then(|mut st| st.after_call(tool.name(), &args, &raw_text, raw_error))
        {
            out.content.push(Content::text(format!("\n{note}")));
        }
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
