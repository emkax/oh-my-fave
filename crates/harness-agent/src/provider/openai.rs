//! OpenAI-compatible Chat Completions (`POST /chat/completions`,
//! `stream: true`). Works with OpenAI, OpenRouter, Groq, xAI, DeepSeek,
//! Mistral, Gemini's OpenAI endpoint, Ollama, LM Studio and vLLM.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::sse::SseParser;
use super::{
    Accumulator, BoxFuture, Provider, ProviderRequest, STREAM_IDLE_TIMEOUT, Sink, aborted_message,
    classify_stream_error, error_from_response, missing_key_error, network_error,
    normalize_messages, tool_spec_json,
};
use crate::abort::AbortSignal;
use crate::auth::apply_auth_headers;
use crate::error::{AgentError, ProviderErrorKind, Result};
use crate::model::{Api, AuthHeaderStyle, is_local_url};
use crate::types::{AssistantMessage, Content, Message, StopReason};

pub struct OpenAiProvider {
    client: reqwest::Client,
    api_key: Option<String>,
    key_env: Option<String>,
    auth_header: AuthHeaderStyle,
    is_oauth: bool,
    extra_headers: BTreeMap<String, String>,
}

impl OpenAiProvider {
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

fn is_local(base_url: &str) -> bool {
    is_local_url(base_url)
}

fn user_content(content: &[Content]) -> Value {
    let has_image = content.iter().any(|c| matches!(c, Content::Image { .. }));
    if !has_image {
        let text: Vec<&str> = content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        return Value::String(text.join("\n"));
    }
    Value::Array(
        content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text } => Some(json!({"type": "text", "text": text})),
                Content::Image { data, mime_type } => {
                    Some(json!({"type": "image_url", "image_url": {"url": format!("data:{mime_type};base64,{data}")}}))
                }
                _ => None,
            })
            .collect(),
    )
}

pub fn build_messages(system: &str, messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::new();
    if !system.is_empty() {
        out.push(json!({"role": "system", "content": system}));
    }
    for m in normalize_messages(messages) {
        match &m {
            Message::User(u) => {
                out.push(json!({"role": "user", "content": user_content(&u.content)}))
            }
            Message::Assistant(a) => {
                let text = a.text();
                let calls: Vec<Value> = a
                    .tool_calls()
                    .iter()
                    .map(|tc| {
                        let args = if tc.arguments.is_null() { "{}".to_string() } else { tc.arguments.to_string() };
                        json!({"id": tc.id, "type": "function", "function": {"name": tc.name, "arguments": args}})
                    })
                    .collect();
                let mut msg = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { Value::String(text) }});
                if !calls.is_empty() {
                    msg["tool_calls"] = Value::Array(calls);
                }
                out.push(msg);
            }
            Message::ToolResult(t) => {
                let text = t.text();
                out.push(json!({"role": "tool", "tool_call_id": t.tool_call_id, "content": if text.is_empty() { "(no output)".to_string() } else { text }}));
                // Most OpenAI-compatible APIs reject images in tool messages; send them as a user turn.
                let images: Vec<&Content> = t
                    .content
                    .iter()
                    .filter(|c| matches!(c, Content::Image { .. }))
                    .collect();
                if !images.is_empty() {
                    let mut blocks =
                        vec![Content::text(format!("Image output of {}:", t.tool_name))];
                    blocks.extend(images.into_iter().cloned());
                    out.push(json!({"role": "user", "content": user_content(&blocks)}));
                }
            }
        }
    }
    out
}

pub fn build_body(req: &ProviderRequest<'_>) -> Value {
    let mut body = json!({
        "model": req.model.id,
        "stream": true,
        "stream_options": {"include_usage": true},
        "messages": build_messages(req.system, req.messages),
    });
    if let Some(mt) = req.max_tokens.or(Some(req.model.max_tokens)) {
        body["max_completion_tokens"] = json!(mt);
    }
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| json!({"type": "function", "function": tool_spec_json(t)}))
                .collect(),
        );
    }
    if req.model.reasoning
        && let Some(effort) = req.thinking.openai_effort()
    {
        body["reasoning_effort"] = json!(effort);
    }
    body
}

