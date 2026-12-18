//! Offline provider driven by a script, for tests, demos and CI. It needs
//! no network or credentials.
//!
//! A script is a JSON array of turns. Each turn is either:
//! - a string: the assistant replies with that text;
//! - an object: `{"thinking"?, "text"?, "toolCalls"?: [{"name", "arguments", "id"?}],
//!   "stop"?: "stop"|"length", "error"?: {"kind", "message"}, "delayMs"?}`.
//!
//! When the script runs out, the provider falls back to a short echo of
//! the last user message so interactive sessions keep working.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::{Accumulator, BoxFuture, Provider, ProviderRequest, Sink};
use crate::abort::AbortSignal;
use crate::error::{AgentError, ProviderErrorKind, Result};
use crate::types::{AssistantMessage, Message, StopReason};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptedCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptedError {
    pub kind: ProviderErrorKind,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScriptedTurn {
    pub thinking: Option<String>,
    pub text: Option<String>,
    pub tool_calls: Vec<ScriptedCall>,
    pub stop: Option<String>,
    pub error: Option<ScriptedError>,
    pub delay_ms: Option<u64>,
}

fn parse_turn(v: Value) -> Result<ScriptedTurn> {
    match v {
        Value::String(s) => Ok(ScriptedTurn {
            text: Some(s),
            ..Default::default()
        }),
        other => serde_json::from_value(other)
            .map_err(|e| AgentError::Config(format!("scripted turn: {e}"))),
    }
}

pub struct ScriptedProvider {
    turns: Mutex<VecDeque<ScriptedTurn>>,
    requests: Mutex<Vec<Vec<Message>>>,
    counter: Mutex<u64>,
}

impl ScriptedProvider {
    pub fn new(turns: Vec<ScriptedTurn>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
        }
    }

    pub fn from_json(script: &str) -> Result<Self> {
        let v: Value = serde_json::from_str(script)?;
        let arr = match v {
            Value::Array(a) => a,
            other => vec![other],
        };
        Ok(Self::new(
            arr.into_iter().map(parse_turn).collect::<Result<_>>()?,
        ))
    }

    /// Reads `OHMYFAVE_SCRIPT` (inline JSON) or `OHMYFAVE_SCRIPT_FILE`.
    pub fn from_env() -> Result<Self> {
        if let Ok(inline) = std::env::var("OHMYFAVE_SCRIPT") {
            return Self::from_json(&inline);
        }
        if let Ok(path) = std::env::var("OHMYFAVE_SCRIPT_FILE") {
            return Self::from_json(&std::fs::read_to_string(&path)?);
        }
        Ok(Self::new(Vec::new()))
    }

    /// Message lists from every request, for test assertions.
    pub fn requests(&self) -> Vec<Vec<Message>> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }

    pub fn remaining(&self) -> usize {
        self.turns.lock().map(|t| t.len()).unwrap_or(0)
    }

    fn next_id(&self) -> String {
        let mut c = self.counter.lock().unwrap_or_else(|e| e.into_inner());
        *c += 1;
        format!("call_scripted_{c}")
    }
}

fn fallback_turn(messages: &[Message]) -> ScriptedTurn {
    let last = messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::User(_) => Some(m.plain_text()),
            _ => None,
        })
        .unwrap_or_default();
    let preview: String = last.chars().take(200).collect();
    ScriptedTurn {
        text: Some(format!(
            "[offline scripted model] I received: \"{preview}\". Configure a real model with --model provider/id and an API key to get real answers."
        )),
        ..Default::default()
    }
}

