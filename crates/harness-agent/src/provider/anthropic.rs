//! Anthropic Messages API (`POST /v1/messages`, `stream: true`), with
//! extended thinking and prompt caching on the system prompt, tools and
//! the last user turn.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::sse::SseParser;
use super::{
    Accumulator, BoxFuture, Provider, ProviderRequest, STREAM_IDLE_TIMEOUT, Sink, aborted_message,
    classify_stream_error, error_from_response, missing_key_error, network_error,
    normalize_messages,
};
use crate::abort::AbortSignal;
use crate::auth::apply_auth_headers;
use crate::error::{AgentError, ProviderErrorKind, Result};
use crate::model::{Api, AuthHeaderStyle};
use crate::types::{AssistantMessage, Content, Message, StopReason};

pub struct AnthropicProvider {
    client: reqwest::Client,
    api_key: Option<String>,
    key_env: Option<String>,
    auth_header: AuthHeaderStyle,
    is_oauth: bool,
    extra_headers: BTreeMap<String, String>,
}

impl AnthropicProvider {
    pub fn new(client: reqwest::Client, api_key: Option<String>, key_env: Option<String>) -> Self {
        Self {
            client,
            api_key,
            key_env,
            auth_header: AuthHeaderStyle::Default,
            is_oauth: false,
            extra_headers: BTreeMap::new(),
        }
    }

    pub fn with_auth_header(mut self, style: AuthHeaderStyle) -> Self {
        self.auth_header = style;
        self
    }

    pub fn with_oauth(mut self, is_oauth: bool) -> Self {
        self.is_oauth = is_oauth;
        self
    }

    pub fn with_extra_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        self.extra_headers = headers;
        self
    }
}

fn block(c: &Content) -> Option<Value> {
    Some(match c {
        Content::Text { text } if text.is_empty() => return None,
        Content::Text { text } => json!({"type": "text", "text": text}),
        Content::Image { data, mime_type } => {
            json!({"type": "image", "source": {"type": "base64", "media_type": mime_type, "data": data}})
        }
        Content::Thinking {
            redacted: true,
            signature,
            ..
        } => json!({"type": "redacted_thinking", "data": signature.clone().unwrap_or_default()}),
        // Thinking without a signature cannot be replayed (for example it came from another provider); send it as text.
        Content::Thinking {
            thinking,
            signature: None,
            ..
        } => json!({"type": "text", "text": format!("<thinking>\n{thinking}\n</thinking>")}),
        Content::Thinking {
            thinking,
            signature: Some(sig),
            ..
        } => json!({"type": "thinking", "thinking": thinking, "signature": sig}),
        Content::ToolCall(tc) => {
            let input = if tc.arguments.is_object() {
                tc.arguments.clone()
            } else {
                json!({})
            };
            json!({"type": "tool_use", "id": tc.id, "name": tc.name, "input": input})
        }
    })
}

/// Converts the conversation to Anthropic messages, merging consecutive
/// tool results into one user turn as the API requires.
pub fn build_messages(messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in normalize_messages(messages) {
        let (role, blocks): (&str, Vec<Value>) = match &m {
            Message::User(u) => ("user", u.content.iter().filter_map(block).collect()),
            Message::Assistant(a) => ("assistant", a.content.iter().filter_map(block).collect()),
            Message::ToolResult(t) => {
                let mut content: Vec<Value> = t.content.iter().filter_map(block).collect();
                if content.is_empty() {
                    content.push(json!({"type": "text", "text": "(no output)"}));
                }
                (
                    "user",
                    vec![
                        json!({"type": "tool_result", "tool_use_id": t.tool_call_id, "content": content, "is_error": t.is_error}),
                    ],
                )
            }
        };
        if blocks.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last["role"] == role
            && let Some(arr) = last["content"].as_array_mut()
        {
            arr.extend(blocks);
            continue;
        }
        out.push(json!({"role": role, "content": blocks}));
    }
    // Cache the conversation prefix up to the latest user turn.
    if let Some(last_user) = out.iter_mut().rev().find(|m| m["role"] == "user")
        && let Some(last_block) = last_user["content"]
            .as_array_mut()
            .and_then(|a| a.last_mut())
    {
        last_block["cache_control"] = json!({"type": "ephemeral"});
    }
    out
}

pub fn build_body(req: &ProviderRequest<'_>) -> Value {
    let mut max_tokens = req.max_tokens.unwrap_or(req.model.max_tokens).max(1024);
    let mut body = json!({
        "model": req.model.id,
        "stream": true,
        "messages": build_messages(req.messages),
    });
    if !req.system.is_empty() {
        body["system"] =
            json!([{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}]);
    }
    if !req.tools.is_empty() {
        let mut tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters}))
            .collect();
        if let Some(last) = tools.last_mut() {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
        body["tools"] = Value::Array(tools);
    }
    if req.model.reasoning
        && let Some(budget) = req.thinking.anthropic_budget()
    {
        max_tokens = max_tokens.max(budget + 4096);
        body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
    }
    body["max_tokens"] = json!(max_tokens);
    body
}

