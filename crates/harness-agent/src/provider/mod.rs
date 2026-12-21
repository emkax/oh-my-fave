//! Model providers. Each provider streams one assistant message, emitting
//! Pi-style content-block events (`text_delta`, `toolcall_end`, ...) and
//! returning the final [`AssistantMessage`].

pub mod anthropic;
pub mod openai;
pub mod scripted;
pub mod sse;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::abort::AbortSignal;
use crate::error::{AgentError, ProviderErrorKind, Result};
use crate::model::{Api, ModelInfo, ThinkingLevel};
use crate::types::{
    AssistantMessage, Content, Message, StopReason, ToolCall, ToolResultMessage, ToolSpec, Usage,
    now_ms,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type Sink<'a> = &'a mut (dyn FnMut(StreamEvent) + Send);

/// Longest gap between stream chunks before the request counts as dropped.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy)]
pub struct ProviderRequest<'a> {
    pub model: &'a ModelInfo,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub thinking: ThinkingLevel,
    pub max_tokens: Option<u32>,
}

/// Streaming updates for the assistant message being generated. `index`
/// is the position in `AssistantMessage::content`.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Start,
    TextStart {
        index: usize,
    },
    TextDelta {
        index: usize,
        delta: String,
    },
    TextEnd {
        index: usize,
        content: String,
    },
    ThinkingStart {
        index: usize,
    },
    ThinkingDelta {
        index: usize,
        delta: String,
    },
    ThinkingEnd {
        index: usize,
        content: String,
    },
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallDelta {
        index: usize,
        delta: String,
    },
    ToolCallEnd {
        index: usize,
        tool_call: ToolCall,
    },
    Usage(Usage),
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, Result<AssistantMessage>>;
}

/// Builds the provider for a model's API style.
pub fn create_provider(
    model: &ModelInfo,
    api_key: Option<String>,
    missing_key_env: Option<String>,
) -> Result<Arc<dyn Provider>> {
    create_provider_with_options(
        model,
        api_key,
        missing_key_env,
        crate::model::AuthHeaderStyle::Default,
        false,
        std::collections::BTreeMap::new(),
    )
}

/// Builds the provider with explicit authentication header style, OAuth flag, and extra headers.
pub fn create_provider_with_options(
    model: &ModelInfo,
    api_key: Option<String>,
    missing_key_env: Option<String>,
    auth_header: crate::model::AuthHeaderStyle,
    is_oauth: bool,
    extra_headers: std::collections::BTreeMap<String, String>,
) -> Result<Arc<dyn Provider>> {
    Ok(match model.api {
        Api::AnthropicMessages => Arc::new(
            anthropic::AnthropicProvider::new(http_client()?, api_key, missing_key_env)
                .with_auth_header(auth_header)
                .with_oauth(is_oauth)
                .with_extra_headers(extra_headers),
        ),
        Api::OpenAiCompletions => Arc::new(
            openai::OpenAiProvider::new(http_client()?, api_key, missing_key_env)
                .with_auth_header(auth_header)
                .with_oauth(is_oauth)
                .with_extra_headers(extra_headers),
        ),
        Api::Scripted => Arc::new(scripted::ScriptedProvider::from_env()?),
    })
}

pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .user_agent(format!("ohmyfave-agent/{}", crate::VERSION))
        .build()
        .map_err(|e| AgentError::Config(format!("http client: {e}")))
}

pub(crate) fn missing_key_error(provider: &str, env: Option<&str>) -> AgentError {
    let hint = match env {
        Some(e) => format!("set {e} or add \"{provider}\" to auth.json"),
        None => format!("add \"{provider}\" to auth.json"),
    };
    AgentError::provider(
        ProviderErrorKind::Auth,
        format!("no API key for {provider}: {hint}"),
    )
}

pub(crate) fn network_error(e: reqwest::Error) -> AgentError {
    let what = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "connection failed"
    } else {
        "request failed"
    };
    AgentError::provider(ProviderErrorKind::Network, format!("{what}: {e}"))
}

const OVERFLOW_PATTERNS: &[&str] = &[
    "prompt is too long",
    "context length",
    "context_length_exceeded",
    "maximum context",
    "too many tokens",
    "exceeds the context window",
    "input is too long",
    "reduce the length",
];

