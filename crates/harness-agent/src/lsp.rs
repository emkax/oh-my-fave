//! Minimal Language Server Protocol client over stdio.
//!
//! Supports what the agent needs: `initialize`, `didOpen`/`didChange`,
//! `textDocument/definition`, `textDocument/references`, call hierarchy
//! (`prepareCallHierarchy`, `incomingCalls`, `outgoingCalls`) and
//! `textDocument/publishDiagnostics`. One server process per language per
//! session, started on first use and killed with the session.
//!
//! Servers are external programs. Which ones run is decided by
//! `settings.lsp` (global settings only, like `shellPath`); the defaults
//! cover `rust-analyzer`, `typescript-language-server`, `pylsp`/`pyright`
//! and `gopls`, and each starts only when its program is on PATH. A server
//! that fails to start or answer is marked unavailable for the session and
//! the caller falls back to the index or the compiler.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, Notify, oneshot};

use crate::repo::lang::Lang;

/// How to start one language server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSpec {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Languages (`rust`, `typescript`, `javascript`, `python`, `go`, …).
    pub languages: Vec<String>,
    /// Sent as `initializationOptions`.
    #[serde(default)]
    pub init_options: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LspSettings {
    pub enabled: bool,
    /// Extra or replacement servers, tried before the defaults.
    pub servers: Vec<ServerSpec>,
    /// Seconds to wait for `initialize` (indexing servers can be slow).
    pub start_timeout_secs: u64,
    /// Seconds to wait for a request or for diagnostics to settle.
    pub request_timeout_secs: u64,
}

impl Default for LspSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            servers: Vec::new(),
            start_timeout_secs: 30,
            request_timeout_secs: 20,
        }
    }
}

pub fn default_servers() -> Vec<ServerSpec> {
    let s = |c: &str, a: &[&str], l: &[&str]| ServerSpec {
        command: c.into(),
        args: a.iter().map(|x| x.to_string()).collect(),
        languages: l.iter().map(|x| x.to_string()).collect(),
        init_options: None,
    };
    vec![
        s("rust-analyzer", &[], &["rust"]),
        s(
            "typescript-language-server",
            &["--stdio"],
            &["typescript", "javascript"],
        ),
        s("pyright-langserver", &["--stdio"], &["python"]),
        s("pylsp", &[], &["python"]),
        s("gopls", &[], &["go"]),
    ]
}

pub fn language_id(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    match Lang::from_path(path) {
        Lang::TypeScript if lower.ends_with(".tsx") => "typescriptreact",
        Lang::JavaScript if lower.ends_with(".jsx") => "javascriptreact",
        l => l.as_str(),
    }
}

/// Finds a program on PATH (or an absolute path that exists).
pub fn which(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in [
            program.to_string(),
            format!("{program}.exe"),
            format!("{program}.cmd"),
        ] {
            let c = dir.join(&name);
            if c.is_file() {
                return Some(c);
            }
        }
    }
    None
}