fn stop_reason(s: &str) -> StopReason {
    match s {
        "max_tokens" | "model_context_window_exceeded" => StopReason::Length,
        "tool_use" => StopReason::ToolUse,
        "refusal" => StopReason::Error,
        _ => StopReason::Stop,
    }
}

/// Applies one Anthropic stream event. Returns an error for `error` events.
pub fn apply_event(acc: &mut Accumulator<'_>, ev: &Value, stop: &mut StopReason) -> Result<()> {
    let key = |ev: &Value| {
        ev.get("index")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .to_string()
    };
    match ev.get("type").and_then(Value::as_str).unwrap_or("") {
        "message_start" => {
            acc.start();
            if let Some(u) = ev.pointer("/message/usage") {
                let usage = acc.usage_mut();
                usage.input = u["input_tokens"].as_u64().unwrap_or(0);
                usage.cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                usage.cache_write = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                usage.output = u["output_tokens"].as_u64().unwrap_or(0);
            }
        }
        "content_block_start" => {
            let k = key(ev);
            let cb = &ev["content_block"];
            match cb["type"].as_str().unwrap_or("") {
                "text" => acc.text(&k, cb["text"].as_str().unwrap_or("")),
                "thinking" => acc.thinking(&k, cb["thinking"].as_str().unwrap_or("")),
                "redacted_thinking" => acc.redacted_thinking(cb["data"].as_str().unwrap_or("")),
                "tool_use" => acc.tool_start(
                    &k,
                    cb["id"].as_str().unwrap_or(""),
                    cb["name"].as_str().unwrap_or(""),
                ),
                _ => {}
            }
        }
        "content_block_delta" => {
            let k = key(ev);
            let d = &ev["delta"];
            match d["type"].as_str().unwrap_or("") {
                "text_delta" => acc.text(&k, d["text"].as_str().unwrap_or("")),
                "thinking_delta" => acc.thinking(&k, d["thinking"].as_str().unwrap_or("")),
                "signature_delta" => acc.signature(&k, d["signature"].as_str().unwrap_or("")),
                "input_json_delta" => acc.tool_args(&k, d["partial_json"].as_str().unwrap_or("")),
                _ => {}
            }
        }
        "content_block_stop" => acc.close(&key(ev)),
        "message_delta" => {
            if let Some(r) = ev.pointer("/delta/stop_reason").and_then(Value::as_str) {
                *stop = stop_reason(r);
            }
            if let Some(u) = ev.get("usage") {
                let usage = acc.usage_mut();
                if let Some(o) = u["output_tokens"].as_u64() {
                    usage.output = o;
                }
                if let Some(i) = u["input_tokens"].as_u64() {
                    usage.input = i;
                }
            }
        }
        "error" => {
            let t = ev
                .pointer("/error/type")
                .and_then(Value::as_str)
                .unwrap_or("error");
            let m = ev
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("stream error");
            return Err(classify_stream_error(t, m));
        }
        _ => {}
    }
    Ok(())
}