/// Maps an HTTP error status and body to a typed provider error.
pub fn classify_http_error(status: u16, body: &str, retry_after: Option<Duration>) -> AgentError {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| body.chars().take(500).collect());
    let lower = body.to_ascii_lowercase();
    let kind = match status {
        401 | 403 => ProviderErrorKind::Auth,
        429 if lower.contains("insufficient_quota") => ProviderErrorKind::BadRequest,
        429 => ProviderErrorKind::RateLimit,
        413 => ProviderErrorKind::ContextOverflow,
        503 | 529 => ProviderErrorKind::Overloaded,
        400 | 422 if OVERFLOW_PATTERNS.iter().any(|p| lower.contains(p)) => {
            ProviderErrorKind::ContextOverflow
        }
        500..=599 => ProviderErrorKind::Server,
        _ => ProviderErrorKind::BadRequest,
    };
    AgentError::Provider {
        kind,
        message,
        status: Some(status),
        retry_after,
    }
}

/// Maps an error object that arrives inside the event stream.
pub fn classify_stream_error(err_type: &str, message: &str) -> AgentError {
    let t = err_type.to_ascii_lowercase();
    let lower = message.to_ascii_lowercase();
    let kind = if t.contains("overloaded") {
        ProviderErrorKind::Overloaded
    } else if t.contains("rate_limit") {
        ProviderErrorKind::RateLimit
    } else if t.contains("auth") || t.contains("permission") {
        ProviderErrorKind::Auth
    } else if OVERFLOW_PATTERNS.iter().any(|p| lower.contains(p)) {
        ProviderErrorKind::ContextOverflow
    } else if t.contains("invalid_request") {
        ProviderErrorKind::BadRequest
    } else {
        ProviderErrorKind::Server
    };
    AgentError::Provider {
        kind,
        message: message.to_string(),
        status: None,
        retry_after: None,
    }
}

pub(crate) async fn error_from_response(resp: reqwest::Response) -> AgentError {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64);
    let body = resp.text().await.unwrap_or_default();
    classify_http_error(status, &body, retry_after)
}

/// Delay before retry `attempt` (1-based): the server's `retry-after` when
/// given, else exponential backoff. `None` means do not retry.
pub fn retry_delay(
    attempt: u32,
    base_ms: u64,
    max_ms: u64,
    retry_after: Option<Duration>,
) -> Option<Duration> {
    let max = Duration::from_millis(max_ms);
    if let Some(ra) = retry_after {
        return (ra <= max).then_some(ra);
    }
    let exp = base_ms.saturating_mul(1u64 << attempt.saturating_sub(1).min(20));
    Some(Duration::from_millis(exp.min(max_ms)))
}

/// Makes a conversation valid for any provider: drops empty assistant
/// messages, adds a result for every tool call that lacks one (for example
/// after a crash or abort), and drops tool results without a matching call.
pub fn normalize_messages(messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut pending: Vec<(String, String)> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let flush = |out: &mut Vec<Message>, pending: &mut Vec<(String, String)>| {
        for (id, name) in pending.drain(..) {
            out.push(Message::ToolResult(ToolResultMessage {
                tool_call_id: id,
                tool_name: name,
                content: vec![Content::text(
                    "Tool result missing: the call was interrupted before it finished.",
                )],
                is_error: true,
                details: None,
                timestamp: now_ms(),
            }));
        }
    };
    for m in messages {
        match m {
            Message::Assistant(a) => {
                flush(&mut out, &mut pending);
                let has_content = a.content.iter().any(|c| match c {
                    Content::Text { text } => !text.is_empty(),
                    Content::Thinking {
                        thinking, redacted, ..
                    } => !thinking.is_empty() || *redacted,
                    _ => true,
                });
                if !has_content {
                    continue;
                }
                for tc in a.tool_calls() {
                    pending.push((tc.id.clone(), tc.name.clone()));
                    known.insert(tc.id.clone());
                }
                out.push(m.clone());
            }
            Message::ToolResult(t) => {
                if !known.contains(&t.tool_call_id) {
                    continue;
                }
                if let Some(pos) = pending.iter().position(|(id, _)| *id == t.tool_call_id) {
                    pending.remove(pos);
                    out.push(m.clone());
                }
            }
            Message::User(_) => {
                flush(&mut out, &mut pending);
                out.push(m.clone());
            }
        }
    }
    flush(&mut out, &mut pending);
    out
}

