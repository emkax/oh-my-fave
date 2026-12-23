//! Coding tools. Each tool declares a JSON schema, a permission class and
//! an async `execute`. The registry turns them into model tool specs.

pub mod bash;
pub mod code;
pub mod diagnostics;
pub mod edit;
pub mod engine;
pub mod find;
pub mod git;
pub mod grep;
pub mod jobs;
pub mod loading;
pub mod ls;
pub mod parallel;
pub mod patch;
pub mod plan;
pub mod read;
pub mod search;
pub mod task;
pub mod todo;
pub mod undo;
pub mod verify;
pub mod web;
pub mod write;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::abort::AbortSignal;
use crate::provider::BoxFuture;
use crate::redact::Redactor;
use crate::types::{Content, ToolSpec};

/// What a tool can do, for the permission gate and the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// Reads files or lists directories. Safe to run in parallel.
    Read,
    /// Creates or changes files.
    Edit,
    /// Runs shell commands.
    Execute,
    /// Sends a request to a host outside this machine (`web_fetch`).
    Network,
    /// Starts a subagent. Every call the subagent makes passes its own gate.
    Delegate,
    /// Changes only agent-internal state (for example the todo list).
    Internal,
}

#[derive(Debug, Clone, Default)]
pub struct ToolOutput {
    pub content: Vec<Content>,
    pub is_error: bool,
    /// UI-only details (diffs, exit codes). Not sent to the model.
    pub details: Option<Value>,
}