/// rustup installs a `rust-analyzer` proxy even when the component is
/// missing; it fails with "Unknown binary". Check that it really runs.
fn usable(program: &Path) -> bool {
    let name = program.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !name.starts_with("rust-analyzer") {
        return true;
    }
    std::process::Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// typescript-language-server needs a TypeScript with `tsserver.js`;
/// point it at the project's own, which is what the project builds with.
fn ts_init_options(root: &Path) -> Option<Value> {
    let mut dir = Some(root);
    while let Some(d) = dir {
        let lib = d.join("node_modules/typescript/lib");
        if lib.join("tsserver.js").is_file() {
            return Some(json!({"tsserver": {"path": lib.to_string_lossy()}}));
        }
        dir = d.parent();
    }
    None
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnostic {
    pub path: String,
    /// 1-based.
    pub line: usize,
    pub column: usize,
    /// error | warning | info | hint
    pub severity: &'static str,
    pub code: Option<String>,
    pub message: String,
    pub source: String,
}

pub fn severity_name(n: u64) -> &'static str {
    match n {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Location {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
/// uri → (publish counter at the time, diagnostics).
type Published = std::sync::Mutex<HashMap<String, (u64, Vec<Value>)>>;

/// One running language server.
pub struct Server {
    pub name: String,
    root: PathBuf,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_id: std::sync::atomic::AtomicU64,
    pending: Pending,
    /// uri → latest published diagnostics (with the version counter at publish time).
    diagnostics: Arc<Published>,
    publish_count: Arc<std::sync::atomic::AtomicU64>,
    published: Arc<Notify>,
    /// uri → version sent to the server.
    open: Mutex<HashMap<String, i64>>,
    timeout: Duration,
    capabilities: std::sync::OnceLock<Value>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.name)
            .field("root", &self.root)
            .finish()
    }
}

fn uri_of(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let encoded: String = s
        .chars()
        .map(|c| match c {
            ' ' => "%20".to_string(),
            '#' => "%23".to_string(),
            '?' => "%3F".to_string(),
            '%' => "%25".to_string(),
            c => c.to_string(),
        })
        .collect();
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn path_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let mut out = String::new();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&rest[i + 1..i + 3], 16)
        {
            out.push(v as char);
            i += 3;
            continue;
        }
        out.push(b[i] as char);
        i += 1;
    }
    #[cfg(windows)]
    let out = out.trim_start_matches('/').to_string();
    Some(PathBuf::from(out))
}

async fn write_msg(w: &Mutex<ChildStdin>, v: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(v).unwrap_or_default();
    let mut w = w.lock().await;
    w.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    w.write_all(&body).await?;
    w.flush().await
}

const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

