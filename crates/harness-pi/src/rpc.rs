use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use harness_core::{HarnessError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub const PINNED_PI_VERSION: &str = "0.85.1";
pub const DEFAULT_MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PiLaunchConfig {
    pub program: String,
    pub base_args: Vec<String>,
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub session_dir: PathBuf,
    pub extra_env: Vec<(String, String)>,
    pub expected_version: Option<String>,
    pub version_check_program: Option<String>,
    pub request_timeout: Duration,
    pub max_line_bytes: usize,
}

impl PiLaunchConfig {
    pub fn isolated_real_pi(
        program: impl Into<String>,
        pre_args: Vec<String>,
        cwd: PathBuf,
        agent_dir: PathBuf,
        session_dir: PathBuf,
    ) -> Self {
        let mut base_args = pre_args;
        base_args.extend(
            [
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
            .into_iter()
            .map(String::from),
        );
        base_args.push(session_dir.to_string_lossy().into_owned());

        Self {
            program: program.into(),
            base_args,
            cwd,
            agent_dir,
            session_dir,
            extra_env: vec![],
            expected_version: Some(PINNED_PI_VERSION.to_string()),
            version_check_program: None,
            request_timeout: Duration::from_secs(15),
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub command: String,
    pub success: bool,
    pub data: Option<Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PiStreamEvent {
    AgentStart,
    TurnStart,
    MessageDelta(String),
    MessageEnd {
        text: Option<String>,
        stop_reason: Option<String>,
        tokens_total: Option<u64>,
        cost_total: Option<f64>,
    },
    AgentEnd {
        will_retry: bool,
    },
    AgentSettled,
    AutoRetryStart {
        attempt: u32,
        error_message: Option<String>,
    },
    AutoRetryEnd {
        success: bool,
    },
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        args: Value,
    },
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        partial_preview: String,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        is_error: bool,
        result_preview: String,
    },
    AutoCompactionStart {
        reason: String,
    },
    AutoCompactionEnd {
        aborted: bool,
        will_retry: bool,
        tokens_before: Option<u64>,
    },
    ExtensionUiRequest {
        raw: Value,
    },
    ExtensionError {
        extension_path: Option<String>,
        error: String,
    },
    UnknownEvent {
        event_type: String,
        raw: Value,
    },
    MalformedLine {
        reason: String,
    },
    ProcessExited {
        code: Option<i32>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettledTurnOutput {
    pub assistant_text: Option<String>,
    pub stop_reason: Option<String>,
    pub tokens_total: Option<u64>,
    pub cost_total: Option<f64>,
    pub retried: bool,
}

/// Async JSONL RPC client supervising an isolated Pi child process.
pub struct PiRpcClient {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<RpcResponse>>>>,
    events_tx: broadcast::Sender<PiStreamEvent>,
    child: Arc<Mutex<Option<Child>>>,
    last_exit_code: Arc<Mutex<Option<i32>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
    next_id: AtomicU64,
    request_timeout: Duration,
}

impl PiRpcClient {
    pub async fn spawn(config: &PiLaunchConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.agent_dir)
            .map_err(|e| HarnessError::Io(format!("create agent_dir: {e}")))?;
        std::fs::create_dir_all(&config.session_dir)
            .map_err(|e| HarnessError::Io(format!("create session_dir: {e}")))?;

        if let Some(expected_ver) = &config.expected_version {
            verify_pi_version(
                config
                    .version_check_program
                    .as_deref()
                    .unwrap_or(&config.program),
                expected_ver,
            )
            .await?;
        }

        let mut cmd = Command::new(&config.program);
        cmd.args(&config.base_args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Sanitized environment: never pass ambient host credentials or operator ~/.pi home.
        cmd.env_clear();
        for key in ["PATH", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        cmd.env("PI_CODING_AGENT_DIR", &config.agent_dir);
        cmd.env("PI_CODING_AGENT_SESSION_DIR", &config.session_dir);
        cmd.env("PI_OFFLINE", "1");
        cmd.env("PI_SKIP_VERSION_CHECK", "1");
        cmd.env("PI_TELEMETRY", "0");
        for (k, v) in &config.extra_env {
            cmd.env(k, v);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| HarnessError::Runtime(format!("spawn Pi '{}': {e}", config.program)))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::Runtime("missing Pi stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::Runtime("missing Pi stdout pipe".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| HarnessError::Runtime("missing Pi stderr pipe".into()))?;

        let (events_tx, _) = broadcast::channel(256);
        let pending: Arc<Mutex<HashMap<String, oneshot::Sender<RpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));

        let pending_reader = Arc::clone(&pending);
        let events_reader = events_tx.clone();
        let max_line = config.max_line_bytes;
        let reader_task = tokio::spawn(async move {
            read_stdout_lf(stdout, max_line, pending_reader, events_reader).await;
        });

        let stderr_store = Arc::clone(&stderr_lines);
        let stderr_task = tokio::spawn(async move {
            drain_stderr(stderr, stderr_store).await;
        });

        let child_arc = Arc::new(Mutex::new(Some(child)));
        let last_exit_code = Arc::new(Mutex::new(None));
        let child_waiter = Arc::clone(&child_arc);
        let exit_waiter = Arc::clone(&last_exit_code);
        let events_exit = events_tx.clone();
        tokio::spawn(async move {
            // Monitor unexpected child death without blocking stdin/stdout.
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                let mut guard = child_waiter.lock().await;
                let Some(ch) = guard.as_mut() else {
                    break;
                };
                match ch.try_wait() {
                    Ok(Some(status)) => {
                        *exit_waiter.lock().await = status.code();
                        let _ = events_exit.send(PiStreamEvent::ProcessExited {
                            code: status.code(),
                        });
                        *guard = None;
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            stdin: Arc::new(Mutex::new(Some(stdin))),
            pending,
            events_tx,
            child: child_arc,
            last_exit_code,
            reader_task: Mutex::new(Some(reader_task)),
            stderr_task: Mutex::new(Some(stderr_task)),
            stderr_lines,
            next_id: AtomicU64::new(1),
            request_timeout: config.request_timeout,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<PiStreamEvent> {
        self.events_tx.subscribe()
    }

    pub async fn send_command(&self, mut cmd: Value) -> Result<RpcResponse> {
        let req_id = format!(
            "req-{}-{}",
            self.next_id.fetch_add(1, Ordering::Relaxed),
            Uuid::new_v4().simple()
        );
        if let Some(obj) = cmd.as_object_mut() {
            obj.insert("id".into(), Value::String(req_id.clone()));
        } else {
            return Err(HarnessError::Validation(
                "RPC command must be a JSON object".into(),
            ));
        }

        let mut encoded = serde_json::to_vec(&cmd)
            .map_err(|e| HarnessError::Validation(format!("serialize RPC command: {e}")))?;
        encoded.push(b'\n');

        let (tx, rx) = oneshot::channel();
        {
            let mut pend = self.pending.lock().await;
            pend.insert(req_id.clone(), tx);
        }

        {
            let mut stdin_guard = self.stdin.lock().await;
            let Some(stdin) = stdin_guard.as_mut() else {
                self.pending.lock().await.remove(&req_id);
                return Err(HarnessError::Runtime("Pi stdin already closed".into()));
            };
            if let Err(err) = stdin.write_all(&encoded).await {
                self.pending.lock().await.remove(&req_id);
                return Err(HarnessError::Runtime(format!("write Pi stdin: {err}")));
            }
            if let Err(err) = stdin.flush().await {
                self.pending.lock().await.remove(&req_id);
                return Err(HarnessError::Runtime(format!("flush Pi stdin: {err}")));
            }
        }

        let resp = tokio::time::timeout(self.request_timeout, rx)
            .await
            .map_err(|_| HarnessError::Runtime(format!("RPC timeout waiting for {req_id}")))?
            .map_err(|_| HarnessError::Runtime(format!("RPC channel dropped for {req_id}")))?;

        if !resp.success {
            return Err(HarnessError::Runtime(format!(
                "Pi command '{}' failed: {}",
                resp.command,
                resp.error.unwrap_or_else(|| "unknown error".into())
            )));
        }
        Ok(resp)
    }

    pub async fn get_state(&self) -> Result<Value> {
        let resp = self.send_command(json!({"type": "get_state"})).await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn get_commands(&self) -> Result<Value> {
        let resp = self.send_command(json!({"type": "get_commands"})).await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn abort(&self) -> Result<()> {
        let _ = self.send_command(json!({"type": "abort"})).await?;
        Ok(())
    }

    pub async fn clear_queue(&self) -> Result<Value> {
        let resp = self.send_command(json!({"type": "clear_queue"})).await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn abort_and_clear_queue(&self) -> Result<Value> {
        let cleared = self.clear_queue().await?;
        self.abort().await?;
        Ok(cleared)
    }

    pub async fn steer(&self, message: &str) -> Result<()> {
        let _ = self
            .send_command(json!({ "type": "steer", "message": message }))
            .await?;
        Ok(())
    }

    pub async fn follow_up(&self, message: &str) -> Result<()> {
        let _ = self
            .send_command(json!({ "type": "follow_up", "message": message }))
            .await?;
        Ok(())
    }

    pub async fn compact(&self, custom_instructions: Option<&str>) -> Result<Value> {
        let mut cmd = json!({ "type": "compact" });
        if let Some(inst) = custom_instructions
            && let Some(obj) = cmd.as_object_mut()
        {
            obj.insert("customInstructions".into(), Value::String(inst.to_string()));
        }
        let resp = self.send_command(cmd).await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn get_session_stats(&self) -> Result<Value> {
        let resp = self
            .send_command(json!({ "type": "get_session_stats" }))
            .await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn get_messages(&self) -> Result<Value> {
        let resp = self.send_command(json!({ "type": "get_messages" })).await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn set_model(&self, provider: &str, model_id: &str) -> Result<Value> {
        let resp = self
            .send_command(json!({
                "type": "set_model",
                "provider": provider,
                "modelId": model_id,
            }))
            .await?;
        Ok(resp.data.unwrap_or(Value::Null))
    }

    pub async fn respond_extension_ui(&self, resp: &crate::protocol::RpcUiResponse) -> Result<()> {
        self.send_raw_line(resp.to_wire_json()).await
    }

    /// Sends a one-way `extension_ui_response` frame (no RPC response is emitted by Pi).
    pub async fn send_raw_line(&self, payload: Value) -> Result<()> {
        let mut encoded = serde_json::to_vec(&payload)
            .map_err(|e| HarnessError::Validation(format!("serialize RPC frame: {e}")))?;
        encoded.push(b'\n');

        let mut stdin_guard = self.stdin.lock().await;
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err(HarnessError::Runtime("Pi stdin already closed".into()));
        };
        stdin
            .write_all(&encoded)
            .await
            .map_err(|e| HarnessError::Runtime(format!("write Pi stdin: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| HarnessError::Runtime(format!("flush Pi stdin: {e}")))?;
        Ok(())
    }

    /// Subscribes BEFORE dispatching prompt, verifies acceptance, and waits for `agent_settled`.
    pub async fn prompt_and_settle(
        &self,
        message: &str,
        settle_timeout: Duration,
    ) -> Result<SettledTurnOutput> {
        let mut rx = self.subscribe();
        let _accepted = self
            .send_command(json!({
                "type": "prompt",
                "message": message
            }))
            .await?;

        let mut assistant_text: Option<String> = None;
        let mut stop_reason: Option<String> = None;
        let mut tokens_total: Option<u64> = None;
        let mut cost_total: Option<f64> = None;
        let mut retried = false;

        let wait_fut = async {
            loop {
                match rx.recv().await {
                    Ok(PiStreamEvent::MessageEnd {
                        text,
                        stop_reason: sr,
                        tokens_total: tok,
                        cost_total: cost,
                    }) => {
                        if text.is_some() {
                            assistant_text = text;
                        }
                        if sr.is_some() {
                            stop_reason = sr;
                        }
                        if tok.is_some() {
                            tokens_total = tok;
                        }
                        if cost.is_some() {
                            cost_total = cost;
                        }
                    }
                    Ok(PiStreamEvent::AgentEnd { will_retry }) => {
                        if will_retry {
                            retried = true;
                        }
                    }
                    Ok(PiStreamEvent::AutoRetryStart { .. }) => {
                        retried = true;
                    }
                    Ok(PiStreamEvent::AgentSettled) => {
                        return Ok(SettledTurnOutput {
                            assistant_text,
                            stop_reason,
                            tokens_total,
                            cost_total,
                            retried,
                        });
                    }
                    Ok(PiStreamEvent::ProcessExited { code }) => {
                        return Err(HarnessError::Runtime(format!(
                            "Pi process exited before agent_settled (exit code: {code:?})"
                        )));
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(skipped = n, "Pi event subscriber lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(HarnessError::Runtime(
                            "Pi event stream closed before agent_settled".into(),
                        ));
                    }
                }
            }
        };

        match tokio::time::timeout(settle_timeout, wait_fut).await {
            Ok(res) => res,
            Err(_) => {
                let _ = self.abort().await;
                Err(HarnessError::Runtime(
                    "timed out waiting for Pi agent_settled".into(),
                ))
            }
        }
    }

    pub async fn stderr_snapshot(&self) -> Vec<String> {
        self.stderr_lines.lock().await.clone()
    }

    pub async fn shutdown(&self) -> Result<Option<i32>> {
        {
            let mut stdin_guard = self.stdin.lock().await;
            if let Some(mut stdin) = stdin_guard.take() {
                let _ = stdin.shutdown().await;
            }
        }

        let mut exit_code = None;
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            {
                let mut guard = self.child.lock().await;
                if let Some(ch) = guard.as_mut() {
                    if let Ok(Some(st)) = ch.try_wait() {
                        exit_code = st.code();
                        *guard = None;
                        break;
                    }
                } else {
                    exit_code = *self.last_exit_code.lock().await;
                    break;
                }
            }
            if tokio::time::Instant::now() >= wait_deadline {
                let mut guard = self.child.lock().await;
                if let Some(ch) = guard.as_mut() {
                    let _ = ch.kill().await;
                    if let Ok(st) = ch.wait().await {
                        exit_code = st.code();
                    }
                    *guard = None;
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        if let Some(handle) = self.reader_task.lock().await.take() {
            let _ = handle.await;
        }
        if let Some(handle) = self.stderr_task.lock().await.take() {
            let _ = handle.await;
        }
        Ok(exit_code)
    }
}

async fn verify_pi_version(program: &str, expected: &str) -> Result<()> {
    let out = Command::new(program)
        .arg("--version")
        .output()
        .await
        .map_err(|e| HarnessError::Runtime(format!("failed running '{program} --version': {e}")))?;
    if !out.status.success() {
        return Err(HarnessError::Runtime(format!(
            "'{program} --version' exited with {:?}",
            out.status.code()
        )));
    }
    let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if actual != expected {
        return Err(HarnessError::Validation(format!(
            "Pi version mismatch: expected '{expected}', got '{actual}'"
        )));
    }
    Ok(())
}

/// Strict LF (0x0A) JSONL reader; strips optional trailing CR (0x0D) and never splits on U+2028/U+2029.
async fn read_stdout_lf(
    mut stdout: tokio::process::ChildStdout,
    max_line_bytes: usize,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<RpcResponse>>>>,
    events_tx: broadcast::Sender<PiStreamEvent>,
) {
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut chunk = [0_u8; 4096];

    loop {
        match stdout.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let mut line_bytes: Vec<u8> = buf.drain(..=pos).collect();
                    line_bytes.pop(); // remove '\n'
                    if line_bytes.last() == Some(&b'\r') {
                        line_bytes.pop();
                    }
                    if line_bytes.len() > max_line_bytes {
                        let _ = events_tx.send(PiStreamEvent::MalformedLine {
                            reason: format!("line exceeded {max_line_bytes} bytes"),
                        });
                        continue;
                    }
                    if !line_bytes.is_empty() {
                        process_line(&line_bytes, &pending, &events_tx).await;
                    }
                }
                if buf.len() > max_line_bytes {
                    let _ = events_tx.send(PiStreamEvent::MalformedLine {
                        reason: format!("unterminated line exceeded {max_line_bytes} bytes"),
                    });
                    buf.clear();
                }
            }
            Err(_) => break,
        }
    }

    if !buf.is_empty() {
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        process_line(&buf, &pending, &events_tx).await;
    }
}

async fn process_line(
    line_bytes: &[u8],
    pending: &Arc<Mutex<HashMap<String, oneshot::Sender<RpcResponse>>>>,
    events_tx: &broadcast::Sender<PiStreamEvent>,
) {
    let Ok(text) = std::str::from_utf8(line_bytes) else {
        let _ = events_tx.send(PiStreamEvent::MalformedLine {
            reason: "invalid UTF-8 sequence in RPC stdout".into(),
        });
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        let _ = events_tx.send(PiStreamEvent::MalformedLine {
            reason: "invalid JSON in RPC stdout".into(),
        });
        return;
    };

    let msg_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    if msg_type == "response" {
        if let Ok(resp) = serde_json::from_value::<RpcResponse>(val.clone()) {
            if let Some(id) = &resp.id {
                if let Some(tx) = pending.lock().await.remove(id) {
                    let _ = tx.send(resp);
                }
            } else {
                tracing::warn!(command = %resp.command, error = ?resp.error, "id-less RPC response");
            }
        }
        return;
    }

    let event = match msg_type {
        "agent_start" => PiStreamEvent::AgentStart,
        "turn_start" => PiStreamEvent::TurnStart,
        "message_update" => {
            let delta = val
                .pointer("/assistantMessageEvent/delta")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            PiStreamEvent::MessageDelta(delta)
        }
        "message_end" => {
            let msg = val.get("message").unwrap_or(&Value::Null);
            let text = msg
                .get("content")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            if c.get("type").and_then(Value::as_str) == Some("text") {
                                c.get("text").and_then(Value::as_str)
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("")
                })
                .filter(|s| !s.is_empty());
            let stop_reason = msg
                .get("stopReason")
                .and_then(Value::as_str)
                .map(String::from);
            let tokens_total = msg.pointer("/usage/totalTokens").and_then(Value::as_u64);
            let cost_total = msg.pointer("/usage/cost/total").and_then(Value::as_f64);
            PiStreamEvent::MessageEnd {
                text,
                stop_reason,
                tokens_total,
                cost_total,
            }
        }
        "agent_end" => PiStreamEvent::AgentEnd {
            will_retry: val
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "agent_settled" => PiStreamEvent::AgentSettled,
        "auto_retry_start" => PiStreamEvent::AutoRetryStart {
            attempt: val.get("attempt").and_then(Value::as_u64).unwrap_or(0) as u32,
            error_message: val
                .get("errorMessage")
                .and_then(Value::as_str)
                .map(String::from),
        },
        "auto_retry_end" => PiStreamEvent::AutoRetryEnd {
            success: val.get("success").and_then(Value::as_bool).unwrap_or(false),
        },
        "tool_execution_start" => PiStreamEvent::ToolExecutionStart {
            tool_call_id: val
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tool_name: val
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            args: val.get("args").cloned().unwrap_or(Value::Null),
        },
        "tool_execution_update" => PiStreamEvent::ToolExecutionUpdate {
            tool_call_id: val
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tool_name: val
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            partial_preview: compact_preview(val.get("partialResult").unwrap_or(&Value::Null), 512),
        },
        "tool_execution_end" => PiStreamEvent::ToolExecutionEnd {
            tool_call_id: val
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tool_name: val
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            is_error: val.get("isError").and_then(Value::as_bool).unwrap_or(false),
            result_preview: compact_preview(val.get("result").unwrap_or(&Value::Null), 512),
        },
        "auto_compaction_start" => PiStreamEvent::AutoCompactionStart {
            reason: val
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("threshold")
                .to_string(),
        },
        "auto_compaction_end" => PiStreamEvent::AutoCompactionEnd {
            aborted: val.get("aborted").and_then(Value::as_bool).unwrap_or(false),
            will_retry: val
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            tokens_before: val.pointer("/result/tokensBefore").and_then(Value::as_u64),
        },
        "extension_ui_request" => PiStreamEvent::ExtensionUiRequest { raw: val },
        "extension_error" => PiStreamEvent::ExtensionError {
            extension_path: val
                .get("extensionPath")
                .and_then(Value::as_str)
                .map(String::from),
            error: val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown extension error")
                .to_string(),
        },
        other => PiStreamEvent::UnknownEvent {
            event_type: other.to_string(),
            raw: val,
        },
    };
    let _ = events_tx.send(event);
}

async fn drain_stderr(mut stderr: tokio::process::ChildStderr, lines_out: Arc<Mutex<Vec<String>>>) {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    let s = String::from_utf8_lossy(&line).trim_end().to_string();
                    let mut guard = lines_out.lock().await;
                    if guard.len() < 200 {
                        guard.push(s);
                    }
                }
            }
            Err(_) => break,
        }
    }
}

fn compact_preview(val: &Value, max_chars: usize) -> String {
    let raw = match val {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    raw.chars().take(max_chars).collect()
}