impl ToolOutput {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            content: vec![Content::text(s)],
            is_error: false,
            details: None,
        }
    }

    pub fn error(s: impl Into<String>) -> Self {
        Self {
            content: vec![Content::text(s)],
            is_error: true,
            details: None,
        }
    }

    pub fn with_details(mut self, d: Value) -> Self {
        self.details = Some(d);
        self
    }

    pub fn text_content(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A file the agent has read, so edits can detect concurrent changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadStamp {
    pub mtime_ms: i128,
    pub len: u64,
}

pub fn stamp(meta: &std::fs::Metadata) -> ReadStamp {
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i128);
    ReadStamp {
        mtime_ms,
        len: meta.len(),
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TodoItem {
    pub content: String,
    /// pending | in_progress | completed
    pub status: String,
}

/// Shared state and services for tool calls in one session.
#[derive(Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub shell: String,
    pub redactor: Arc<Redactor>,
    /// Env vars stripped from shell commands (provider keys and other secrets).
    pub secret_env: Arc<Vec<String>>,
    pub read_files: Arc<Mutex<HashMap<PathBuf, ReadStamp>>>,
    pub todos: Arc<Mutex<Vec<TodoItem>>>,
    pub default_timeout_secs: u64,
    /// Extra environment for shell commands (applied before secrets are removed).
    pub extra_env: Arc<Vec<(String, String)>>,
    /// 0 for the main agent, 1 inside a subagent. Subagents cannot start subagents.
    pub depth: u8,
    /// Background shell jobs, shared with subagents. Dropping the last
    /// reference kills every job still running.
    pub jobs: Arc<jobs::JobTable>,
    /// Repository index, built on first use and shared with subagents.
    pub repo: Arc<crate::repo::RepoCache>,
    /// Language servers, started on first use and shared with subagents.
    pub lsp: Arc<crate::lsp::LspPool>,
    /// Which tools' schemas are sent to the model (dynamic loading). Each
    /// agent has its own; the default sends every tool.
    pub tool_set: Arc<loading::ToolSet>,
    /// Timeouts, retries and output limits around every tool call.
    pub engine: Arc<engine::EngineSettings>,
    /// Structured task state (plan, acceptance, files, checks, errors).
    pub task: Arc<Mutex<crate::state::TaskState>>,
    /// Full tool outputs for `recall`, dedupe and masking.
    pub observations: Arc<Mutex<crate::budget::ObservationStore>>,
    /// Token budget for what is sent to the model.
    pub context: Arc<crate::budget::ContextSettings>,
    /// Verification before completion. Off by default for a bare
    /// context; the runtime turns it on from settings.
    pub verify: Arc<crate::verify::VerifySettings>,
    /// Loop, progress and budget limits for a run.
    pub stop: Arc<crate::stop::StopSettings>,
    /// AGENTS.md / CLAUDE.md files already in the model's context, so a
    /// nested guide is added to a tool result only the first time.
    pub guides_seen: Arc<Mutex<crate::repo::notes::GuideTracker>>,
    /// Content of files before each change, for `undo` and `/undo`.
    /// Shared with subagents, so their changes can be rolled back too.
    pub journal: Arc<Mutex<crate::patch_intel::Journal>>,
    /// Picks the model per request (shared with subagents: one health
    /// table and one session spend). Off for a bare context.
    pub router: Arc<crate::router::Router>,
    /// How this agent constrains routing (class, pinned model, author).
    pub route: crate::router::RouteScope,
}

/// Strips Windows extended-length verbatim prefixes (`\\?\` / `\\?\UNC\`) so canonical
/// paths remain compatible with display, globbing, and CLI expectations while preserving
/// exact Unix paths unchanged.
pub fn strip_verbatim_prefix(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    p
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();
        let cwd = std::fs::canonicalize(&cwd)
            .map(strip_verbatim_prefix)
            .unwrap_or(cwd);
        Self {
            shell: default_shell(),
            redactor: Arc::new(Redactor::default()),
            secret_env: Arc::new(Vec::new()),
            read_files: Arc::new(Mutex::new(HashMap::new())),
            todos: Arc::new(Mutex::new(Vec::new())),
            default_timeout_secs: 120,
            extra_env: Arc::new(Vec::new()),
            depth: 0,
            jobs: jobs::JobTable::new(),
            repo: crate::repo::RepoCache::new(&cwd),
            lsp: crate::lsp::LspPool::new(&cwd, crate::lsp::LspSettings::default(), Vec::new()),
            tool_set: loading::ToolSet::all(),
            engine: Arc::new(engine::EngineSettings::default()),
            task: Arc::new(Mutex::new(crate::state::TaskState::default())),
            observations: crate::budget::ObservationStore::new(),
            context: Arc::new(crate::budget::ContextSettings::default()),
            verify: Arc::new(crate::verify::VerifySettings {
                gate: false,
                ..Default::default()
            }),
            stop: Arc::new(crate::stop::StopSettings::default()),
            guides_seen: Arc::new(Mutex::new(crate::repo::notes::GuideTracker::default())),
            journal: Arc::new(Mutex::new(crate::patch_intel::Journal::default())),
            router: crate::router::Router::disabled(),
            route: crate::router::RouteScope::default(),
            cwd,
        }
    }

    /// Resolves a tool path argument against cwd and normalizes `.`/`..`
    /// lexically. `~` expands to the home directory.
    pub fn resolve(&self, raw: &str) -> PathBuf {
        let expanded = if raw == "~" {
            crate::settings::home_dir()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            crate::settings::home_dir().join(rest)
        } else {
            PathBuf::from(raw)
        };
        let joined = if expanded.is_absolute() {
            expanded
        } else {
            self.cwd.join(expanded)
        };
        normalize(&joined)
    }

    /// Path shown to the model and user: relative to cwd when inside it.
    pub fn display(&self, p: &Path) -> String {
        match p.strip_prefix(&self.cwd) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".into(),
            Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
            Err(_) => p.to_string_lossy().into_owned(),
        }
    }

    pub fn mark_read(&self, path: &Path, meta: &std::fs::Metadata) {
        if let Ok(mut m) = self.read_files.lock() {
            m.insert(path.to_path_buf(), stamp(meta));
        }
    }

    pub fn last_read(&self, path: &Path) -> Option<ReadStamp> {
        self.read_files
            .lock()
            .ok()
            .and_then(|m| m.get(path).copied())
    }
}

pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        if let Ok(explicit) = std::env::var("OHMYFAVE_SHELL")
            && Path::new(&explicit).exists()
        {
            return explicit;
        }
        for candidate in [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\msys64\usr\bin\bash.exe",
            r"C:\msys64\usr\bin\sh.exe",
        ] {
            if Path::new(candidate).exists() {
                return candidate.into();
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for bin in ["bash.exe", "sh.exe", "pwsh.exe", "powershell.exe"] {
                for dir in std::env::split_paths(&path_var) {
                    let cand = dir.join(bin);
                    if cand.is_file() {
                        return cand.to_string_lossy().into_owned();
                    }
                }
            }
        }
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".into())
    }
    #[cfg(not(windows))]
    {
        for s in ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"] {
            if Path::new(s).exists() {
                return s.into();
            }
        }
        "sh".into()
    }
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> String;
    fn parameters(&self) -> Value;
    fn kind(&self) -> ToolKind;
    /// Short label for UIs, for example `read src/main.rs:10-60`.
    fn summary(&self, args: &Value) -> String;
    /// What the call would change, shown when asking for approval (for
    /// example a unified diff). Must not modify anything.
    fn preview(&self, _args: &Value, _ctx: &ToolContext) -> Option<String> {
        None
    }
    /// Every absolute path this call reads or changes, for the permission
    /// gate. `None` means "use the `path` / `file_path` / `filePath`
    /// argument". Tools that touch several files (`apply_patch`) must list
    /// all of them, or the gate cannot check them.
    fn target_paths(&self, _args: &Value, _ctx: &ToolContext) -> Option<Vec<PathBuf>> {
        None
    }
    /// The remote URL a network tool will contact, for the permission gate.
    fn target_url(&self, _args: &Value) -> Option<String> {
        None
    }
    /// The command line an execute tool will run, for the shell risk
    /// classifier and command rules. `None` means "use the `command`
    /// argument" (bash).
    fn command_for_gate(&self, _args: &Value, _ctx: &ToolContext) -> Option<String> {
        None
    }
    /// Whether this call may run at the same time as the other
    /// parallel-safe calls in the same assistant message, given the
    /// caller's permission mode. Default: only read tools.
    fn parallel_safe(&self, _args: &Value, _mode: crate::permission::Mode) -> bool {
        matches!(self.kind(), ToolKind::Read)
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput>;
    /// Like `execute`, with access to the calling agent and its event and
    /// approval channels. Only tools that start subagents need this; the
    /// default calls `execute`.
    fn execute_scoped<'a>(
        &'a self,
        args: Value,
        scope: CallScope<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        self.execute(args, &scope.agent.ctx, scope.abort, scope.progress)
    }
}

/// The calling agent and run, passed to `Tool::execute_scoped`.
pub struct CallScope<'a> {
    pub agent: &'a crate::agent::Agent,
    pub call_id: &'a str,
    pub events: &'a tokio::sync::mpsc::UnboundedSender<crate::agent::AgentEvent>,
    pub approvals: &'a tokio::sync::mpsc::UnboundedSender<(String, crate::agent::ApprovalSender)>,
    pub abort: &'a AbortSignal,
    pub progress: Progress<'a>,
}

/// Streaming partial output (bash stdout) while a tool runs.
pub type Progress<'a> = &'a (dyn Fn(&str) + Send + Sync);

pub fn spec(t: &dyn Tool) -> ToolSpec {
    ToolSpec {
        name: t.name().into(),
        description: t.description(),
        parameters: t.parameters(),
    }
}

pub fn builtin_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(read::ReadTool),
        Arc::new(search::SearchTool),
        Arc::new(code::CodeTool),
        Arc::new(write::WriteTool),
        Arc::new(edit::EditTool),
        Arc::new(patch::ApplyPatchTool),
        Arc::new(undo::UndoTool),
        Arc::new(bash::BashTool),
        Arc::new(diagnostics::DiagnosticsTool),
        Arc::new(verify::VerifyTool),
        Arc::new(git::GitTool),
        Arc::new(jobs::JobsTool),
        Arc::new(grep::GrepTool),
        Arc::new(find::FindTool),
        Arc::new(ls::LsTool),
        Arc::new(web::WebFetchTool::default()),
        Arc::new(plan::PlanTool),
        Arc::new(crate::budget::RecallTool),
        Arc::new(todo::TodoTool),
    ]
}