pub(crate) fn tool_spec_json(t: &ToolSpec) -> Value {
    json!({"name": t.name, "description": t.description, "parameters": t.parameters})
}

fn parse_tool_args(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
}

/// Builds an [`AssistantMessage`] from streamed blocks and emits events.
/// Blocks are addressed by a provider-specific key (Anthropic's block
/// index, or "text" / "thinking" / "tool:N" for OpenAI).
pub struct Accumulator<'s> {
    msg: AssistantMessage,
    model: ModelInfo,
    sink: Sink<'s>,
    keys: HashMap<String, usize>,
    open: BTreeSet<usize>,
    args: HashMap<usize, String>,
    started: bool,
}

impl<'s> Accumulator<'s> {
    pub fn new(model: &ModelInfo, sink: Sink<'s>) -> Self {
        Self {
            msg: AssistantMessage::empty(model),
            model: model.clone(),
            sink,
            keys: HashMap::new(),
            open: BTreeSet::new(),
            args: HashMap::new(),
            started: false,
        }
    }

    pub fn start(&mut self) {
        if !self.started {
            self.started = true;
            (self.sink)(StreamEvent::Start);
        }
    }

    fn open_index(&self, key: &str) -> Option<usize> {
        self.keys
            .get(key)
            .copied()
            .filter(|i| self.open.contains(i))
    }

    fn new_block(&mut self, key: &str, block: Content) -> usize {
        let i = self.msg.content.len();
        self.msg.content.push(block);
        self.keys.insert(key.to_string(), i);
        self.open.insert(i);
        i
    }

    pub fn text(&mut self, key: &str, delta: &str) {
        self.start();
        let idx = match self.open_index(key) {
            Some(i) => i,
            None => {
                let i = self.new_block(
                    key,
                    Content::Text {
                        text: String::new(),
                    },
                );
                (self.sink)(StreamEvent::TextStart { index: i });
                i
            }
        };
        if delta.is_empty() {
            return;
        }
        if let Content::Text { text } = &mut self.msg.content[idx] {
            text.push_str(delta);
        }
        (self.sink)(StreamEvent::TextDelta {
            index: idx,
            delta: delta.to_string(),
        });
    }

    pub fn thinking(&mut self, key: &str, delta: &str) {
        self.start();
        let idx = match self.open_index(key) {
            Some(i) => i,
            None => {
                let i = self.new_block(
                    key,
                    Content::Thinking {
                        thinking: String::new(),
                        signature: None,
                        redacted: false,
                    },
                );
                (self.sink)(StreamEvent::ThinkingStart { index: i });
                i
            }
        };
        if delta.is_empty() {
            return;
        }
        if let Content::Thinking { thinking, .. } = &mut self.msg.content[idx] {
            thinking.push_str(delta);
        }
        (self.sink)(StreamEvent::ThinkingDelta {
            index: idx,
            delta: delta.to_string(),
        });
    }

    pub fn signature(&mut self, key: &str, sig: &str) {
        if let Some(i) = self.keys.get(key).copied()
            && let Content::Thinking { signature, .. } = &mut self.msg.content[i]
        {
            signature.get_or_insert_with(String::new).push_str(sig);
        }
    }

    /// Anthropic `redacted_thinking`: opaque data that must be sent back unchanged.
    pub fn redacted_thinking(&mut self, data: &str) {
        self.start();
        self.msg.content.push(Content::Thinking {
            thinking: String::new(),
            signature: Some(data.to_string()),
            redacted: true,
        });
    }