impl Provider for AnthropicProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, Result<AssistantMessage>> {
        Box::pin(async move {
            let key = self
                .api_key
                .clone()
                .ok_or_else(|| missing_key_error(&req.model.provider, self.key_env.as_deref()))?;
            let url = format!("{}/v1/messages", req.model.base_url.trim_end_matches('/'));
            let mut builder = self
                .client
                .post(url)
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .json(&build_body(&req));
            builder = apply_auth_headers(
                builder,
                Api::AnthropicMessages,
                self.auth_header,
                self.is_oauth,
                &key,
            );
            for (k, v) in &self.extra_headers {
                builder = builder.header(k.as_str(), v.as_str());
            }
            let send = builder.send();
            let resp = tokio::select! {
                r = send => r.map_err(network_error)?,
                () = abort.cancelled() => return Ok(aborted_message(req.model)),
            };
            if !resp.status().is_success() {
                return Err(error_from_response(resp).await);
            }
            let mut resp = resp;
            let mut parser = SseParser::default();
            let mut acc = Accumulator::new(req.model, sink);
            let mut stop = StopReason::Stop;
            let mut done = false;
            while !done {
                let chunk = tokio::select! {
                    c = tokio::time::timeout(STREAM_IDLE_TIMEOUT, resp.chunk()) => match c {
                        Err(_) => return Err(AgentError::provider(ProviderErrorKind::Network, "stream stalled: no data for 180 s")),
                        Ok(r) => r.map_err(network_error)?,
                    },
                    () = abort.cancelled() => return Ok(acc.finish_aborted()),
                };
                let events = match chunk {
                    Some(bytes) => parser.feed(&bytes),
                    None => {
                        done = true;
                        parser.finish()
                    }
                };
                for e in events {
                    let Ok(v) = serde_json::from_str::<Value>(&e.data) else {
                        continue;
                    };
                    if v["type"] == "message_stop" {
                        done = true;
                        break;
                    }
                    apply_event(&mut acc, &v, &mut stop)?;
                }
            }
            if !acc.has_content() && stop == StopReason::Stop {
                return Err(AgentError::provider(
                    ProviderErrorKind::Protocol,
                    "stream ended without any content",
                ));
            }
            Ok(acc.finish(stop))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThinkingLevel;
    use crate::provider::StreamEvent;
    use crate::types::{ToolCall, ToolResultMessage, ToolSpec};

    fn model() -> crate::ModelInfo {
        crate::ModelRegistry::default()
            .find("anthropic/claude-sonnet-4-5")
            .unwrap()
    }

    #[test]
    fn body_has_cached_system_tools_thinking_and_merged_tool_results() {
        let m = model();
        let assistant = AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "plan".into(),
                    signature: Some("sig".into()),
                    redacted: false,
                },
                Content::ToolCall(ToolCall {
                    id: "a".into(),
                    name: "read".into(),
                    arguments: json!({"path": "x"}),
                }),
                Content::ToolCall(ToolCall {
                    id: "b".into(),
                    name: "ls".into(),
                    arguments: json!({}),
                }),
            ],
            ..AssistantMessage::empty(&m)
        };
        let tr = |id: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "read".into(),
                content: vec![Content::text("ok")],
                is_error: false,
                details: None,
                timestamp: 0,
            })
        };
        let msgs = vec![
            Message::user("hi"),
            Message::Assistant(assistant),
            tr("a"),
            tr("b"),
        ];
        let tools = vec![ToolSpec {
            name: "read".into(),
            description: "Read".into(),
            parameters: json!({"type": "object"}),
        }];
        let req = ProviderRequest {
            model: &m,
            system: "sys",
            messages: &msgs,
            tools: &tools,
            thinking: ThinkingLevel::Medium,
            max_tokens: None,
        };
        let body = build_body(&req);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(body["thinking"]["budget_tokens"], 10_240);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(
            messages.len(),
            3,
            "two tool results merge into one user turn"
        );
        assert_eq!(messages[1]["content"][0]["type"], "thinking");
        assert_eq!(messages[1]["content"][0]["signature"], "sig");
        assert_eq!(messages[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(messages[2]["content"][1]["tool_use_id"], "b");
        assert_eq!(
            messages[2]["content"][1]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn applies_stream_events_into_a_message() {
        let m = model();
        let mut events = Vec::new();
        let mut sink = |e: StreamEvent| events.push(e);
        let mut acc = Accumulator::new(&m, &mut sink);
        let mut stop = StopReason::Stop;
        let stream = [
            json!({"type":"message_start","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":50,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me look"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"SIG"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Reading."}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{}}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"src/"}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"main.rs\"}"}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}),
        ];
        for e in &stream {
            apply_event(&mut acc, e, &mut stop).unwrap();
        }
        let msg = acc.finish(stop);
        assert_eq!(msg.stop_reason, StopReason::ToolUse);
        assert_eq!(msg.usage.input, 100);
        assert_eq!(msg.usage.cache_read, 50);
        assert_eq!(msg.usage.output, 42);
        assert!(msg.usage.cost.total > 0.0);
        assert_eq!(
            msg.tool_calls()[0].arguments,
            json!({"path": "src/main.rs"})
        );
        match &msg.content[0] {
            Content::Thinking {
                thinking,
                signature,
                ..
            } => {
                assert_eq!(thinking, "Let me look");
                assert_eq!(signature.as_deref(), Some("SIG"));
            }
            other => panic!("{other:?}"),
        }
        assert!(events.contains(&StreamEvent::TextDelta {
            index: 1,
            delta: "Reading.".into()
        }));
    }

    #[test]
    fn stream_error_events_are_classified() {
        let m = model();
        let mut sink = |_e: StreamEvent| {};
        let mut acc = Accumulator::new(&m, &mut sink);
        let mut stop = StopReason::Stop;
        let err = apply_event(
            &mut acc,
            &json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
            &mut stop,
        )
        .unwrap_err();
        assert!(err.is_retryable());
    }
}