fn stop_reason(s: &str) -> StopReason {
    match s {
        "length" => StopReason::Length,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::Error,
        _ => StopReason::Stop,
    }
}

/// Applies one parsed chunk. Tool calls are keyed by their `index`; some
/// servers resend the id on every delta or reuse index 0 for a new call,
/// so a changed id starts a new block.
pub fn apply_chunk(acc: &mut Accumulator<'_>, chunk: &Value, stop: &mut StopReason) -> Result<()> {
    if let Some(err) = chunk.get("error") {
        let t = err["type"]
            .as_str()
            .or(err["code"].as_str())
            .unwrap_or("error");
        let m = err["message"].as_str().unwrap_or("stream error");
        return Err(classify_stream_error(t, m));
    }
    acc.start();
    if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
        let cached = u
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
        let usage = acc.usage_mut();
        usage.input = prompt.saturating_sub(cached);
        usage.cache_read = cached;
        usage.output = u["completion_tokens"].as_u64().unwrap_or(0);
    }
    let Some(choice) = chunk.pointer("/choices/0") else {
        return Ok(());
    };
    let delta = &choice["delta"];
    for field in ["reasoning_content", "reasoning"] {
        if let Some(r) = delta[field].as_str()
            && !r.is_empty()
        {
            acc.thinking("thinking", r);
        }
    }
    if let Some(t) = delta["content"].as_str()
        && !t.is_empty()
    {
        acc.close("thinking");
        acc.text("text", t);
    }
    if let Some(calls) = delta["tool_calls"].as_array() {
        acc.close("thinking");
        acc.close("text");
        for (n, call) in calls.iter().enumerate() {
            let idx = call["index"].as_u64().unwrap_or(n as u64);
            let key = format!("tool:{idx}");
            let id = call["id"].as_str().filter(|s| !s.is_empty());
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let current = acc.tool_id(&key).map(String::from);
            match (current, id) {
                (None, _) => {
                    let id = id
                        .map(String::from)
                        .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4().simple()));
                    acc.tool_start(&key, &id, name);
                }
                (Some(cur), Some(new)) if cur != new => {
                    acc.close(&key);
                    acc.tool_start(&key, new, name);
                }
                _ => {
                    if !name.is_empty() {
                        acc.tool_name_append(&key, name);
                    }
                }
            }
            if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                acc.tool_args(&key, args);
            }
        }
    }
    if let Some(reason) = choice["finish_reason"].as_str() {
        *stop = stop_reason(reason);
        acc.close_where(|_| true);
    }
    Ok(())
}