    pub fn tool_start(&mut self, key: &str, id: &str, name: &str) {
        self.start();
        let i = self.new_block(
            key,
            Content::ToolCall(ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments: Value::Null,
            }),
        );
        self.args.insert(i, String::new());
        (self.sink)(StreamEvent::ToolCallStart {
            index: i,
            id: id.to_string(),
            name: name.to_string(),
        });
    }

    pub fn tool_id(&self, key: &str) -> Option<&str> {
        let i = self.open_index(key)?;
        match &self.msg.content[i] {
            Content::ToolCall(tc) => Some(tc.id.as_str()),
            _ => None,
        }
    }

    pub fn tool_name_append(&mut self, key: &str, name: &str) {
        if let Some(i) = self.open_index(key)
            && let Content::ToolCall(tc) = &mut self.msg.content[i]
        {
            tc.name.push_str(name);
        }
    }

    pub fn tool_args(&mut self, key: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(i) = self.open_index(key)
            && let Some(buf) = self.args.get_mut(&i)
        {
            buf.push_str(delta);
            (self.sink)(StreamEvent::ToolCallDelta {
                index: i,
                delta: delta.to_string(),
            });
        }
    }

    pub fn close(&mut self, key: &str) {
        if let Some(i) = self.open_index(key) {
            self.close_index(i);
        }
    }

    fn close_index(&mut self, i: usize) {
        if !self.open.remove(&i) {
            return;
        }
        let ev = match &mut self.msg.content[i] {
            Content::Text { text } => StreamEvent::TextEnd {
                index: i,
                content: text.clone(),
            },
            Content::Thinking { thinking, .. } => StreamEvent::ThinkingEnd {
                index: i,
                content: thinking.clone(),
            },
            Content::ToolCall(tc) => {
                tc.arguments = parse_tool_args(&self.args.remove(&i).unwrap_or_default());
                StreamEvent::ToolCallEnd {
                    index: i,
                    tool_call: tc.clone(),
                }
            }
            Content::Image { .. } => return,
        };
        (self.sink)(ev);
    }

    pub fn close_where(&mut self, pred: impl Fn(&Content) -> bool) {
        let idx: Vec<usize> = self
            .open
            .iter()
            .copied()
            .filter(|i| pred(&self.msg.content[*i]))
            .collect();
        for i in idx {
            self.close_index(i);
        }
    }

    pub fn usage_mut(&mut self) -> &mut Usage {
        &mut self.msg.usage
    }

    pub fn has_content(&self) -> bool {
        !self.msg.content.is_empty()
    }

    /// Ends the message after an abort: closes text, drops half-streamed tool calls.
    pub fn finish_aborted(mut self) -> AssistantMessage {
        let unfinished: Vec<usize> = self
            .open
            .iter()
            .copied()
            .filter(|i| matches!(self.msg.content[*i], Content::ToolCall(_)))
            .collect();
        for i in &unfinished {
            self.open.remove(i);
        }
        for i in unfinished.into_iter().rev() {
            self.msg.content.remove(i);
        }
        self.finish(StopReason::Aborted)
    }

    pub fn finish(mut self, stop: StopReason) -> AssistantMessage {
        let open: Vec<usize> = self.open.iter().copied().collect();
        for i in open {
            self.close_index(i);
        }
        self.msg.content.retain(|c| match c {
            Content::Text { text } => !text.is_empty(),
            Content::Thinking {
                thinking, redacted, ..
            } => !thinking.is_empty() || *redacted,
            _ => true,
        });
        let has_tools = self
            .msg
            .content
            .iter()
            .any(|c| matches!(c, Content::ToolCall(_)));
        self.msg.stop_reason = match stop {
            StopReason::Stop if has_tools => StopReason::ToolUse,
            other => other,
        };
        self.msg.usage.finalize(&self.model);
        self.msg.timestamp = now_ms();
        (self.sink)(StreamEvent::Usage(self.msg.usage));
        self.msg
    }
}

