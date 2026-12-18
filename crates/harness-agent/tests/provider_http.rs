//! Drives the real Anthropic and OpenAI-compatible providers against a
//! loopback HTTP server that replays recorded-shape SSE streams.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_agent::provider::{
    Provider, ProviderRequest, StreamEvent, anthropic::AnthropicProvider, http_client,
    openai::OpenAiProvider,
};
use harness_agent::{
    AbortSignal, Message, ModelInfo, ModelRegistry, ProviderErrorKind, StopReason, ThinkingLevel,
    ToolSpec,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    /// Body chunks, written with a short pause between them.
    chunks: Vec<String>,
    /// Keep the connection open after the chunks (for abort tests).
    hang: bool,
}

fn sse(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            format!(
                "event: {}\ndata: {}\n\n",
                e["type"].as_str().unwrap_or("message"),
                e
            )
        })
        .collect()
}

/// Serves one reply per accepted connection; records request bodies and headers.
async fn server(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        for reply in replies {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let (head, body) = loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break (String::new(), Value::Null);
                }
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let head = text[..i].to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    while buf.len() < i + 4 + len {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = serde_json::from_slice(&buf[i + 4..]).unwrap_or(Value::Null);
                    break (head, body);
                }
            };
            seen2.lock().unwrap().push((head, body));
            let reason = if reply.status == 200 { "OK" } else { "ERR" };
            let mut out = format!(
                "HTTP/1.1 {} {reason}\r\nconnection: close\r\n",
                reply.status
            );
            let is_sse = reply.status == 200;
            out.push_str(if is_sse {
                "content-type: text/event-stream\r\n"
            } else {
                "content-type: application/json\r\n"
            });
            for (k, v) in &reply.headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            if !is_sse {
                let body = reply.chunks.concat();
                out.push_str(&format!("content-length: {}\r\n\r\n{body}", body.len()));
                let _ = sock.write_all(out.as_bytes()).await;
                continue;
            }
            out.push_str("\r\n");
            let _ = sock.write_all(out.as_bytes()).await;
            for c in &reply.chunks {
                // Split each event in two to exercise partial-frame parsing.
                let (a, b) = c.split_at(c.len() / 2);
                let _ = sock.write_all(a.as_bytes()).await;
                tokio::time::sleep(Duration::from_millis(2)).await;
                let _ = sock.write_all(b.as_bytes()).await;
            }
            if reply.hang {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            let _ = sock.shutdown().await;
        }
    });
    (format!("http://{addr}"), seen)
}

fn model(spec: &str, base: &str) -> ModelInfo {
    let mut m = ModelRegistry::default().find(spec).unwrap();
    m.base_url = base.to_string();
    m
}

fn tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
    }]
}

#[tokio::test]
async fn anthropic_streams_text_and_tool_calls_over_http() {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Héllo, "}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"world"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"Cargo.toml\"}"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}),
        json!({"type":"message_stop"}),
    ];
    let (base, seen) = server(vec![Reply {
        status: 200,
        headers: vec![],
        chunks: sse(&events),
        hang: false,
    }])
    .await;
    let m = model("anthropic/claude-sonnet-4-5", &base);
    let p = AnthropicProvider::new(http_client().unwrap(), Some("test-key-123".into()), None);
    let msgs = vec![Message::user("read the manifest")];
    let tools = tools();
    let req = ProviderRequest {
        model: &m,
        system: "You are helpful",
        messages: &msgs,
        tools: &tools,
        thinking: ThinkingLevel::Off,
        max_tokens: None,
    };
    let mut deltas = String::new();
    let mut sink = |e: StreamEvent| {
        if let StreamEvent::TextDelta { delta, .. } = e {
            deltas.push_str(&delta);
        }
    };
    let msg = p.stream(req, &mut sink, &AbortSignal::new()).await.unwrap();
    assert_eq!(msg.text(), "Héllo, world");
    assert_eq!(deltas, "Héllo, world");
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(msg.tool_calls()[0].arguments, json!({"path":"Cargo.toml"}));
    assert_eq!(msg.usage.input, 12);
    assert_eq!(msg.usage.output, 9);
    let (head, body) = seen.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /v1/messages"));
    assert!(
        head.to_ascii_lowercase()
            .contains("x-api-key: test-key-123")
    );
    assert!(
        head.to_ascii_lowercase()
            .contains("anthropic-version: 2023-06-01")
    );
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"][0]["name"], "read");
}