// ---- argument helpers -------------------------------------------------------

pub fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    arg_str(args, key).ok_or_else(|| format!("missing required string argument '{key}'"))
}

pub fn arg_u64(args: &Value, key: &str) -> Option<u64> {
    let v = args.get(key)?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str()?.trim().parse().ok())
}

pub fn arg_bool(args: &Value, key: &str) -> Option<bool> {
    let v = args.get(key)?;
    v.as_bool().or_else(|| match v.as_str()? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

// ---- truncation ---------------------------------------------------------------

pub const MAX_OUTPUT_BYTES: usize = 50 * 1024;
pub const MAX_OUTPUT_LINES: usize = 2000;
pub const MAX_LINE_CHARS: usize = 2000;

/// Cuts a long line at a char boundary.
pub fn clip_line(line: &str, max: usize) -> String {
    if line.len() <= max {
        return line.to_string();
    }
    let mut end = max;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}… [line truncated, {} more bytes]",
        &line[..end],
        line.len() - end
    )
}

/// Keeps the first lines/bytes of `text`. Returns (kept, was_truncated).
pub fn truncate_head(text: &str, max_lines: usize, max_bytes: usize) -> (String, bool) {
    let mut out = String::new();
    for (n, line) in text.split_inclusive('\n').enumerate() {
        if n >= max_lines || out.len() + line.len() > max_bytes {
            return (out, true);
        }
        out.push_str(line);
    }
    (out, false)
}

/// Keeps the last lines/bytes of `text` (shell output: the end matters most).
pub fn truncate_tail(text: &str, max_lines: usize, max_bytes: usize) -> (String, bool) {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut bytes = 0;
    for line in lines.iter().rev() {
        if kept.len() >= max_lines || bytes + line.len() > max_bytes {
            break;
        }
        bytes += line.len();
        kept.push(line);
    }
    let truncated = kept.len() < lines.len();
    kept.reverse();
    (kept.concat(), truncated)
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    pub struct TempWs {
        pub root: PathBuf,
    }

    impl TempWs {
        pub fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "ohmyfave-tools-{label}-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self {
                root: strip_verbatim_prefix(std::fs::canonicalize(root).unwrap()),
            }
        }

        pub fn write(&self, rel: &str, content: &str) -> PathBuf {
            let p = self.root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
            p
        }

        pub fn ctx(&self) -> ToolContext {
            ToolContext::new(&self.root)
        }
    }

    impl Drop for TempWs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    pub async fn run(tool: &dyn Tool, args: Value, ctx: &ToolContext) -> ToolOutput {
        tool.execute(args, ctx, &AbortSignal::new(), &|_| {}).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_and_display_paths() {
        let ctx = ToolContext::new(std::env::temp_dir());
        let cwd = ctx.cwd.clone();
        assert_eq!(ctx.resolve("a/./b/../c.rs"), cwd.join("a/c.rs"));
        assert_eq!(ctx.display(&cwd.join("src/x.rs")), "src/x.rs");
        assert_eq!(ctx.display(&cwd), ".");
        #[cfg(unix)]
        assert_eq!(ctx.resolve("/etc/hosts"), PathBuf::from("/etc/hosts"));
        #[cfg(windows)]
        assert_eq!(
            ctx.resolve(r"C:\Windows\System32\drivers\etc\hosts"),
            PathBuf::from(r"C:\Windows\System32\drivers\etc\hosts")
        );
    }

    #[test]
    fn truncation_keeps_head_or_tail_and_reports_it() {
        let text: String = (0..10).map(|i| format!("l{i}\n")).collect();
        assert_eq!(truncate_head(&text, 3, 1000), ("l0\nl1\nl2\n".into(), true));
        assert_eq!(truncate_tail(&text, 2, 1000), ("l8\nl9\n".into(), true));
        assert!(!truncate_tail(&text, 100, 1000).1);
        assert!(clip_line(&"é".repeat(10), 5).starts_with("éé…"));
        assert_eq!(arg_u64(&serde_json::json!({"n": "12"}), "n"), Some(12));
    }
}