async fn read_loop(
    r: &mut BufReader<tokio::process::ChildStdout>,
    pending: &Pending,
    diagnostics: &Published,
    publish_count: &std::sync::atomic::AtomicU64,
    published: &Notify,
    weak: &std::sync::Weak<Server>,
) {
    loop {
        let mut len: Option<usize> = None;
        let mut line = String::new();
        loop {
            line.clear();
            match r.read_line(&mut line).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let t = line.trim_end();
            if t.is_empty() {
                break;
            }
            if let Some(v) = t.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().ok();
            }
        }
        let Some(n) = len.filter(|n| *n <= MAX_MESSAGE_BYTES) else {
            return;
        };
        let mut buf = vec![0u8; n];
        if r.read_exact(&mut buf).await.is_err() {
            return;
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str);
        match (msg.get("id"), method) {
            (Some(id), None) => {
                if let Some(id) = id.as_u64()
                    && let Some(tx) = pending.lock().await.remove(&id)
                {
                    let res = match msg.get("error") {
                        Some(e) => Err(e
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("error")
                            .to_string()),
                        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(res);
                }
            }
            (Some(id), Some(m)) => {
                let result = if m == "workspace/configuration" {
                    let n = msg["params"]["items"].as_array().map_or(1, Vec::len);
                    json!(vec![Value::Null; n])
                } else {
                    Value::Null
                };
                if let Some(s) = weak.upgrade() {
                    let _ = write_msg(
                        &s.stdin,
                        &json!({"jsonrpc": "2.0", "id": id, "result": result}),
                    )
                    .await;
                }
            }
            (None, Some("textDocument/publishDiagnostics")) => {
                let uri = msg["params"]["uri"].as_str().unwrap_or("").to_string();
                let list = msg["params"]["diagnostics"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let n = publish_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if let Ok(mut d) = diagnostics.lock() {
                    d.insert(uri, (n, list));
                }
                published.notify_waiters();
            }
            _ => {}
        }
    }
}

impl Server {
    /// Starts `spec` in `root` and completes the `initialize` handshake.
    pub async fn start(
        spec: &ServerSpec,
        root: &Path,
        settings: &LspSettings,
        secret_env: &[String],
    ) -> Result<Arc<Server>, String> {
        let program =
            which(&spec.command).ok_or_else(|| format!("{} is not installed", spec.command))?;
        if !usable(&program) {
            return Err(format!("{} is installed but does not run", spec.command));
        }
        let mut cmd = Command::new(&program);
        cmd.args(&spec.args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for name in secret_env {
            cmd.env_remove(name);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", spec.command))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let publish_count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let published = Arc::new(Notify::new());
        let server = Arc::new(Server {
            name: spec.command.clone(),
            root: root.to_path_buf(),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            next_id: std::sync::atomic::AtomicU64::new(1),
            pending: pending.clone(),
            diagnostics: diagnostics.clone(),
            publish_count: publish_count.clone(),
            published: published.clone(),
            open: Mutex::new(HashMap::new()),
            timeout: Duration::from_secs(settings.request_timeout_secs.clamp(1, 600)),
            capabilities: std::sync::OnceLock::new(),
        });
        // Reader: responses complete pending requests; diagnostics are stored;
        // server-to-client requests get an empty success reply.
        let weak = Arc::downgrade(&server);
        tokio::spawn(async move {
            let mut r = BufReader::new(stdout);
            read_loop(
                &mut r,
                &pending,
                &diagnostics,
                &publish_count,
                &published,
                &weak,
            )
            .await;
            // The server exited or sent garbage: fail every waiting request now.
            pending.lock().await.clear();
        });
        let mut init_options = spec.init_options.clone();
        if init_options.is_none() && spec.command.contains("typescript-language-server") {
            init_options = ts_init_options(root);
        }
        let params = json!({
            "processId": std::process::id(),
            "rootUri": uri_of(root),
            "workspaceFolders": [{"uri": uri_of(root), "name": root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()}],
            "initializationOptions": init_options,
            "capabilities": {
                "textDocument": {
                    "synchronization": {"didSave": false},
                    "publishDiagnostics": {"relatedInformation": false},
                    "definition": {"linkSupport": false},
                    "references": {},
                    "callHierarchy": {}
                },
                "workspace": {"configuration": true, "workspaceFolders": true}
            }
        });
        let start = Duration::from_secs(settings.start_timeout_secs.clamp(1, 600));
        let caps = match tokio::time::timeout(start, server.request_raw("initialize", params)).await
        {
            Ok(Ok(r)) => r.get("capabilities").cloned().unwrap_or(Value::Null),
            Ok(Err(e)) => {
                server.shutdown().await;
                return Err(format!("{} failed to initialize: {e}", spec.command));
            }
            Err(_) => {
                server.shutdown().await;
                return Err(format!(
                    "{} did not answer initialize within {}s",
                    spec.command,
                    start.as_secs()
                ));
            }
        };
        let _ = write_msg(
            &server.stdin,
            &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
        )
        .await;
        let _ = server.capabilities.set(caps);
        Ok(server)
    }

    async fn request_raw(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        write_msg(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .await
        .map_err(|e| format!("{}: {e}", self.name))?;
        rx.await.map_err(|_| format!("{} exited", self.name))?
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        match tokio::time::timeout(self.timeout, self.request_raw(method, params)).await {
            Ok(r) => r,
            Err(_) => Err(format!(
                "{} did not answer {method} within {}s",
                self.name,
                self.timeout.as_secs()
            )),
        }
    }

    pub fn supports(&self, capability: &str) -> bool {
        match self.capabilities.get().and_then(|c| c.get(capability)) {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(_) => true,
        }
    }

    /// Sends the file's current content (didOpen the first time, didChange after).
    pub async fn sync(&self, path: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let uri = uri_of(path);
        let mut open = self.open.lock().await;
        let msg = match open.get_mut(&uri) {
            Some(v) => {
                *v += 1;
                json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
                    "textDocument": {"uri": uri, "version": *v},
                    "contentChanges": [{"text": text}]
                }})
            }
            None => {
                open.insert(uri.clone(), 1);
                let rel = path
                    .strip_prefix(&self.root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned();
                json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
                    "textDocument": {"uri": uri, "languageId": language_id(&rel), "version": 1, "text": text}
                }})
            }
        };
        write_msg(&self.stdin, &msg)
            .await
            .map_err(|e| format!("{}: {e}", self.name))?;
        Ok(uri)
    }

    /// Diagnostics for `path` after syncing it. Waits until the server
    /// publishes for this file and then stays quiet for `settle`, up to the
    /// request timeout. Returns `None` when nothing was published in time.
    pub async fn diagnostics(
        &self,
        path: &Path,
        settle: Duration,
    ) -> Result<Option<Vec<Value>>, String> {
        let before = self.publish_count.load(std::sync::atomic::Ordering::SeqCst);
        let uri = self.sync(path).await?;
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut got: Option<(u64, Vec<Value>)> = None;
        loop {
            // Register for the next publish before looking, so one that
            // arrives in between is not missed.
            let notified = self.published.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let mut fresh = false;
            if let Ok(d) = self.diagnostics.lock()
                && let Some((n, list)) = d.get(&uri)
                && *n > before
                && got.as_ref().is_none_or(|g| g.0 != *n)
            {
                got = Some((*n, list.clone()));
                fresh = true;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            // After a publish for this file, wait `settle` for a newer one
            // (servers often send a fast syntax pass, then a semantic pass).
            let wait = if got.is_some() {
                settle.min(remaining)
            } else {
                remaining
            };
            if wait.is_zero() {
                break;
            }
            if tokio::time::timeout(wait, notified).await.is_err() && (got.is_some() || !fresh) {
                // Timed out: take whatever is stored now and stop.
                if got.is_none()
                    && let Ok(d) = self.diagnostics.lock()
                    && let Some((n, list)) = d.get(&uri)
                    && *n > before
                {
                    got = Some((*n, list.clone()));
                }
                break;
            }
        }
        Ok(got.map(|(_, l)| l))
    }

    fn position(line: usize, column: usize) -> Value {
        json!({"line": line.saturating_sub(1), "character": column.saturating_sub(1)})
    }

    fn locations(&self, v: &Value) -> Vec<Location> {
        let items: Vec<Value> = match v {
            Value::Array(a) => a.clone(),
            Value::Null => Vec::new(),
            o => vec![o.clone()],
        };
        items
            .iter()
            .filter_map(|l| {
                let uri = l.get("uri").or_else(|| l.get("targetUri"))?.as_str()?;
                let range = l.get("range").or_else(|| l.get("targetSelectionRange"))?;
                let p = path_of(uri)?;
                let path = p
                    .strip_prefix(&self.root)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| p.to_string_lossy().into_owned());
                Some(Location {
                    path,
                    line: range["start"]["line"].as_u64()? as usize + 1,
                    column: range["start"]["character"].as_u64()? as usize + 1,
                })
            })
            .collect()
    }

    pub async fn definition(
        &self,
        path: &Path,
        line: usize,
        column: usize,
    ) -> Result<Vec<Location>, String> {
        let uri = self.sync(path).await?;
        let r = self
            .request(
                "textDocument/definition",
                json!({"textDocument": {"uri": uri}, "position": Self::position(line, column)}),
            )
            .await?;
        Ok(self.locations(&r))
    }

    pub async fn references(
        &self,
        path: &Path,
        line: usize,
        column: usize,
    ) -> Result<Vec<Location>, String> {
        let uri = self.sync(path).await?;
        let r = self
            .request(
                "textDocument/references",
                json!({"textDocument": {"uri": uri}, "position": Self::position(line, column), "context": {"includeDeclaration": true}}),
            )
            .await?;
        Ok(self.locations(&r))
    }

    /// Incoming (`incoming = true`) or outgoing calls of the symbol at a position.
    pub async fn calls(
        &self,
        path: &Path,
        line: usize,
        column: usize,
        incoming: bool,
    ) -> Result<Vec<(String, Location)>, String> {
        let uri = self.sync(path).await?;
        let items = self
            .request(
                "textDocument/prepareCallHierarchy",
                json!({"textDocument": {"uri": uri}, "position": Self::position(line, column)}),
            )
            .await?;
        let Some(item) = items.as_array().and_then(|a| a.first()).cloned() else {
            return Ok(Vec::new());
        };
        let method = if incoming {
            "callHierarchy/incomingCalls"
        } else {
            "callHierarchy/outgoingCalls"
        };
        let r = self.request(method, json!({"item": item})).await?;
        let key = if incoming { "from" } else { "to" };
        Ok(r.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| {
                        let it = &c[key];
                        let name = it["name"].as_str()?.to_string();
                        let loc = self
                            .locations(&json!({"uri": it["uri"], "range": it["selectionRange"]}))
                            .into_iter()
                            .next()?;
                        Some((name, loc))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn shutdown(&self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.request_raw("shutdown", Value::Null),
        )
        .await;
        let _ = write_msg(&self.stdin, &json!({"jsonrpc": "2.0", "method": "exit"})).await;
        let mut child = self.child.lock().await;
        if let Some(pid) = child.id() {
            crate::tools::bash::kill_group(pid);
        }
        let _ = child.start_kill();
    }
}

/// Converts LSP diagnostics to ours.
pub fn convert(path: &str, list: &[Value], server: &str) -> Vec<Diagnostic> {
    list.iter()
        .map(|d| Diagnostic {
            path: path.to_string(),
            line: d["range"]["start"]["line"].as_u64().unwrap_or(0) as usize + 1,
            column: d["range"]["start"]["character"].as_u64().unwrap_or(0) as usize + 1,
            severity: severity_name(d["severity"].as_u64().unwrap_or(1)),
            code: match &d["code"] {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            },
            message: d["message"]
                .as_str()
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .to_string(),
            source: d["source"]
                .as_str()
                .map_or_else(|| server.to_string(), String::from),
        })
        .collect()
}

/// Language servers of one session.
pub struct LspPool {
    root: PathBuf,
    settings: LspSettings,
    secret_env: Vec<String>,
    servers: Mutex<HashMap<String, Arc<Server>>>,
    /// Languages whose server could not start, with the reason.
    failed: std::sync::Mutex<HashMap<String, String>>,
    /// Process ids of started servers, so dropping the pool kills their
    /// whole process groups (typescript-language-server starts tsserver).
    pids: std::sync::Mutex<Vec<u32>>,
}

impl Drop for LspPool {
    fn drop(&mut self) {
        if let Ok(p) = self.pids.get_mut() {
            for pid in p.drain(..) {
                crate::tools::bash::kill_group(pid);
            }
        }
    }
}

impl std::fmt::Debug for LspPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspPool").field("root", &self.root).finish()
    }
}