#[tokio::test]
async fn openai_streams_over_http_and_reports_usage() {
    let chunks: Vec<String> = [
        json!({"choices":[{"delta":{"role":"assistant","content":"Sure"}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":"{\"path\":"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}}]}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":7}}),
    ]
    .iter()
    .map(|c| format!("data: {c}\n\n"))
    .chain(std::iter::once("data: [DONE]\n\n".to_string()))
    .collect();
    let (base, seen) = server(vec![Reply {
        status: 200,
        headers: vec![],
        chunks,
        hang: false,
    }])
    .await;
    let m = model("openai/gpt-5-mini", &base);
    let p = OpenAiProvider::new(http_client().unwrap(), Some("sk-test".into()), None);
    let msgs = vec![Message::user("go")];
    let tools = tools();
    let req = ProviderRequest {
        model: &m,
        system: "sys",
        messages: &msgs,
        tools: &tools,
        thinking: ThinkingLevel::Low,
        max_tokens: None,
    };
    let msg = p
        .stream(req, &mut |_e| {}, &AbortSignal::new())
        .await
        .unwrap();
    assert_eq!(msg.text(), "Sure");
    assert_eq!(msg.tool_calls()[0].arguments, json!({"path":"a.rs"}));
    assert_eq!(msg.usage.input, 50);
    let (head, body) = seen.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /chat/completions"));
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer sk-test")
    );
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn http_errors_are_classified_with_retry_after() {
    let (base, _) = server(vec![
        Reply { status: 429, headers: vec![("retry-after".into(), "7".into())], chunks: vec![r#"{"error":{"message":"rate limited"}}"#.into()], hang: false },
        Reply { status: 400, headers: vec![], chunks: vec![r#"{"error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#.into()], hang: false },
        Reply { status: 401, headers: vec![], chunks: vec![r#"{"error":{"message":"invalid x-api-key"}}"#.into()], hang: false },
    ])
    .await;
    let m = model("anthropic/claude-sonnet-4-5", &base);
    let p = AnthropicProvider::new(http_client().unwrap(), Some("k".into()), None);
    let msgs = vec![Message::user("x")];
    let req = ProviderRequest {
        model: &m,
        system: "",
        messages: &msgs,
        tools: &[],
        thinking: ThinkingLevel::Off,
        max_tokens: None,
    };
    let e1 = p
        .stream(req, &mut |_e| {}, &AbortSignal::new())
        .await
        .unwrap_err();
    assert_eq!(e1.provider_kind(), Some(ProviderErrorKind::RateLimit));
    assert_eq!(e1.retry_after(), Some(Duration::from_secs(7)));
    let e2 = p
        .stream(req, &mut |_e| {}, &AbortSignal::new())
        .await
        .unwrap_err();
    assert!(e2.is_context_overflow());
    let e3 = p
        .stream(req, &mut |_e| {}, &AbortSignal::new())
        .await
        .unwrap_err();
    assert_eq!(e3.provider_kind(), Some(ProviderErrorKind::Auth));
    assert!(e3.to_string().contains("invalid x-api-key"));
}

#[tokio::test]
async fn missing_keys_fail_fast_but_local_servers_need_none() {
    let m = model("anthropic/claude-sonnet-4-5", "http://127.0.0.1:9");
    let p = AnthropicProvider::new(
        http_client().unwrap(),
        None,
        Some("ANTHROPIC_API_KEY".into()),
    );
    let msgs = vec![Message::user("x")];
    let req = ProviderRequest {
        model: &m,
        system: "",
        messages: &msgs,
        tools: &[],
        thinking: ThinkingLevel::Off,
        max_tokens: None,
    };
    let e = p
        .stream(req, &mut |_e| {}, &AbortSignal::new())
        .await
        .unwrap_err();
    assert_eq!(e.provider_kind(), Some(ProviderErrorKind::Auth));
    assert!(e.to_string().contains("ANTHROPIC_API_KEY"));

    let chunks = vec!["data: {\"choices\":[{\"delta\":{\"content\":\"local ok\"},\"finish_reason\":\"stop\"}]}\n\n".to_string(), "data: [DONE]\n\n".into()];
    let (base, seen) = server(vec![Reply {
        status: 200,
        headers: vec![],
        chunks,
        hang: false,
    }])
    .await;
    let local = model("ollama/qwen3-coder", &base);
    let p = OpenAiProvider::new(http_client().unwrap(), None, None);
    let req = ProviderRequest {
        model: &local,
        system: "",
        messages: &msgs,
        tools: &[],
        thinking: ThinkingLevel::Off,
        max_tokens: None,
    };
    let msg = p
        .stream(req, &mut |_e| {}, &AbortSignal::new())
        .await
        .unwrap();
    assert_eq!(msg.text(), "local ok");
    assert!(
        !seen.lock().unwrap()[0]
            .0
            .to_ascii_lowercase()
            .contains("authorization")
    );
}

#[tokio::test]
async fn abort_mid_stream_returns_partial_text_promptly() {
    let events = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial answer"}}),
    ];
    let (base, _) = server(vec![Reply {
        status: 200,
        headers: vec![],
        chunks: sse(&events),
        hang: true,
    }])
    .await;
    let m = model("anthropic/claude-sonnet-4-5", &base);
    let p = AnthropicProvider::new(http_client().unwrap(), Some("k".into()), None);
    let msgs = vec![Message::user("x")];
    let req = ProviderRequest {
        model: &m,
        system: "",
        messages: &msgs,
        tools: &[],
        thinking: ThinkingLevel::Off,
        max_tokens: None,
    };
    let abort = AbortSignal::new();
    let trigger = abort.clone();
    let mut got_delta = false;
    let mut sink = |e: StreamEvent| {
        if matches!(e, StreamEvent::TextDelta { .. }) {
            got_delta = true;
            trigger.abort();
        }
    };
    let started = std::time::Instant::now();
    let msg = tokio::time::timeout(Duration::from_secs(5), p.stream(req, &mut sink, &abort))
        .await
        .unwrap()
        .unwrap();
    assert!(got_delta);
    assert_eq!(msg.stop_reason, StopReason::Aborted);
    assert_eq!(msg.text(), "partial answer");
    assert!(started.elapsed() < Duration::from_secs(3));
}