pub(crate) fn aborted_message(model: &ModelInfo) -> AssistantMessage {
    let mut m = AssistantMessage::empty(model);
    m.stop_reason = StopReason::Aborted;
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_with_call(id: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall(ToolCall {
                id: id.into(),
                name: "read".into(),
                arguments: json!({"path": "a"}),
            })],
            ..AssistantMessage::empty(
                &crate::ModelRegistry::default()
                    .find("scripted/scripted")
                    .unwrap(),
            )
        })
    }

    #[test]
    fn normalize_fills_missing_results_and_drops_orphans_and_empty_messages() {
        let model = crate::ModelRegistry::default()
            .find("scripted/scripted")
            .unwrap();
        let orphan = Message::ToolResult(ToolResultMessage {
            tool_call_id: "ghost".into(),
            tool_name: "read".into(),
            content: vec![Content::text("x")],
            is_error: false,
            details: None,
            timestamp: 0,
        });
        let msgs = vec![
            Message::user("hi"),
            orphan,
            assistant_with_call("c1"),
            Message::user("steer"),
            Message::Assistant(AssistantMessage::empty(&model)),
            assistant_with_call("c2"),
        ];
        let out = normalize_messages(&msgs);
        let roles: Vec<&str> = out.iter().map(Message::role).collect();
        assert_eq!(
            roles,
            [
                "user",
                "assistant",
                "toolResult",
                "user",
                "assistant",
                "toolResult"
            ]
        );
        match &out[2] {
            Message::ToolResult(t) => {
                assert_eq!(t.tool_call_id, "c1");
                assert!(t.is_error);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn classifies_http_errors_and_computes_backoff() {
        let e = classify_http_error(
            429,
            r#"{"error":{"message":"slow down"}}"#,
            Some(Duration::from_secs(3)),
        );
        assert!(e.is_retryable());
        assert_eq!(e.retry_after(), Some(Duration::from_secs(3)));
        assert!(e.to_string().contains("slow down"));
        assert!(
            classify_http_error(400, "prompt is too long: 300000 tokens", None)
                .is_context_overflow()
        );
        assert!(
            classify_http_error(400, r#"{"error":{"code":"context_length_exceeded"}}"#, None)
                .is_context_overflow()
        );
        assert_eq!(
            classify_http_error(401, "", None).provider_kind(),
            Some(ProviderErrorKind::Auth)
        );
        assert_eq!(
            classify_http_error(529, "", None).provider_kind(),
            Some(ProviderErrorKind::Overloaded)
        );
        assert!(
            !classify_http_error(429, r#"{"error":{"type":"insufficient_quota"}}"#, None)
                .is_retryable()
        );
        assert_eq!(
            retry_delay(1, 2000, 60_000, None),
            Some(Duration::from_millis(2000))
        );
        assert_eq!(
            retry_delay(3, 2000, 60_000, None),
            Some(Duration::from_millis(8000))
        );
        assert_eq!(
            retry_delay(10, 2000, 60_000, None),
            Some(Duration::from_millis(60_000))
        );
        assert_eq!(
            retry_delay(1, 2000, 60_000, Some(Duration::from_secs(90))),
            None
        );
        assert_eq!(
            classify_stream_error("overloaded_error", "busy").provider_kind(),
            Some(ProviderErrorKind::Overloaded)
        );
    }

    #[test]
    fn accumulator_assembles_blocks_and_marks_tool_use() {
        let model = crate::ModelRegistry::default()
            .find("scripted/scripted")
            .unwrap();
        let mut events = Vec::new();
        let mut sink = |e: StreamEvent| events.push(e);
        let mut acc = Accumulator::new(&model, &mut sink);
        acc.thinking("t", "hmm");
        acc.text("x", "Hi ");
        acc.text("x", "there");
        acc.close("x");
        acc.text("x", "again");
        acc.tool_start("tool:0", "c1", "read");
        acc.tool_args("tool:0", "{\"path\":");
        acc.tool_args("tool:0", "\"a.rs\"}");
        acc.tool_start("tool:1", "c2", "ls");
        let msg = acc.finish(StopReason::Stop);
        assert_eq!(msg.stop_reason, StopReason::ToolUse);
        assert_eq!(msg.text(), "Hi thereagain");
        let calls = msg.tool_calls();
        assert_eq!(calls[0].arguments, json!({"path": "a.rs"}));
        assert_eq!(calls[1].arguments, json!({}));
        assert_eq!(events.first(), Some(&StreamEvent::Start));
        assert!(matches!(events.last(), Some(StreamEvent::Usage(_))));
        assert!(events.iter().any(
            |e| matches!(e, StreamEvent::ToolCallEnd { tool_call, .. } if tool_call.id == "c1")
        ));
    }

    #[test]
    fn aborted_accumulator_drops_unfinished_tool_calls() {
        let model = crate::ModelRegistry::default()
            .find("scripted/scripted")
            .unwrap();
        let mut sink = |_e: StreamEvent| {};
        let mut acc = Accumulator::new(&model, &mut sink);
        acc.text("x", "partial");
        acc.tool_start("tool:0", "c1", "bash");
        acc.tool_args("tool:0", "{\"command\": \"rm");
        let msg = acc.finish_aborted();
        assert_eq!(msg.stop_reason, StopReason::Aborted);
        assert_eq!(msg.text(), "partial");
        assert!(msg.tool_calls().is_empty());
    }
}