/// Splits text into word-ish chunks so streaming looks realistic in the UI.
fn chunks(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        cur.push(ch);
        if ch.is_whitespace() && cur.len() > 6 {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

impl Provider for ScriptedProvider {
    fn name(&self) -> &str {
        "scripted"
    }

    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, Result<AssistantMessage>> {
        Box::pin(async move {
            if let Ok(mut r) = self.requests.lock() {
                r.push(req.messages.to_vec());
            }
            let turn = self
                .turns
                .lock()
                .ok()
                .and_then(|mut t| t.pop_front())
                .unwrap_or_else(|| fallback_turn(req.messages));
            if let Some(ms) = turn.delay_ms {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    () = abort.cancelled() => return Ok(super::aborted_message(req.model)),
                }
            }
            if let Some(err) = turn.error {
                return Err(AgentError::provider(
                    err.kind,
                    if err.message.is_empty() {
                        "scripted error".into()
                    } else {
                        err.message
                    },
                ));
            }
            let mut acc = Accumulator::new(req.model, sink);
            acc.start();
            acc.usage_mut().input =
                crate::types::estimate_tokens(req.messages) + (req.system.len() as u64).div_ceil(4);
            if let Some(t) = &turn.thinking {
                for c in chunks(t) {
                    acc.thinking("thinking", &c);
                }
                acc.close("thinking");
            }
            if let Some(t) = &turn.text {
                for c in chunks(t) {
                    if abort.is_aborted() {
                        return Ok(acc.finish_aborted());
                    }
                    acc.text("text", &c);
                    tokio::task::yield_now().await;
                }
                acc.close("text");
            }
            for (i, call) in turn.tool_calls.iter().enumerate() {
                let key = format!("tool:{i}");
                let id = call.id.clone().unwrap_or_else(|| self.next_id());
                acc.tool_start(&key, &id, &call.name);
                let args = if call.arguments.is_null() {
                    "{}".to_string()
                } else {
                    call.arguments.to_string()
                };
                acc.tool_args(&key, &args);
                acc.close(&key);
            }
            let out_chars = turn.text.as_deref().map_or(0, str::len)
                + turn.thinking.as_deref().map_or(0, str::len);
            acc.usage_mut().output =
                (out_chars as u64).div_ceil(4) + 20 * turn.tool_calls.len() as u64;
            let stop = match turn.stop.as_deref() {
                Some("length") => StopReason::Length,
                _ => StopReason::Stop,
            };
            Ok(acc.finish(stop))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThinkingLevel;
    use crate::provider::StreamEvent;
    use serde_json::json;

    #[tokio::test]
    async fn plays_turns_in_order_then_falls_back() {
        let p = ScriptedProvider::from_json(
            r#"["hello there friend", {"text":"reading","toolCalls":[{"name":"read","arguments":{"path":"a"}}]}, {"error":{"kind":"rate_limit","message":"429"}}]"#,
        )
        .unwrap();
        let model = crate::ModelRegistry::default()
            .find("scripted/scripted")
            .unwrap();
        let msgs = vec![Message::user("hi")];
        let req = ProviderRequest {
            model: &model,
            system: "",
            messages: &msgs,
            tools: &[],
            thinking: ThinkingLevel::Off,
            max_tokens: None,
        };
        let abort = AbortSignal::new();
        let mut deltas = String::new();
        let mut sink = |e: StreamEvent| {
            if let StreamEvent::TextDelta { delta, .. } = e {
                deltas.push_str(&delta);
            }
        };
        let first = p.stream(req, &mut sink, &abort).await.unwrap();
        assert_eq!(first.text(), "hello there friend");
        assert_eq!(deltas, "hello there friend");
        let second = p.stream(req, &mut |_e| {}, &abort).await.unwrap();
        assert_eq!(second.stop_reason, StopReason::ToolUse);
        assert_eq!(second.tool_calls()[0].arguments, json!({"path": "a"}));
        assert!(second.tool_calls()[0].id.starts_with("call_scripted_"));
        let third = p.stream(req, &mut |_e| {}, &abort).await.unwrap_err();
        assert!(third.is_retryable());
        let fourth = p.stream(req, &mut |_e| {}, &abort).await.unwrap();
        assert!(fourth.text().contains("offline scripted model"));
        assert_eq!(p.requests().len(), 4);
    }
}