impl Provider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai"
    }

    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, Result<AssistantMessage>> {
        Box::pin(async move {
            let key = match &self.api_key {
                Some(k) => Some(k.clone()),
                None if is_local(&req.model.base_url) => None,
                None => {
                    return Err(missing_key_error(
                        &req.model.provider,
                        self.key_env.as_deref(),
                    ));
                }
            };
            let url = format!(
                "{}/chat/completions",
                req.model.base_url.trim_end_matches('/')
            );
            let mut builder = self.client.post(url).json(&build_body(&req));
            if let Some(k) = key {
                builder = apply_auth_headers(
                    builder,
                    Api::OpenAiCompletions,
                    self.auth_header,
                    self.is_oauth,
                    &k,
                );
            }
            if req.model.provider == "openrouter" && !self.extra_headers.contains_key("X-Title") {
                builder = builder
                    .header("X-Title", "OhMyFAVE")
                    .header("HTTP-Referer", "https://github.com/emkax/oh-my-fave");
            }
            for (k, v) in &self.extra_headers {
                builder = builder.header(k.as_str(), v.as_str());
            }
            let resp = tokio::select! {
                r = builder.send() => r.map_err(network_error)?,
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
                    if e.data.trim() == "[DONE]" {
                        done = true;
                        break;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(&e.data) else {
                        continue;
                    };
                    apply_chunk(&mut acc, &v, &mut stop)?;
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
            .find("openai/gpt-5-mini")
            .unwrap()
    }

    #[test]
    fn body_maps_tools_reasoning_and_tool_messages() {
        let m = model();
        let a = AssistantMessage {
            content: vec![Content::ToolCall(ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: json!({"command": "ls"}),
            })],
            ..AssistantMessage::empty(&m)
        };
        let msgs = vec![
            Message::user("list"),
            Message::Assistant(a),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "c1".into(),
                tool_name: "bash".into(),
                content: vec![
                    Content::text("a\nb"),
                    Content::Image {
                        data: "AAA".into(),
                        mime_type: "image/png".into(),
                    },
                ],
                is_error: false,
                details: None,
                timestamp: 0,
            }),
        ];
        let tools = vec![ToolSpec {
            name: "bash".into(),
            description: "d".into(),
            parameters: json!({"type": "object"}),
        }];
        let req = ProviderRequest {
            model: &m,
            system: "sys",
            messages: &msgs,
            tools: &tools,
            thinking: ThinkingLevel::High,
            max_tokens: Some(1000),
        };
        let body = build_body(&req);
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["max_completion_tokens"], 1000);
        assert_eq!(body["tools"][0]["function"]["name"], "bash");
        let ms = body["messages"].as_array().unwrap();
        assert_eq!(ms[0]["role"], "system");
        assert_eq!(
            ms[2]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );
        assert!(ms[2]["content"].is_null());
        assert_eq!(ms[3]["role"], "tool");
        assert_eq!(ms[3]["content"], "a\nb");
        assert_eq!(ms[4]["role"], "user", "images from tools go in a user turn");
        assert!(
            ms[4]["content"][1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }

    #[test]
    fn applies_chunks_with_reasoning_parallel_tools_and_usage() {
        let m = model();
        let mut events = Vec::new();
        let mut sink = |e: StreamEvent| events.push(e);
        let mut acc = Accumulator::new(&m, &mut sink);
        let mut stop = StopReason::Stop;
        let chunks = [
            json!({"choices":[{"delta":{"role":"assistant","reasoning_content":"think "}}]}),
            json!({"choices":[{"delta":{"content":"Doing it."}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"read","arguments":"{\"pa"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}},{"index":1,"id":"call_b","function":{"name":"ls","arguments":"{}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":30,"prompt_tokens_details":{"cached_tokens":100}}}),
        ];
        for c in &chunks {
            apply_chunk(&mut acc, c, &mut stop).unwrap();
        }
        let msg = acc.finish(stop);
        assert_eq!(msg.stop_reason, StopReason::ToolUse);
        assert!(
            matches!(&msg.content[0], Content::Thinking { thinking, .. } if thinking == "think ")
        );
        assert_eq!(msg.text(), "Doing it.");
        let calls = msg.tool_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].arguments, json!({"path": "x"}));
        assert_eq!(calls[1].id, "call_b");
        assert_eq!(msg.usage.input, 20);
        assert_eq!(msg.usage.cache_read, 100);
        assert_eq!(msg.usage.output, 30);
    }

    #[test]
    fn new_id_on_reused_index_starts_a_new_call() {
        let m = model();
        let mut sink = |_e: StreamEvent| {};
        let mut acc = Accumulator::new(&m, &mut sink);
        let mut stop = StopReason::Stop;
        for c in [
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"x1","function":{"name":"ls","arguments":"{}"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"x2","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ] {
            apply_chunk(&mut acc, &c, &mut stop).unwrap();
        }
        let msg = acc.finish(stop);
        let ids: Vec<_> = msg.tool_calls().iter().map(|c| c.id.clone()).collect();
        assert_eq!(ids, ["x1", "x2"]);
        let err = apply_chunk(
            &mut Accumulator::new(&m, &mut |_e| {}),
            &json!({"error":{"message":"maximum context length is 8192 tokens","type":"invalid_request_error"}}),
            &mut stop,
        )
        .unwrap_err();
        assert!(err.is_context_overflow());
    }
}