impl LspPool {
    pub fn new(
        root: impl Into<PathBuf>,
        settings: LspSettings,
        secret_env: Vec<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            root: root.into(),
            settings,
            secret_env,
            servers: Mutex::new(HashMap::new()),
            failed: std::sync::Mutex::new(HashMap::new()),
            pids: std::sync::Mutex::new(Vec::new()),
        })
    }

    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    /// A new pool with the same servers for another root (a worktree).
    pub fn rebased(&self, root: impl Into<PathBuf>) -> Arc<Self> {
        Self::new(root, self.settings.clone(), self.secret_env.clone())
    }

    fn specs_for(&self, lang: &str) -> Vec<ServerSpec> {
        self.settings
            .servers
            .iter()
            .cloned()
            .chain(default_servers())
            .filter(|s| s.languages.iter().any(|l| l == lang))
            .collect()
    }

    /// Whether some configured server for `lang` is installed.
    pub fn available_for(&self, lang: &str) -> bool {
        self.enabled()
            && !self.failed.lock().is_ok_and(|f| f.contains_key(lang))
            && self
                .specs_for(lang)
                .iter()
                .any(|s| which(&s.command).is_some_and(|p| usable(&p)))
    }

    /// The running server for `lang`, starting it if needed.
    pub async fn server(&self, lang: &str) -> Result<Arc<Server>, String> {
        if !self.enabled() {
            return Err("language servers are disabled (settings lsp.enabled)".into());
        }
        if let Some(why) = self.failed.lock().ok().and_then(|f| f.get(lang).cloned()) {
            return Err(why);
        }
        let mut servers = self.servers.lock().await;
        if let Some(s) = servers.get(lang) {
            return Ok(s.clone());
        }
        let mut errors = Vec::new();
        for spec in self.specs_for(lang) {
            if which(&spec.command).is_none() {
                continue;
            }
            match Server::start(&spec, &self.root, &self.settings, &self.secret_env).await {
                Ok(s) => {
                    if let Some(pid) = s.child.lock().await.id()
                        && let Ok(mut p) = self.pids.lock()
                    {
                        p.push(pid);
                    }
                    for l in &spec.languages {
                        servers.insert(l.clone(), s.clone());
                    }
                    return Ok(s);
                }
                Err(e) => errors.push(e),
            }
        }
        let why = if errors.is_empty() {
            format!("no language server for {lang} is installed")
        } else {
            errors.join("; ")
        };
        if let Ok(mut f) = self.failed.lock() {
            f.insert(lang.to_string(), why.clone());
        }
        Err(why)
    }

    /// Names of running servers.
    pub async fn running(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .servers
            .lock()
            .await
            .values()
            .map(|s| s.name.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    pub async fn shutdown(&self) {
        let servers: Vec<Arc<Server>> = self.servers.lock().await.drain().map(|(_, s)| s).collect();
        let mut done = std::collections::HashSet::new();
        for s in servers {
            if done.insert(Arc::as_ptr(&s) as usize) {
                s.shutdown().await;
            }
        }
        if let Ok(mut p) = self.pids.lock() {
            p.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip_and_ids() {
        let p = Path::new("/tmp/a b/c#d.ts");
        let u = uri_of(p);
        assert_eq!(u, "file:///tmp/a%20b/c%23d.ts");
        #[cfg(unix)]
        assert_eq!(path_of(&u).unwrap(), p);
        assert_eq!(language_id("web/App.tsx"), "typescriptreact");
        assert_eq!(language_id("src/main.rs"), "rust");
        assert_eq!(severity_name(2), "warning");
        let d = convert(
            "a.ts",
            &[
                json!({"range": {"start": {"line": 0, "character": 6}}, "severity": 1, "code": 2322, "message": "Type 'string' is not assignable\nmore", "source": "typescript"}),
            ],
            "tls",
        );
        assert_eq!(d[0].line, 1);
        assert_eq!(d[0].column, 7);
        assert_eq!(d[0].code.as_deref(), Some("2322"));
        assert_eq!(d[0].message, "Type 'string' is not assignable");
    }

    /// A fake server in Python: answers initialize, definition, references
    /// and call hierarchy, and publishes one diagnostic per didOpen/didChange.
    const FAKE: &str = r#"
import json, sys
def read():
    n = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line: sys.exit(0)
        line = line.decode().strip()
        if not line: break
        if line.lower().startswith('content-length:'): n = int(line.split(':')[1])
    return json.loads(sys.stdin.buffer.read(n))
def send(o):
    b = json.dumps(o).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(b) + b); sys.stdout.buffer.flush()
loc = lambda uri, l: {"uri": uri, "range": {"start": {"line": l, "character": 0}, "end": {"line": l, "character": 3}}}
while True:
    m = read(); meth = m.get('method'); p = m.get('params') or {}
    if meth is None:
        continue  # a response to our workspace/configuration request
    if meth == 'initialize':
        send({"id": 0, "method": "workspace/configuration", "params": {"items": [{}]}})
        send({"jsonrpc": "2.0", "id": m['id'], "result": {"capabilities": {"definitionProvider": True, "referencesProvider": True, "callHierarchyProvider": True}}})
    elif meth in ('textDocument/didOpen', 'textDocument/didChange'):
        uri = p['textDocument']['uri']
        text = p['textDocument'].get('text') or p['contentChanges'][0]['text']
        diags = [{"range": {"start": {"line": i, "character": 0}, "end": {"line": i, "character": 1}}, "severity": 1, "code": "E1", "message": "bad line", "source": "fake"} for i, l in enumerate(text.splitlines()) if 'BAD' in l]
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": diags}})
    elif meth == 'textDocument/definition':
        send({"jsonrpc": "2.0", "id": m['id'], "result": [loc(p['textDocument']['uri'], 4)]})
    elif meth == 'textDocument/references':
        send({"jsonrpc": "2.0", "id": m['id'], "result": [loc(p['textDocument']['uri'], 0), loc(p['textDocument']['uri'], 2)]})
    elif meth == 'textDocument/prepareCallHierarchy':
        send({"jsonrpc": "2.0", "id": m['id'], "result": [{"name": "f", "kind": 12, "uri": p['textDocument']['uri'], "range": loc('', 0)['range'], "selectionRange": loc('', 0)['range']}]})
    elif meth == 'callHierarchy/incomingCalls':
        it = p['item']
        send({"jsonrpc": "2.0", "id": m['id'], "result": [{"from": {"name": "caller", "uri": it['uri'], "range": loc('', 7)['range'], "selectionRange": loc('', 7)['range']}, "fromRanges": []}]})
    elif meth == 'shutdown':
        send({"jsonrpc": "2.0", "id": m['id'], "result": None})
    elif meth == 'exit':
        sys.exit(0)
    elif 'id' in m:
        send({"jsonrpc": "2.0", "id": m['id'], "error": {"code": -32601, "message": "unsupported " + meth}})
"#;

    #[tokio::test]
    async fn talks_to_a_server_over_stdio() {
        if which("python3").is_none() {
            eprintln!("python3 not installed; skipping");
            return;
        }
        let root =
            std::env::temp_dir().join(format!("ohmyfave-lsp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::write(root.join("fake.py"), FAKE).unwrap();
        std::fs::write(root.join("a.ts"), "ok\nBAD here\nok\n").unwrap();
        let spec = ServerSpec {
            command: "python3".into(),
            args: vec![root.join("fake.py").to_string_lossy().into_owned()],
            languages: vec!["typescript".into()],
            init_options: None,
        };
        let pool = LspPool::new(
            &root,
            LspSettings {
                servers: vec![spec],
                request_timeout_secs: 5,
                ..Default::default()
            },
            vec![],
        );
        let s = pool.server("typescript").await.unwrap();
        assert!(s.supports("definitionProvider") && !s.supports("hoverProvider"));
        let d = s
            .diagnostics(&root.join("a.ts"), Duration::from_millis(100))
            .await
            .unwrap()
            .unwrap();
        let d = convert("a.ts", &d, &s.name);
        assert_eq!((d.len(), d[0].line, d[0].severity), (1, 2, "error"));
        std::fs::write(root.join("a.ts"), "ok\nok\n").unwrap();
        let d = s
            .diagnostics(&root.join("a.ts"), Duration::from_millis(100))
            .await
            .unwrap()
            .unwrap();
        assert!(d.is_empty(), "didChange publishes fresh diagnostics");
        let defs = s.definition(&root.join("a.ts"), 1, 1).await.unwrap();
        assert_eq!(
            defs,
            [Location {
                path: "a.ts".into(),
                line: 5,
                column: 1
            }]
        );
        assert_eq!(
            s.references(&root.join("a.ts"), 1, 1).await.unwrap().len(),
            2
        );
        let inc = s.calls(&root.join("a.ts"), 1, 1, true).await.unwrap();
        assert_eq!(inc[0].0, "caller");
        assert_eq!(inc[0].1.line, 8);
        assert!(
            s.request("textDocument/hover", json!({}))
                .await
                .unwrap_err()
                .contains("unsupported")
        );
        assert_eq!(pool.running().await, ["python3"]);
        // A language without a server fails once and is remembered.
        assert!(
            pool.server("haskell")
                .await
                .unwrap_err()
                .contains("no language server")
        );
        assert!(!pool.available_for("haskell"));
        pool.shutdown().await;
        // A server that dies fails the pending request instead of hanging.
        std::fs::write(
            root.join("dies.py"),
            "import sys\nsys.stdin.buffer.readline()\nsys.exit(1)\n",
        )
        .unwrap();
        let dead = LspPool::new(
            &root,
            LspSettings {
                servers: vec![ServerSpec {
                    command: "python3".into(),
                    args: vec![root.join("dies.py").to_string_lossy().into_owned()],
                    languages: vec!["python".into()],
                    init_options: None,
                }],
                start_timeout_secs: 10,
                ..Default::default()
            },
            vec![],
        );
        let t = std::time::Instant::now();
        match dead.server("python").await {
            // The next configured server (the real pylsp, when installed) takes over.
            Ok(s) => assert_ne!(s.name, "python3", "the dead server is skipped"),
            Err(e) => assert!(
                e.contains("exited") || e.contains("failed to initialize"),
                "{e}"
            ),
        }
        assert!(t.elapsed() < Duration::from_secs(8));
        dead.shutdown().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
