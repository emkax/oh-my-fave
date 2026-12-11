use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use harness_context::SkillRegistry;
use harness_core::{
    HarnessError, PolicyEngine, ProjectId, Result, Role, RunId, SessionId, TicketId,
};
use harness_mcp::{McpBackend, McpGateway, McpRegistry, TrustedSessionIdentity};
use harness_policy::{DefaultPolicyEngine, RoleProfile};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

use crate::protocol::RuntimeSessionMetadata;
use crate::rpc::{PINNED_PI_VERSION, PiLaunchConfig};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeToolDescriptor {
    pub server_id: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportedToolInfo {
    pub name: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportedInventory {
    pub active_tools: Vec<String>,
    pub all_tools: Vec<ReportedToolInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InvokeBody {
    server_id: String,
    tool_name: String,
    #[serde(default)]
    arguments: Value,
}

/// Optional Phase-2 specialized runtime hooks exposed through `GatewayHttpServer`.
pub trait RuntimeGatewayHooks: Send + Sync {
    fn session_metadata(&self) -> &RuntimeSessionMetadata;
    fn extra_tools(&self) -> Vec<BridgeToolDescriptor>;
    fn inactive_initial_tools(&self) -> BTreeSet<String>;
    fn prepare_context(
        &self,
        phase: &str,
        active_tools: &[String],
        prompt: Option<&str>,
        messages: Option<&[Value]>,
    ) -> Result<Value>;
    fn search_tools(&self, query: &str, capability_tags: &[String]) -> Result<Value>;
    fn activate_tools(&self, tool_ids: &[String]) -> Result<Vec<String>>;
    fn search_skills(&self, query: &str) -> Result<Value>;
    fn load_skill(&self, name: &str) -> Result<Value>;
    fn build_compaction(
        &self,
        first_kept_entry_id: Option<&str>,
        tokens_before: Option<u64>,
    ) -> Result<Value>;
}

/// Optional Phase-3 native software engineering workflow hooks exposed through `GatewayHttpServer`.
pub trait WorkflowGatewayHooks: Send + Sync {
    fn catalog_json(&self) -> Value;
    fn completions_json(&self, command: &str, prefix: &str) -> Value;
    fn request_run(&self, command: &str, args: &str, request_id: &str) -> Result<Value>;
    fn run_status(&self, run_id: Option<&str>) -> Result<Value>;
    fn resume_run(&self, run_id: &str) -> Result<Value>;
    fn cancel_run(&self, run_id: &str, reason: &str) -> Result<Value>;
    fn approve_run(&self, run_id: &str) -> Result<Value>;
}

pub struct GuardedSessionMaterialization {
    pub role: Role,
    pub agent_dir: PathBuf,
    pub session_dir: PathBuf,
    pub system_prompt_path: PathBuf,
    pub expected_tools: BTreeSet<String>,
    pub skill_dirs: Vec<PathBuf>,
    pub launch_config: PiLaunchConfig,
}

/// Authenticated per-session localhost HTTP gateway consumed exclusively by the thin Pi bridge.
pub struct GatewayHttpServer {
    addr: SocketAddr,
    inventory_rx: Mutex<Option<oneshot::Receiver<ReportedInventory>>>,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl GatewayHttpServer {
    pub async fn start<E, B>(
        gateway: Arc<McpGateway<E, B>>,
        registry: Arc<McpRegistry>,
        session_token: String,
    ) -> Result<Self>
    where
        E: PolicyEngine + 'static,
        B: McpBackend + 'static,
    {
        Self::start_with_runtime(gateway, registry, session_token, None).await
    }

    pub async fn start_with_runtime<E, B>(
        gateway: Arc<McpGateway<E, B>>,
        registry: Arc<McpRegistry>,
        session_token: String,
        runtime_hooks: Option<Arc<dyn RuntimeGatewayHooks>>,
    ) -> Result<Self>
    where
        E: PolicyEngine + 'static,
        B: McpBackend + 'static,
    {
        Self::start_with_extensions(gateway, registry, session_token, runtime_hooks, None).await
    }

    pub async fn start_with_extensions<E, B>(
        gateway: Arc<McpGateway<E, B>>,
        registry: Arc<McpRegistry>,
        session_token: String,
        runtime_hooks: Option<Arc<dyn RuntimeGatewayHooks>>,
        workflow_hooks: Option<Arc<dyn WorkflowGatewayHooks>>,
    ) -> Result<Self>
    where
        E: PolicyEngine + 'static,
        B: McpBackend + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| HarnessError::Runtime(format!("bind gateway loopback: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| HarnessError::Runtime(format!("gateway local_addr: {e}")))?;

        let (inv_tx, inv_rx) = oneshot::channel();
        let inv_tx_slot = Arc::new(Mutex::new(Some(inv_tx)));
        let (shut_tx, mut shut_rx) = oneshot::channel();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shut_rx => break,
                    accept_res = listener.accept() => {
                        let Ok((stream, _)) = accept_res else {
                            break;
                        };
                        let gw = Arc::clone(&gateway);
                        let reg = Arc::clone(&registry);
                        let tok = session_token.clone();
                        let inv_slot = Arc::clone(&inv_tx_slot);
                        let rt_hooks = runtime_hooks.clone();
                        let wf_hooks = workflow_hooks.clone();
                        tokio::spawn(async move {
                            let _ = handle_http_conn(stream, gw, reg, &tok, inv_slot, rt_hooks, wf_hooks).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            inventory_rx: Mutex::new(Some(inv_rx)),
            shutdown_tx: Mutex::new(Some(shut_tx)),
            task: Mutex::new(Some(task)),
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn wait_for_inventory(&self, timeout: Duration) -> Result<ReportedInventory> {
        let rx = self
            .inventory_rx
            .lock()
            .await
            .take()
            .ok_or_else(|| HarnessError::StateConflict("inventory already awaited".into()))?;
        tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| HarnessError::Runtime("timed out waiting for Pi bridge inventory".into()))?
            .map_err(|_| HarnessError::Runtime("inventory channel closed before handshake".into()))
    }

    pub async fn shutdown(&self) {
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.task.lock().await.take() {
            let _ = handle.await;
        }
    }
}

async fn handle_http_conn<E, B>(
    mut stream: TcpStream,
    gateway: Arc<McpGateway<E, B>>,
    registry: Arc<McpRegistry>,
    expected_token: &str,
    inv_slot: Arc<Mutex<Option<oneshot::Sender<ReportedInventory>>>>,
    runtime_hooks: Option<Arc<dyn RuntimeGatewayHooks>>,
    workflow_hooks: Option<Arc<dyn WorkflowGatewayHooks>>,
) -> Result<()>
where
    E: PolicyEngine + 'static,
    B: McpBackend + 'static,
{
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0_u8; 4096];
    let header_end;
    loop {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|e| HarnessError::Io(format!("read http req: {e}")))?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = find_bytes(&raw, b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if raw.len() > 256 * 1024 {
            write_http(
                &mut stream,
                413,
                &json!({"error": "request header too large"}),
            )
            .await;
            return Ok(());
        }
    }

    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut content_len: usize = 0;
    let mut auth_header: Option<String> = None;
    for h in lines {
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = Some(v.trim().to_string());
            }
        }
    }

    let provided_tok = auth_header
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !constant_time_eq(provided_tok.as_bytes(), expected_token.as_bytes()) {
        write_http(&mut stream, 401, &json!({"error": "unauthorized"})).await;
        return Ok(());
    }

    if content_len > 1024 * 1024 {
        write_http(&mut stream, 413, &json!({"error": "payload too large"})).await;
        return Ok(());
    }

    while raw.len() < header_end + content_len {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|e| HarnessError::Io(format!("read http body: {e}")))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let body = &raw[header_end..raw.len().min(header_end + content_len)];

    let (path_only, query_str) = path.split_once('?').unwrap_or((&path, ""));
    match (method.as_str(), path_only) {
        ("GET", "/tools") => match gateway.visible_tools(expected_token) {
            Ok(tools) => {
                let inactive = runtime_hooks
                    .as_ref()
                    .map(|h| h.inactive_initial_tools())
                    .unwrap_or_default();
                let mut descriptors = Vec::new();
                for t in tools {
                    let name = t.name.to_string();
                    let server_id = registry
                        .list_servers()
                        .into_iter()
                        .find(|s| s.tools.iter().any(|st| st.name == name))
                        .map(|s| s.id.clone())
                        .unwrap_or_else(|| "local-workspace".into());
                    let active = !inactive.contains(&name);
                    descriptors.push(BridgeToolDescriptor {
                        server_id,
                        name,
                        description: t.description.map(|d| d.to_string()).unwrap_or_default(),
                        input_schema: Value::Object((*t.input_schema).clone()),
                        active,
                    });
                }
                if let Some(ref hooks) = runtime_hooks {
                    descriptors.extend(hooks.extra_tools());
                }
                write_http(
                    &mut stream,
                    200,
                    &json!({
                        "tools": descriptors,
                        "runtimeEnabled": runtime_hooks.is_some(),
                        "workflowsEnabled": workflow_hooks.is_some()
                    }),
                )
                .await;
            }
            Err(err) => {
                write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await;
            }
        },
        ("GET", "/session/meta") => match &runtime_hooks {
            Some(hooks) => {
                write_http(&mut stream, 200, &json!(hooks.session_metadata())).await;
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime metadata unavailable in legacy mode" }),
                )
                .await
            }
        },
        ("POST", "/context") => match &runtime_hooks {
            Some(hooks) => {
                let Ok(req_v) = serde_json::from_slice::<Value>(body) else {
                    write_http(
                        &mut stream,
                        400,
                        &json!({ "error": "invalid context json" }),
                    )
                    .await;
                    return Ok(());
                };
                let phase = req_v
                    .get("phase")
                    .and_then(Value::as_str)
                    .unwrap_or("context");
                let prompt = req_v.get("prompt").and_then(Value::as_str);
                let active_tools: Vec<String> = req_v
                    .get("activeTools")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let msgs = req_v
                    .get("messages")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice);
                match hooks.prepare_context(phase, &active_tools, prompt, msgs) {
                    Ok(res) => write_http(&mut stream, 200, &res).await,
                    Err(err) => {
                        let code = if matches!(err, HarnessError::StateConflict(_)) {
                            409
                        } else {
                            403
                        };
                        write_http(&mut stream, code, &json!({ "error": err.to_string() })).await;
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime hooks disabled" }),
                )
                .await
            }
        },
        ("POST", "/tools/search") => match &runtime_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let query = req_v.get("query").and_then(Value::as_str).unwrap_or("");
                let tags: Vec<String> = req_v
                    .get("capabilityTags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                match hooks.search_tools(query, &tags) {
                    Ok(res) => write_http(&mut stream, 200, &res).await,
                    Err(err) => {
                        write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime hooks disabled" }),
                )
                .await
            }
        },
        ("POST", "/tools/activate") => match &runtime_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let ids: Vec<String> = req_v
                    .get("toolIds")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                match hooks.activate_tools(&ids) {
                    Ok(active_tools) => {
                        write_http(&mut stream, 200, &json!({ "activeTools": active_tools })).await
                    }
                    Err(err) => {
                        write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime hooks disabled" }),
                )
                .await
            }
        },
        ("POST", "/skills/search") => match &runtime_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let query = req_v.get("query").and_then(Value::as_str).unwrap_or("");
                match hooks.search_skills(query) {
                    Ok(res) => write_http(&mut stream, 200, &res).await,
                    Err(err) => {
                        write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime hooks disabled" }),
                )
                .await
            }
        },
        ("POST", "/skills/load") => match &runtime_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let name = req_v.get("name").and_then(Value::as_str).unwrap_or("");
                match hooks.load_skill(name) {
                    Ok(res) => write_http(&mut stream, 200, &res).await,
                    Err(err) => {
                        write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime hooks disabled" }),
                )
                .await
            }
        },
        ("POST", "/compaction/checkpoint") => match &runtime_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let first_kept = req_v.get("firstKeptEntryId").and_then(Value::as_str);
                let tokens_before = req_v.get("tokensBefore").and_then(Value::as_u64);
                match hooks.build_compaction(first_kept, tokens_before) {
                    Ok(compaction) => {
                        write_http(&mut stream, 200, &json!({ "compaction": compaction })).await
                    }
                    Err(err) => {
                        write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "runtime hooks disabled" }),
                )
                .await
            }
        },
        ("POST", "/inventory") => {
            let Ok(inv) = serde_json::from_slice::<ReportedInventory>(body) else {
                write_http(
                    &mut stream,
                    400,
                    &json!({ "error": "invalid inventory json" }),
                )
                .await;
                return Ok(());
            };
            if let Some(tx) = inv_slot.lock().await.take() {
                let _ = tx.send(inv);
            }
            write_http(&mut stream, 200, &json!({ "ok": true })).await;
        }
        ("POST", "/invoke") => {
            let Ok(req_body) = serde_json::from_slice::<InvokeBody>(body) else {
                write_http(&mut stream, 400, &json!({ "error": "invalid invoke json" })).await;
                return Ok(());
            };
            match gateway.invoke_tool(
                expected_token,
                &req_body.server_id,
                &req_body.tool_name,
                &req_body.arguments,
                None,
                None,
            ) {
                Ok(res) => write_http(&mut stream, 200, &json!(res)).await,
                Err(err) => {
                    write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                }
            }
        }
        ("GET", "/workflows/catalog") => match &workflow_hooks {
            Some(hooks) => write_http(&mut stream, 200, &hooks.catalog_json()).await,
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "workflows disabled on this gateway" }),
                )
                .await
            }
        },
        ("GET", "/workflows/completions") => match &workflow_hooks {
            Some(hooks) => {
                let cmd = query_param(query_str, "command").unwrap_or_default();
                let prefix = query_param(query_str, "prefix").unwrap_or_default();
                write_http(&mut stream, 200, &hooks.completions_json(&cmd, &prefix)).await;
            }
            None => {
                write_http(&mut stream, 200, &json!({ "items": [] })).await;
            }
        },
        ("GET", "/workflows/status") => match &workflow_hooks {
            Some(hooks) => {
                let run_id = query_param(query_str, "run_id");
                match hooks.run_status(run_id.as_deref()) {
                    Ok(v) => write_http(&mut stream, 200, &v).await,
                    Err(err) => {
                        write_http(&mut stream, 404, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "workflows disabled on this gateway" }),
                )
                .await
            }
        },
        ("POST", "/workflows/run") => match &workflow_hooks {
            Some(hooks) => {
                let Ok(req_v) = serde_json::from_slice::<Value>(body) else {
                    write_http(
                        &mut stream,
                        400,
                        &json!({ "error": "invalid workflow run json" }),
                    )
                    .await;
                    return Ok(());
                };
                let cmd = req_v.get("command").and_then(Value::as_str).unwrap_or("");
                let args = req_v.get("args").and_then(Value::as_str).unwrap_or("");
                let req_id = req_v
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or("req-auto");
                match hooks.request_run(cmd, args, req_id) {
                    Ok(v) => write_http(&mut stream, 200, &v).await,
                    Err(err) => {
                        let status = if matches!(err, HarnessError::PolicyDenied(_)) {
                            403
                        } else if matches!(err, HarnessError::StateConflict(_)) {
                            409
                        } else {
                            400
                        };
                        write_http(&mut stream, status, &json!({ "error": err.to_string() })).await;
                    }
                }
            }
            None => {
                write_http(
                    &mut stream,
                    404,
                    &json!({ "error": "workflows disabled on this gateway" }),
                )
                .await
            }
        },
        ("POST", "/workflows/resume") => match &workflow_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let run_id = req_v.get("runId").and_then(Value::as_str).unwrap_or("");
                match hooks.resume_run(run_id) {
                    Ok(v) => write_http(&mut stream, 200, &v).await,
                    Err(err) => {
                        write_http(&mut stream, 409, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => write_http(&mut stream, 404, &json!({ "error": "workflows disabled" })).await,
        },
        ("POST", "/workflows/cancel") => match &workflow_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let run_id = req_v.get("runId").and_then(Value::as_str).unwrap_or("");
                let reason = req_v
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("operator_cancelled");
                match hooks.cancel_run(run_id, reason) {
                    Ok(v) => write_http(&mut stream, 200, &v).await,
                    Err(err) => {
                        write_http(&mut stream, 400, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => write_http(&mut stream, 404, &json!({ "error": "workflows disabled" })).await,
        },
        ("POST", "/workflows/approve") => match &workflow_hooks {
            Some(hooks) => {
                let req_v = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
                let run_id = req_v.get("runId").and_then(Value::as_str).unwrap_or("");
                match hooks.approve_run(run_id) {
                    Ok(v) => write_http(&mut stream, 200, &v).await,
                    Err(err) => {
                        write_http(&mut stream, 403, &json!({ "error": err.to_string() })).await
                    }
                }
            }
            None => write_http(&mut stream, 404, &json!({ "error": "workflows disabled" })).await,
        },
        _ => write_http(&mut stream, 404, &json!({ "error": "not found" })).await,
    }
    Ok(())
}

fn query_param(query: &str, key: &str) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = u8::from_str_radix(&input[i + 1..i + 3], 16)
        {
            out.push(hex as char);
            i += 3;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Builds isolated per-role Pi launch configurations and verifies effective tool inventories.
pub struct RoleSessionFactory {
    bridge_entry_path: PathBuf,
}

impl RoleSessionFactory {
    pub fn new(bridge_entry_path: impl AsRef<Path>) -> Result<Self> {
        let p = bridge_entry_path.as_ref().to_path_buf();
        if !p.exists() {
            return Err(HarnessError::NotFound(format!(
                "pi-bridge entrypoint not found: {}",
                p.display()
            )));
        }
        Ok(Self {
            bridge_entry_path: p,
        })
    }

    pub fn role_system_prompt(role: Role, profile: &RoleProfile) -> String {
        let (inputs, outputs, ownership, escalation) = match role {
            Role::ProjectManager => (
                "User request, read-only repo context, approved to-create/ inputs",
                "Validated requirements, AC, architecture, contracts, ticket DAG, and dry-run/approved sync reports",
                "Owns to-create/generated/<plan-id>/ planning artifacts only; cannot edit app source or run shell",
                "Record blocking unknowns as open_decisions; request operator approval before GitHub writes",
            ),
            Role::BackEnd => (
                "Approved ticket revision, REQ/AC IDs, API/schema contract, repository conventions",
                "Scoped backend diff/commit, reversible migration evidence, unit/integration logs, structured Handoff",
                "Owns ticket-scoped backend paths only; cannot modify frontend or production secrets",
                "Emit ContractRevisionProposed handoff if API/schema change is required",
            ),
            Role::FrontEnd => (
                "Approved ticket, UX spec, agreed API contract and mock fixtures",
                "Scoped UI implementation with loading/empty/error/success/accessible states, tests, Handoff",
                "Owns ticket-scoped frontend paths only; cannot modify backend source",
                "Block and escalate if agreed API contract endpoint is missing",
            ),
            Role::Testing => (
                "Requirements/AC, integrated Git SHA, test environment, risk profile",
                "Traceable test plan, automated tests in tests/**, independent gate logs, DefectReports",
                "Owns tests/** and reports/** only; cannot edit application source or mandatory gate policy",
                "Return defects with severity and reproduction to the responsible specialist role",
            ),
            Role::GodMode => (
                "User goal, approved ticket graph, role catalog, budgets, approval policy",
                "Coordinated specialist dispatch, dependency tracking, bounded repairs, readiness summary",
                "Supervisor only; cannot bypass approvals, isolation, or testing gates, or spawn recursive god-mode",
                "Request explicit operator approval for external GitHub writes or draft PR creation",
            ),
            Role::Reviewer => (
                "Integrated diff, ticket acceptance criteria, contracts, and test evidence",
                "Read-only structured code review report in reports/reviews/**",
                "Owns review reports only; cannot edit application source or deploy",
                "Escalate architectural mismatches or unverified claims as blocking review comments",
            ),
            Role::Security => (
                "Target SHA diff, dependency lockfiles, threat model, and approval policy",
                "Security audit report in reports/security/** and defect reports",
                "Read-only audit plus security-gate command profile; cannot mutate source or deploy",
                "Require explicit operator approval for deep security-audit runs and block severe findings",
            ),
            Role::DevOps => (
                "Infra templates, CI/CD config, build artifacts, and approval scope",
                "Previewed infra diff checks in infra/** with separate credentials and zero live deployment",
                "Owns infra/** previews only; automatic production deployment is unconditionally denied",
                "Escalate live release actions to human operators outside the harness",
            ),
        };

        format!(
            "# Harness Role Contract: {role}\n\n\
             - Description: {}\n\
             - Expected Inputs: {inputs}\n\
             - Expected Outputs: {outputs}\n\
             - Ownership & Boundaries: {ownership}\n\
             - Refusal & Escalation: {escalation}\n\
             - Completion Contract: Emit structured JSON outcome via authorized tools only; never fabricate verification results.\n",
            profile.description
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn materialize_session<E: PolicyEngine, B: McpBackend>(
        &self,
        gateway: &McpGateway<E, B>,
        skill_registry: &SkillRegistry,
        role_profile: &RoleProfile,
        project_id: &ProjectId,
        run_id: &RunId,
        session_id: &SessionId,
        ticket_id: Option<TicketId>,
        worktree_path: &Path,
        state_root: &Path,
        gateway_url: &str,
        pi_program: &str,
        pi_pre_args: Vec<String>,
    ) -> Result<(GuardedSessionMaterialization, String)> {
        let token = gateway.mint_session_token(TrustedSessionIdentity {
            project_id: project_id.clone(),
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            role: role_profile.role,
            ticket_id,
            policy_revision: 1,
        });

        let visible = gateway.visible_tools(&token)?;
        let expected_tools: BTreeSet<String> = visible.iter().map(|t| t.name.to_string()).collect();

        let sess_root = state_root
            .join("projects")
            .join(project_id.as_str())
            .join("sessions")
            .join(session_id.as_str());
        let agent_dir = sess_root.join("agent");
        let session_dir = sess_root.join("pi-sessions");
        fs::create_dir_all(&agent_dir)
            .map_err(|e| HarnessError::Io(format!("create agent_dir: {e}")))?;
        fs::create_dir_all(&session_dir)
            .map_err(|e| HarnessError::Io(format!("create session_dir: {e}")))?;

        // Sanitized Pi settings: disable built-in tools, project trust, telemetry, and ambient skill commands.
        let settings = json!({
            "defaultTools": [],
            "defaultProjectTrust": "never",
            "enableInstallTelemetry": false,
            "enableSkillCommands": false
        });
        fs::write(
            agent_dir.join("settings.json"),
            serde_json::to_vec_pretty(&settings).expect("serialize settings"),
        )
        .map_err(|e| HarnessError::Io(format!("write isolated settings.json: {e}")))?;

        let system_prompt_path = agent_dir.join("SYSTEM.md");
        fs::write(
            &system_prompt_path,
            Self::role_system_prompt(role_profile.role, role_profile),
        )
        .map_err(|e| HarnessError::Io(format!("write SYSTEM.md: {e}")))?;

        let selected_skills =
            skill_registry.select_descriptions(role_profile.role, role_profile, &[], 2000);
        let skill_dirs: Vec<PathBuf> = selected_skills
            .selected
            .into_iter()
            .map(|s| s.skill_dir)
            .collect();

        let mut args = pi_pre_args;
        args.extend(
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
        args.push(session_dir.to_string_lossy().into_owned());
        args.push("-e".into());
        args.push(self.bridge_entry_path.to_string_lossy().into_owned());
        args.push("--append-system-prompt".into());
        args.push(system_prompt_path.to_string_lossy().into_owned());
        for sdir in &skill_dirs {
            args.push("--skill".into());
            args.push(sdir.to_string_lossy().into_owned());
        }

        let launch_config = PiLaunchConfig {
            program: pi_program.to_string(),
            base_args: args,
            cwd: worktree_path.to_path_buf(),
            agent_dir: agent_dir.clone(),
            session_dir: session_dir.clone(),
            extra_env: vec![
                ("HARNESS_GATEWAY_URL".into(), gateway_url.to_string()),
                ("HARNESS_SESSION_TOKEN".into(), token.clone()),
            ],
            expected_version: Some(PINNED_PI_VERSION.to_string()),
            version_check_program: None,
            request_timeout: Duration::from_secs(15),
            max_line_bytes: crate::rpc::DEFAULT_MAX_LINE_BYTES,
        };

        Ok((
            GuardedSessionMaterialization {
                role: role_profile.role,
                agent_dir,
                session_dir,
                system_prompt_path,
                expected_tools,
                skill_dirs,
                launch_config,
            },
            token,
        ))
    }

    /// Fails closed if any active tool violates the policy inventory, if any built-in tool is
    /// active, or if any unexpected non-builtin (e.g. ambient extension) tool is registered.
    pub fn verify_reported_inventory(
        expected_tools: &BTreeSet<String>,
        reported: &ReportedInventory,
    ) -> Result<()> {
        let active_set: BTreeSet<&str> = reported.active_tools.iter().map(String::as_str).collect();
        for active in &reported.active_tools {
            if !expected_tools.contains(active) {
                return Err(HarnessError::PolicyDenied(format!(
                    "unexpected active tool reported by Pi runtime: '{active}'"
                )));
            }
        }
        for info in &reported.all_tools {
            if info.source == "builtin" {
                if active_set.contains(info.name.as_str()) {
                    return Err(HarnessError::PolicyDenied(format!(
                        "built-in tool '{}' is active in guarded Pi session",
                        info.name
                    )));
                }
                continue;
            }
            if !expected_tools.contains(&info.name) {
                return Err(HarnessError::PolicyDenied(format!(
                    "unexpected non-builtin tool '{}' (source '{}') registered in Pi session",
                    info.name, info.source
                )));
            }
        }
        for exp in expected_tools {
            if !active_set.contains(exp.as_str()) {
                return Err(HarnessError::Runtime(format!(
                    "expected authorized tool '{exp}' was not activated by Pi bridge"
                )));
            }
        }
        Ok(())
    }
}

/// Convenience helper loading embedded defaults for `RoleProfile` + `DefaultPolicyEngine`.
pub fn load_default_policy_engine() -> Result<DefaultPolicyEngine> {
    DefaultPolicyEngine::with_defaults()
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn write_http(stream: &mut TcpStream, status: u16, body: &Value) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let json_bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        json_bytes.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(&json_bytes).await;
    let _ = stream.flush().await;
}
