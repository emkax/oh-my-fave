//! RPC conformance: spawns the real `ohmyfave-agent --mode rpc` binary with
//! the exact arguments and environment `harness-pi::PiLaunchConfig::
//! isolated_real_pi` uses, and speaks the same JSONL records
//! `harness-pi::PiRpcClient` sends and parses.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

struct Rpc {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::UnboundedReceiver<Value>,
    raw_lines: mpsc::UnboundedReceiver<String>,
    backlog: Vec<Value>,
    next: u64,
    _dir: TempDir,
}

struct TempDir(std::path::PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Rpc {
    /// Same flags and sanitized env as PiLaunchConfig::isolated_real_pi + PiRpcClient::spawn.
    async fn spawn(script: Value, extra: &[&str]) -> Self {
        let base =
            std::env::temp_dir().join(format!("ohmyfave-rpc-{}", uuid::Uuid::new_v4().simple()));
        let cwd = base.join("ws");
        let agent = base.join("agent");
        let sessions = base.join("sessions");
        for d in [&cwd, &agent, &sessions] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(cwd.join("README.md"), "# demo\n").unwrap();
        let mut args: Vec<String> = [
            "--mode",
            "rpc",
            "--no-builtin-tools",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
            "--no-context-files",
            "--no-approve",
            "--offline",
            "--session-dir",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.push(sessions.to_string_lossy().into_owned());
        args.extend(["--model".to_string(), "scripted/scripted".to_string()]);
        args.extend(extra.iter().map(|s| s.to_string()));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ohmyfave-agent"));
        cmd.args(&args)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd.env_clear();
        if let Ok(p) = std::env::var("PATH") {
            cmd.env("PATH", p);
        }
        cmd.env("PI_CODING_AGENT_DIR", &agent)
            .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
            .env("PI_OFFLINE", "1")
            .env("PI_TELEMETRY", "0");
        cmd.env("OHMYFAVE_SCRIPT", script.to_string());
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let (ltx, raw_lines) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            // Split on LF only, like PiRpcClient::read_stdout_lf.
            let mut r = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                if r.read_until(b'\n', &mut buf).await.unwrap_or(0) == 0 {
                    break;
                }
                let line = String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\n', '\r'])
                    .to_string();
                let _ = ltx.send(line.clone());
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    let _ = tx.send(v);
                }
            }
        });
        Self {
            child,
            stdin,
            rx,
            raw_lines,
            backlog: Vec::new(),
            next: 1,
            _dir: TempDir(base),
        }
    }

    async fn send_raw(&mut self, line: &str) {
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn next_matching(&mut self, pred: impl Fn(&Value) -> bool, secs: u64) -> Value {
        if let Some(i) = self.backlog.iter().position(&pred) {
            return self.backlog.remove(i);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            let v = tokio::time::timeout_at(deadline, self.rx.recv())
                .await
                .expect("timed out waiting for record")
                .expect("stdout closed");
            if pred(&v) {
                return v;
            }
            self.backlog.push(v);
        }
    }

    /// PiRpcClient::send_command: attach a fresh id, wait for the response with that id.
    async fn command(&mut self, mut cmd: Value) -> Value {
        let id = format!("req-{}-test", self.next);
        self.next += 1;
        cmd["id"] = json!(id);
        self.send_raw(&cmd.to_string()).await;
        self.next_matching(|v| v["type"] == "response" && v["id"] == json!(id), 20)
            .await
    }

    async fn settle(&mut self) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let v = self.next_matching(|v| v["type"] != "response", 30).await;
            let done = v["type"] == "agent_settled";
            seen.push(v);
            if done {
                return seen;
            }
        }
    }
}

