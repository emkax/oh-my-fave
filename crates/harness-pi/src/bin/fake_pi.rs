use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

fn emit_line(out: &mut impl Write, val: &Value) {
    let mut line = serde_json::to_string(val).expect("serialize json");
    line.push('\n');
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

fn emit_raw(out: &mut impl Write, bytes: &[u8]) {
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

fn handle_prompt(
    out: &mut impl Write,
    id: Option<&Value>,
    message: &str,
    scenario: &str,
) -> Option<i32> {
    let mut resp = json!({
        "type": "response",
        "command": "prompt",
        "success": true
    });
    if let Some(req_id) = id {
        resp["id"] = req_id.clone();
    }
    emit_line(out, &resp);

    if scenario == "crash" {
        emit_line(out, &json!({"type": "agent_start"}));
        return Some(42);
    }

    if scenario == "delayed" {
        emit_line(out, &json!({"type": "agent_start"}));
        thread::sleep(Duration::from_millis(400));
    } else {
        emit_line(out, &json!({"type": "agent_start"}));
    }

    if scenario == "malformed_line" {
        emit_raw(out, b"{broken-json-stream\n");
        emit_raw(out, b"\xff\xfe\n");
    }

    let text = if scenario == "unicode_separators" {
        format!("Line1\u{2028}Line2\u{2029}Done: {message}")
    } else {
        format!("Completed mock prompt: {message}")
    };

    emit_line(out, &json!({"type": "turn_start"}));
    emit_line(
        out,
        &json!({
            "type": "message_start",
            "message": {"role": "assistant", "content": [], "timestamp": 1733640000000_i64}
        }),
    );
    emit_line(
        out,
        &json!({
            "type": "message_update",
            "usage": {"input": 100, "output": 10, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 110, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": text}
        }),
    );
    let final_msg = json!({
        "role": "assistant",
        "content": [{"type": "text", "text": text}],
        "stopReason": "stop",
        "timestamp": 1733640001000_i64
    });
    emit_line(out, &json!({"type": "message_end", "message": final_msg}));
    emit_line(
        out,
        &json!({"type": "turn_end", "message": final_msg, "toolResults": []}),
    );

    if scenario == "retry_then_settle" {
        emit_line(
            out,
            &json!({"type": "agent_end", "messages": [final_msg], "willRetry": true}),
        );
        emit_line(
            out,
            &json!({
                "type": "auto_retry_start",
                "attempt": 1,
                "maxAttempts": 3,
                "delayMs": 10,
                "errorMessage": "529 transient overload"
            }),
        );
        emit_line(
            out,
            &json!({"type": "auto_retry_end", "success": true, "attempt": 1}),
        );
    }

    emit_line(
        out,
        &json!({"type": "agent_end", "messages": [final_msg], "willRetry": false}),
    );
    emit_line(out, &json!({"type": "agent_settled"}));
    None
}

fn main() -> ExitCode {
    let scenario = std::env::var("FAKE_PI_SCENARIO").unwrap_or_else(|_| "normal".to_string());
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut deferred_first: Option<Value> = None;

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                emit_line(
                    &mut out,
                    &json!({
                        "type": "response",
                        "command": "parse",
                        "success": false,
                        "error": format!("Failed to parse command: {err}")
                    }),
                );
                continue;
            }
        };

        let cmd = parsed.get("type").and_then(Value::as_str).unwrap_or("");
        let id = parsed.get("id").cloned();

        if scenario == "out_of_order" && deferred_first.is_none() && cmd == "get_state" {
            deferred_first = Some(parsed);
            continue;
        }

        let response = match cmd {
            "get_state" => json!({
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": {
                    "model": {
                        "id": "mock-model",
                        "name": "Mock Model",
                        "api": "mock",
                        "provider": "mock",
                        "baseUrl": "",
                        "reasoning": false,
                        "input": ["text"],
                        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                        "contextWindow": 128000,
                        "maxTokens": 8192
                    },
                    "thinkingLevel": "off",
                    "isStreaming": false,
                    "isCompacting": false,
                    "steeringMode": "one-at-a-time",
                    "followUpMode": "one-at-a-time",
                    "sessionId": "fake-session-001",
                    "autoCompactionEnabled": true,
                    "messageCount": 0,
                    "pendingMessageCount": 0
                }
            }),
            "get_commands" => json!({
                "type": "response",
                "command": "get_commands",
                "success": true,
                "data": {"commands": []}
            }),
            "abort" => json!({
                "type": "response",
                "command": "abort",
                "success": true
            }),
            "get_messages" => json!({
                "type": "response",
                "command": "get_messages",
                "success": true,
                "data": {"messages": []}
            }),
            "get_session_stats" => json!({
                "type": "response",
                "command": "get_session_stats",
                "success": true,
                "data": {
                    "sessionId": "fake-session-001",
                    "userMessages": 1,
                    "assistantMessages": 1,
                    "toolCalls": 0,
                    "toolResults": 0,
                    "totalMessages": 2,
                    "tokens": {"input": 100, "output": 10, "cacheRead": 0, "cacheWrite": 0, "total": 110},
                    "cost": 0.0
                }
            }),
            "prompt" => {
                let message = parsed.get("message").and_then(Value::as_str).unwrap_or("");
                if let Some(code) = handle_prompt(&mut out, id.as_ref(), message, &scenario) {
                    return ExitCode::from(code as u8);
                }
                continue;
            }
            other => json!({
                "type": "response",
                "command": other,
                "success": false,
                "error": format!("Unsupported mock command: {other}")
            }),
        };

        let mut resp = response;
        if let Some(req_id) = id {
            resp["id"] = req_id;
        }
        emit_line(&mut out, &resp);

        if let Some(deferred) = deferred_first.take() {
            let mut first_resp = json!({
                "type": "response",
                "command": "get_state",
                "success": true,
                "data": {"thinkingLevel": "off", "isStreaming": false, "isCompacting": false, "steeringMode": "one-at-a-time", "followUpMode": "one-at-a-time", "sessionId": "fake-session-001", "autoCompactionEnabled": true, "messageCount": 0, "pendingMessageCount": 0}
            });
            if let Some(def_id) = deferred.get("id") {
                first_resp["id"] = def_id.clone();
            }
            emit_line(&mut out, &first_resp);
        }
    }

    ExitCode::SUCCESS
}