#[tokio::test]
async fn speaks_pi_rpc_like_harness_pi_expects() {
    let mut rpc = Rpc::spawn(json!(["Line1\u{2028}Line2\u{2029}Done"]), &[]).await;

    // Malformed input gets an id-less parse error, exactly like real Pi 0.85.1.
    rpc.send_raw("{not-valid-json").await;
    let parse = rpc.next_matching(|v| v["command"] == "parse", 10).await;
    assert_eq!(parse["success"], false);
    assert!(
        parse["error"]
            .as_str()
            .unwrap()
            .starts_with("Failed to parse command")
    );
    assert!(parse.get("id").is_none());

    let state = rpc.command(json!({"type": "get_state"})).await;
    assert_eq!(state["success"], true);
    for key in [
        "model",
        "thinkingLevel",
        "isStreaming",
        "isCompacting",
        "steeringMode",
        "followUpMode",
        "sessionFile",
        "sessionId",
        "autoCompactionEnabled",
        "messageCount",
        "pendingMessageCount",
    ] {
        assert!(state["data"].get(key).is_some(), "get_state lacks {key}");
    }
    assert_eq!(state["data"]["model"]["provider"], "scripted");
    assert_eq!(state["data"]["steeringMode"], "one-at-a-time");
    assert!(
        state["data"]["sessionFile"]
            .as_str()
            .unwrap()
            .contains("sessions"),
        "--session-dir is honored"
    );

    let cmds = rpc.command(json!({"type": "get_commands"})).await;
    assert_eq!(
        cmds["data"]["commands"],
        json!([]),
        "--no-skills --no-prompt-templates leave no commands"
    );

    // prompt_and_settle: accepted response, then events until agent_settled.
    let accepted = rpc
        .command(json!({"type": "prompt", "message": "hello"}))
        .await;
    assert_eq!(accepted["success"], true);
    assert_eq!(accepted["data"]["disposition"], "started");
    let events = rpc.settle().await;
    let types: Vec<&str> = events
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .filter(|t| *t != "message_update")
        .collect();
    assert_eq!(types.first(), Some(&"agent_start"));
    assert_eq!(&types[types.len() - 2..], ["agent_end", "agent_settled"]);
    assert!(types.contains(&"turn_start"));
    // Fields PiRpcClient reads from message_update and message_end.
    let delta: String = events
        .iter()
        .filter(|e| e["type"] == "message_update")
        .filter_map(|e| {
            e.pointer("/assistantMessageEvent/delta")
                .and_then(Value::as_str)
        })
        .collect();
    assert_eq!(
        delta, "Line1\u{2028}Line2\u{2029}Done",
        "U+2028/2029 survive LF-only framing"
    );
    let end = events
        .iter()
        .rev()
        .find(|e| e["type"] == "message_end" && e["message"]["role"] == "assistant")
        .unwrap();
    assert_eq!(end["message"]["content"][0]["type"], "text");
    assert_eq!(end["message"]["stopReason"], "stop");
    assert!(
        end["message"]
            .pointer("/usage/totalTokens")
            .and_then(Value::as_u64)
            .is_some()
    );
    assert!(
        end["message"]
            .pointer("/usage/cost/total")
            .and_then(Value::as_f64)
            .is_some()
    );
    let agent_end = events.iter().find(|e| e["type"] == "agent_end").unwrap();
    assert_eq!(agent_end["willRetry"], false);

    let msgs = rpc.command(json!({"type": "get_messages"})).await;
    assert_eq!(msgs["data"]["messages"].as_array().unwrap().len(), 2);
    let stats = rpc.command(json!({"type": "get_session_stats"})).await;
    for key in [
        "sessionId",
        "userMessages",
        "assistantMessages",
        "toolCalls",
        "toolResults",
        "totalMessages",
        "tokens",
        "cost",
    ] {
        assert!(stats["data"].get(key).is_some(), "stats lacks {key}");
    }
    let last = rpc
        .command(json!({"type": "get_last_assistant_text"}))
        .await;
    assert!(last["data"]["text"].as_str().unwrap().ends_with("Done"));
    let unknown = rpc.command(json!({"type": "teleport"})).await;
    assert_eq!(unknown["success"], false);

    // Closing stdin shuts the process down cleanly (PiRpcClient::shutdown).
    drop(rpc.stdin);
    let status = tokio::time::timeout(Duration::from_secs(10), rpc.child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    let _ = &mut rpc.raw_lines;
}

#[tokio::test]
async fn tool_calls_permission_dialogs_steering_and_abort() {
    // The harness launch passes --no-builtin-tools; tool flows need the tools, so spawn without it.
    let script = json!([
        {"toolCalls": [{"name": "write", "arguments": {"path": "a.txt", "content": "hi"}}]},
        {"text": "now waiting", "delayMs": 400},
        "steered reply"
    ]);
    let mut rpc = spawn_with_tools(script).await;

    let accepted = rpc
        .command(json!({"type": "prompt", "message": "make a.txt"}))
        .await;
    assert_eq!(accepted["data"]["disposition"], "started");
    // Permission request is forwarded as an extension UI select dialog.
    let ui = rpc
        .next_matching(|v| v["type"] == "extension_ui_request", 20)
        .await;
    assert_eq!(ui["method"], "select");
    assert!(
        ui["message"].as_str().unwrap().contains("+hi"),
        "dialog shows the diff"
    );
    let busy = rpc
        .command(json!({"type": "prompt", "message": "again"}))
        .await;
    assert_eq!(
        busy["success"], false,
        "prompt during a run needs streamingBehavior"
    );
    let steer = rpc
        .command(
            json!({"type": "prompt", "message": "also say hello", "streamingBehavior": "steer"}),
        )
        .await;
    assert_eq!(steer["data"]["disposition"], "queued");
    let state = rpc.command(json!({"type": "get_state"})).await;
    assert_eq!(
        state["data"]["isStreaming"], true,
        "get_state answers during a run"
    );
    assert_eq!(state["data"]["pendingMessageCount"], 1);
    let ui_id = ui["id"].as_str().unwrap().to_string();
    rpc.send_raw(
        &json!({"type": "extension_ui_response", "id": ui_id, "value": "Allow once"}).to_string(),
    )
    .await;
    let events = rpc.settle().await;
    let end = events
        .iter()
        .find(|e| e["type"] == "tool_execution_end")
        .unwrap();
    assert_eq!(end["isError"], false);
    assert_eq!(end["toolName"], "write");
    let users: Vec<String> = events
        .iter()
        .filter(|e| e["type"] == "message_start" && e["message"]["role"] == "user")
        .map(|e| {
            e["message"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert!(
        users.contains(&"also say hello".to_string()),
        "steering was delivered: {users:?}"
    );

    // Abort a long command mid-run; abort responds after the session is idle.
    let script_abort =
        json!([{"toolCalls": [{"name": "bash", "arguments": {"command": "sleep 30"}}]}]);
    let mut rpc2 = spawn_with_tools_yolo(script_abort).await;
    rpc2.command(json!({"type": "prompt", "message": "wait"}))
        .await;
    rpc2.next_matching(|v| v["type"] == "tool_execution_start", 20)
        .await;
    let t = std::time::Instant::now();
    let aborted = rpc2.command(json!({"type": "abort"})).await;
    assert_eq!(aborted["success"], true);
    let settled = rpc2
        .next_matching(|v| v["type"] == "agent_settled", 10)
        .await;
    assert_eq!(settled["aborted"], true);
    assert!(t.elapsed() < Duration::from_secs(6));
}

async fn spawn_with_tools(script: Value) -> Rpc {
    spawn_custom(script, &["--permission-mode", "ask"]).await
}

async fn spawn_with_tools_yolo(script: Value) -> Rpc {
    spawn_custom(script, &["--permission-mode", "yolo"]).await
}

/// Like the harness launch, but keeps built-in tools so tool flows can be exercised.
async fn spawn_custom(script: Value, extra: &[&str]) -> Rpc {
    let base = std::env::temp_dir().join(format!(
        "ohmyfave-rpc-tools-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let cwd = base.join("ws");
    let agent = base.join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ohmyfave-agent"));
    cmd.args([
        "--mode",
        "rpc",
        "--no-session",
        "--model",
        "scripted/scripted",
    ])
    .args(extra);
    cmd.current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd.env("OHMYFAVE_AGENT_DIR", &agent)
        .env("OHMYFAVE_SCRIPT", script.to_string());
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let (ltx, raw_lines) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut r = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            if r.read_until(b'\n', &mut buf).await.unwrap_or(0) == 0 {
                break;
            }
            let line = String::from_utf8_lossy(&buf)
                .trim_end_matches(['\n', '\r'])
                .to_string();
            let _ = ltx.send(line.clone());
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let _ = tx.send(v);
            }
        }
    });
    Rpc {
        child,
        stdin,
        rx,
        raw_lines,
        backlog: Vec::new(),
        next: 1,
        _dir: TempDir(base),
    }
}
