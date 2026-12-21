use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use chrono::{Duration, Utc};
use clap::{Args, Parser, Subcommand, ValueEnum};
use harness_context::{
    FolderScanOptions, FolderStructureIndex, ScaffoldFolderDocsOptions, SkillRegistry,
    scaffold_missing_folder_guides, scaffold_skill_package,
};
use harness_core::{
    ApprovalId, ApprovalRecord, GitHubAdapter, HarnessError, PlanId, PlanRevision, ProjectId,
    Result, Role, RunId, RunStatus, SessionId, Sha256Digest, TicketId,
};
use harness_github::MockGitHubAdapter;
use harness_mcp::McpRegistry;
use harness_pi::PINNED_PI_VERSION;
use harness_policy::{CostEstimate, CustomRoleSpec, DefaultPolicyEngine, Redactor, RoleProfile};
use harness_store::{ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, DeterministicFixturePmGenerator, ExecutionMode,
    NativeWorkflowEngine, RunReport, RunReportParams, TemplateRegistry, WorkflowCatalog,
    approve_plan_revision, generate_validated_pm_payload, init_to_create_workspace,
    inspect_to_create, instantiate_plan_from_template, reconcile_after_crash, render_pm_artifacts,
    store_validated_draft_plan,
};
use harness_workspace::IsolationProbe;
use serde_json::{Value, json};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use crate::tui;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuntimeModeArg {
    Specialized,
    LegacyRpc,
}

impl RuntimeModeArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Specialized => "specialized",
            Self::LegacyRpc => "legacy-rpc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WorkflowsModeArg {
    Enabled,
    Disabled,
}

impl WorkflowsModeArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
        }
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AgentBackendArg {
    Pi,
    Native,
}

impl AgentBackendArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Native => "native",
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "ohmyfave",
    version,
    about = "OhMyFAVE — Local-first Rust control plane & interactive guarded TUI for Pi"
)]
struct Cli {
    /// Emit structured JSON logs to stderr
    #[arg(long, global = true)]
    json_logs: bool,

    /// Emit machine-readable JSON on stdout
    #[arg(long, global = true)]
    json: bool,

    /// Harness durable state directory
    #[arg(long, global = true, default_value = ".harness-state")]
    state_dir: PathBuf,

    /// Target project ID
    #[arg(long, global = true, default_value = "proj-local")]
    project: String,

    /// Pi runtime bridge integration mode (rollback option preserves full security policy)
    #[arg(long, global = true, value_enum)]
    runtime_mode: Option<RuntimeModeArg>,

    /// Bundled native workflow command registration mode (`disabled` cleanly opts out while keeping policy)
    #[arg(long, global = true, value_enum)]
    workflows_mode: Option<WorkflowsModeArg>,

    /// Interactive agent runtime backend (defaults to `native` `ohmyfave-agent`; pass `pi` or set `OHMYFAVE_AGENT_BACKEND=pi` for guarded Pi)
    #[arg(long, global = true, value_enum)]
    agent_backend: Option<AgentBackendArg>,

    #[command(subcommand)]
    command: Option<Commands>,
}

impl Cli {
    fn effective_runtime_mode(&self) -> RuntimeModeArg {
        if let Some(m) = self.runtime_mode {
            return m;
        }
        match std::env::var("OHMYFAVE_RUNTIME_MODE").ok().as_deref() {
            Some("legacy-rpc" | "legacy_rpc") => RuntimeModeArg::LegacyRpc,
            _ => RuntimeModeArg::Specialized,
        }
    }

    fn effective_workflows_mode(&self) -> WorkflowsModeArg {
        if let Some(m) = self.workflows_mode {
            return m;
        }
        match std::env::var("OHMYFAVE_WORKFLOWS_MODE").ok().as_deref() {
            Some("disabled" | "off" | "false" | "0") => WorkflowsModeArg::Disabled,
            _ => WorkflowsModeArg::Enabled,
        }
    }

    fn effective_agent_backend(&self) -> AgentBackendArg {
        if let Some(b) = self.agent_backend {
            return b;
        }
        match std::env::var("OHMYFAVE_AGENT_BACKEND").ok().as_deref() {
            Some("pi" | "guarded-pi") => AgentBackendArg::Pi,
            _ => AgentBackendArg::Native,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print build, Pi pinned runtime version, and workspace component versions
    Version,
    /// Initialize `to-create/` workspace and durable SQLite state
    Init {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Verify Git, pinned Pi CLI, host/container isolation, SQLite store, and credential booleans
    Doctor {
        #[arg(long, default_value = "skills")]
        skills_dir: PathBuf,
    },
    /// Inspect role capability profiles
    Roles {
        #[command(subcommand)]
        sub: RolesCmd,
    },
    /// Inspect vetted MCP servers and role-scoped tools
    Mcp {
        #[command(subcommand)]
        sub: McpCmd,
    },
    /// Inspect vetted SKILL.md catalogs
    Skills {
        #[command(subcommand)]
        sub: SkillsCmd,
    },
    /// Generate PM plan from `to-create/`, review drafts, or approve immutable revisions
    Plan(PlanArgs),
    /// Preview or apply GitHub Issues & Projects v2 synchronization
    Github {
        #[command(subcommand)]
        sub: GithubCmd,
    },
    /// Execute a role workflow or standalone specialist task
    Run {
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        interactive: bool,
        #[arg(long)]
        ticket: Option<String>,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        offline_demo: bool,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Query, resume, or cancel durable workflow runs
    Runs {
        #[command(subcommand)]
        sub: RunsCmd,
    },
    /// Inspect and record explicit external approvals
    Approvals {
        #[command(subcommand)]
        sub: ApprovalsCmd,
    },
    /// Render a redacted run report in JSON or Markdown
    Report {
        run_id: String,
        #[arg(long, value_enum, default_value_t = ReportFormat::Md)]
        format: ReportFormat,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Launch the interactive OhMyFAVE TUI (also default when run on a TTY with no subcommand)
    Tui {
        #[arg(long)]
        smoke_render: bool,
        #[arg(long)]
        role: Option<String>,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Directly launch an interactive agent session for a specific role (`pi` or `native`)
    Launch {
        #[arg(long)]
        role: String,
        #[arg(long, value_enum)]
        backend: Option<AgentBackendArg>,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// List, inspect, or instantiate validated workflow DAG templates
    Templates {
        #[command(subcommand)]
        sub: TemplatesCmd,
    },
    /// Discover, inspect, run, approve, resume, or cancel bundled Pi workflows
    Workflows {
        #[command(subcommand)]
        sub: WorkflowsCmd,
    },
    /// Connect an LLM provider (API key, OAuth device/PKCE, public free tier, or CLI import)
    Login {
        /// Provider id or alias (e.g. anthropic, openai, openai-codex, gemini, opencode, commandcode, copilot)
        provider: Option<String>,
        /// API key value (prefer --api-key-stdin or interactive prompt to avoid shell history)
        #[arg(long)]
        api_key: Option<String>,
        /// Read API key from stdin (recommended for scripts/CI)
        #[arg(long)]
        api_key_stdin: bool,
        /// Start OAuth flow (Device Flow for github-copilot, PKCE for openai-codex)
        #[arg(long)]
        oauth: bool,
        /// Use public free tier (supported by opencode)
        #[arg(long)]
        public: bool,
        /// Import credentials from local CLIs (Pi, OpenCode, Command Code, Codex, Copilot)
        #[arg(long)]
        import: bool,
        /// Run a connectivity check immediately after saving
        #[arg(long)]
        test: bool,
        /// Override agent config directory (default: $OHMYFAVE_AGENT_DIR or ~/.ohmyfave/agent)
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
    /// Disconnect a saved LLM provider from auth.json
    Logout {
        /// Provider id or alias to disconnect
        provider: Option<String>,
        /// Clear all saved provider credentials from auth.json
        #[arg(long)]
        all: bool,
        /// Override agent config directory
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
    /// List, inspect, test, add custom, or import LLM provider connections
    Providers {
        #[command(subcommand)]
        sub: ProvidersCmd,
    },
    /// Inspect, audit, or scaffold agent-navigable per-folder `.md` structure guides
    Structure {
        #[command(subcommand)]
        sub: StructureCmd,
    },
}

#[derive(Debug, Subcommand)]
enum StructureCmd {
    /// Emit a compact, token-budgeted folder navigation map
    Map {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value_t = 4)]
        max_depth: usize,
        #[arg(long, default_value_t = 600)]
        max_tokens: usize,
        #[arg(long)]
        role: Option<String>,
    },
    /// Audit folders for missing, empty, or oversized `.md` guides and broken links
    Audit {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value_t = 6)]
        max_depth: usize,
        /// Exit non-zero if any folder lacks a `.md` guide, has an empty guide, or broken relative link
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        role: Option<String>,
    },
    /// Preview or create concise `README.md` guides for folders missing one (never overwrites)
    Scaffold {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value_t = 4)]
        max_depth: usize,
        #[arg(long)]
        role: Option<String>,
        /// Write planned README.md files to disk (defaults to dry-run preview)
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ProvidersCmd {
    /// List all built-in and custom providers with connection status
    List {
        /// Show only connected providers
        #[arg(long)]
        connected: bool,
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
    /// Alias for `list`
    Status {
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
    /// Test connectivity against `/models` for one or all connected providers
    Test {
        provider: Option<String>,
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
    /// Add or update a custom OpenAI- or Anthropic-compatible provider in models.json
    Add {
        /// Short provider id (e.g. my-proxy)
        name: String,
        /// Base URL (e.g. https://proxy.example.com/v1 or http://127.0.0.1:8080/v1)
        #[arg(long)]
        base_url: String,
        /// API style: openai-completions or anthropic-messages
        #[arg(long, default_value = "openai-completions")]
        api: String,
        /// Default model id served by this provider
        #[arg(long)]
        model: Option<String>,
        /// Optional environment variable holding the API key
        #[arg(long)]
        api_key_env: Option<String>,
        /// Optional API key to save into auth.json
        #[arg(long)]
        api_key: Option<String>,
        /// Read optional API key from stdin
        #[arg(long)]
        api_key_stdin: bool,
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
    /// Import credentials from local CLIs (Pi, OpenCode, Command Code, Codex, Copilot)
    Import {
        provider: Option<String>,
        #[arg(long)]
        agent_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum WorkflowsCmd {
    /// List all bundled native engineering workflows and aliases
    List {
        #[arg(long)]
        role: Option<String>,
    },
    /// Inspect full specification, stages, approvals, and artifacts for a workflow command
    Inspect { name: String },
    /// Execute a bundled native workflow command through the Rust control plane
    Run {
        command: String,
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Check status of latest or specific native workflow run
    Status {
        run_id: Option<String>,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Record explicit operator approval for a workflow run in waiting_approval state
    Approve {
        run_id: String,
        #[arg(long)]
        role: Option<String>,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Resume an interrupted or paused workflow run after workspace revision check
    Resume {
        run_id: String,
        #[arg(long)]
        role: Option<String>,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Cancel a workflow run cleanly
    Cancel {
        run_id: String,
        #[arg(long, default_value = "cancelled by operator CLI")]
        reason: String,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum TemplatesCmd {
    List,
    Inspect {
        id: String,
    },
    Instantiate {
        id: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "plan-template")]
        plan_id: String,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ReportFormat {
    Json,
    Md,
}

#[derive(Debug, Subcommand)]
enum RolesCmd {
    List,
    Inspect { role: String },
    Validate { file: PathBuf },
}

#[derive(Debug, Subcommand)]
enum McpCmd {
    List {
        #[arg(long)]
        role: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum SkillsCmd {
    List {
        #[arg(long)]
        role: Option<String>,
        #[arg(long, default_value = "skills")]
        skills_dir: PathBuf,
    },
    Scaffold {
        name: String,
        #[arg(long, default_value = "back-end")]
        role: String,
        #[arg(long, default_value = "Custom scoped role skill package.")]
        description: String,
        #[arg(long, default_value = "skills")]
        out: PathBuf,
    },
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct PlanArgs {
    #[command(subcommand)]
    sub: Option<PlanCmd>,

    #[arg(long, default_value = ".")]
    dir: PathBuf,

    #[arg(long, default_value = "plan-main")]
    plan_id: String,

    #[arg(long)]
    offline_mock: bool,
}

#[derive(Debug, Subcommand)]
enum PlanCmd {
    Review {
        plan_id: String,
        #[arg(long, default_value_t = 1)]
        revision: u32,
    },
    Approve {
        plan_id: String,
        #[arg(long, default_value_t = 1)]
        revision: u32,
        #[arg(long)]
        digest: String,
        /// Explicit non-interactive operator confirmation
        #[arg(long)]
        confirm_operator: bool,
    },
}

#[derive(Debug, Subcommand)]
enum GithubCmd {
    Sync {
        plan_id: String,
        #[arg(long, default_value_t = 1)]
        revision: u32,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        approval_id: Option<String>,
        #[arg(long)]
        mock: bool,
    },
}

#[derive(Debug, Subcommand)]
enum RunsCmd {
    Status {
        run_id: String,
    },
    Resume {
        run_id: String,
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    Cancel {
        run_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum ApprovalsCmd {
    List,
    Approve {
        #[arg(long)]
        id: String,
        #[arg(long)]
        operation: String,
        #[arg(long)]
        plan_id: String,
        #[arg(long, default_value_t = 1)]
        revision: u32,
        #[arg(long)]
        digest: String,
        #[arg(long, default_value = "operator-cli")]
        scope: String,
        #[arg(long)]
        confirm_operator: bool,
    },
}

fn init_tracing(json_logs: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    if json_logs {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .json()
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .try_init();
    }
}

fn exit_code_for_error(err: &HarnessError) -> ExitCode {
    match err {
        HarnessError::Validation(_) => ExitCode::from(2),
        HarnessError::PolicyDenied(_)
        | HarnessError::ApprovalRequired(_)
        | HarnessError::StateConflict(_) => ExitCode::from(3),
        HarnessError::IsolationUnavailable(_)
        | HarnessError::NotFound(_)
        | HarnessError::Runtime(_)
        | HarnessError::Io(_) => ExitCode::from(4),
    }
}

fn emit_output(json_mode: bool, value: &Value, human_text: &str) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
    } else {
        println!("{human_text}");
    }
}

fn emit_error(json_mode: bool, err: &HarnessError) -> ExitCode {
    let code = exit_code_for_error(err);
    let redactor = Redactor::new();
    let msg = redactor.redact_str(&err.to_string());
    if json_mode {
        println!("{}", json!({ "ok": false, "error": msg }));
    } else {
        eprintln!("error: {msg}");
    }
    code
}

fn open_store(cli: &Cli) -> Result<(SqliteStore, ProjectId)> {
    let store = SqliteStore::open(&cli.state_dir)?;
    let proj = ProjectId::new(&cli.project)?;
    Ok((store, proj))
}

fn ensure_project(store: &SqliteStore, proj: &ProjectId, dir: &Path) -> Result<()> {
    let abs = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    store.create_or_get_project(&ProjectRecord {
        id: proj.clone(),
        name: proj.as_str().to_string(),
        repo_path: abs.to_string_lossy().into_owned(),
        created_at: Utc::now(),
    })
}

fn detect_pi_version() -> (bool, String) {
    let candidates: &[&str] = if cfg!(windows) {
        &["pi.cmd", "pi"]
    } else {
        &["pi"]
    };
    for prog in candidates {
        if let Ok(out) = Command::new(prog).arg("--version").output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (text.contains(PINNED_PI_VERSION), text);
        }
    }
    (false, "not found on PATH".into())
}

fn detect_git_version() -> (bool, String) {
    match Command::new("git").arg("--version").output() {
        Ok(out) if out.status.success() => (
            true,
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ),
        Ok(out) => (
            false,
            format!("git error: {}", String::from_utf8_lossy(&out.stderr).trim()),
        ),
        Err(e) => (false, format!("git unavailable: {e}")),
    }
}

fn select_role(role_arg: Option<&str>, interactive: bool) -> Result<Role> {
    if let Some(raw) = role_arg {
        return raw.parse::<Role>();
    }
    if interactive {
        if !io::stdin().is_terminal() {
            return Err(HarnessError::Validation(
                "--interactive role selection requires a TTY; pass --role <role> instead".into(),
            ));
        }
        let roles = Role::ALL;
        println!("Select a harness role:");
        for (i, r) in roles.iter().enumerate() {
            println!("  {}) {}", i + 1, r);
        }
        print!("Choice [1-{}]: ", roles.len());
        let _ = io::stdout().flush();
        let mut line = String::new();
        io::stdin()
            .read_line(&mut line)
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        let trimmed = line.trim();
        if let Ok(idx) = trimmed.parse::<usize>()
            && (1..=roles.len()).contains(&idx)
        {
            return Ok(roles[idx - 1]);
        }
        return trimmed.parse::<Role>();
    }
    Err(HarnessError::Validation(
        "specify --role <project-manager|back-end|front-end|testing|god-mode> or --interactive"
            .into(),
    ))
}

fn run_cli(cli: &Cli) -> Result<()> {
    match &cli.command {
        None => {
            if !cli.json && io::stdin().is_terminal() && io::stdout().is_terminal() {
                tui::run_tui_with_backend(
                    &cli.project,
                    Path::new("."),
                    &cli.state_dir,
                    None,
                    cli.effective_runtime_mode().as_str(),
                    cli.effective_workflows_mode().is_enabled(),
                    cli.effective_agent_backend().as_str(),
                )
            } else {
                use clap::CommandFactory;
                let mut cmd = Cli::command();
                let _ = cmd.print_help();
                println!();
                Ok(())
            }
        }
        Some(Commands::Tui {
            smoke_render,
            role,
            dir,
        }) => {
            let parsed_role = role.as_deref().map(str::parse::<Role>).transpose()?;
            let mode_str = cli.effective_runtime_mode().as_str();
            let wf_enabled = cli.effective_workflows_mode().is_enabled();
            let backend_str = cli.effective_agent_backend().as_str();
            if *smoke_render {
                tui::run_smoke_render_with_backend(
                    &cli.project,
                    dir,
                    &cli.state_dir,
                    parsed_role,
                    mode_str,
                    wf_enabled,
                    backend_str,
                )
            } else {
                tui::run_tui_with_backend(
                    &cli.project,
                    dir,
                    &cli.state_dir,
                    parsed_role,
                    mode_str,
                    wf_enabled,
                    backend_str,
                )
            }
        }
        Some(Commands::Launch { role, backend, dir }) => {
            let parsed_role = role.parse::<Role>()?;
            let mode_str = cli.effective_runtime_mode().as_str();
            let wf_enabled = cli.effective_workflows_mode().is_enabled();
            let backend_str = backend
                .unwrap_or_else(|| cli.effective_agent_backend())
                .as_str();
            let summary = tui::launch_role_interactive(
                &cli.project,
                dir,
                &cli.state_dir,
                parsed_role,
                mode_str,
                wf_enabled,
                backend_str,
            )?;
            let val = json!({
                "role": parsed_role.as_str(),
                "backend": backend_str,
                "summary": summary,
            });
            emit_output(cli.json, &val, &summary);
            Ok(())
        }
        Some(Commands::Version) => {
            let mode_str = cli.effective_runtime_mode().as_str();
            let wf_mode = cli.effective_workflows_mode();
            let backend_str = cli.effective_agent_backend().as_str();
            let val = json!({
                "name": "OhMyFAVE",
                "harness": env!("CARGO_PKG_VERSION"),
                "pinned_pi_version": PINNED_PI_VERSION,
                "runtime_mode": mode_str,
                "workflows_mode": wf_mode.as_str(),
                "agent_backend": backend_str,
                "schema_version": 1,
            });
            emit_output(
                cli.json,
                &val,
                &format!(
                    "OhMyFAVE {} (pinned Pi {}, mode={}, workflows={}, backend={})",
                    env!("CARGO_PKG_VERSION"),
                    PINNED_PI_VERSION,
                    mode_str,
                    wf_mode.as_str(),
                    backend_str
                ),
            );
            Ok(())
        }
        Some(Commands::Init { dir }) => {
            let created = init_to_create_workspace(dir)?;
            let (store, proj) = open_store(cli)?;
            ensure_project(&store, &proj, dir)?;
            let val = json!({
                "ok": true,
                "project_id": proj,
                "workspace": dir.display().to_string(),
                "to_create": created.display().to_string(),
                "state_dir": cli.state_dir.display().to_string(),
            });
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Initialized workspace '{}' (project '{}', state '{}')",
                    dir.display(),
                    proj,
                    cli.state_dir.display()
                ),
            );
            Ok(())
        }
        Some(Commands::Doctor { skills_dir }) => {
            let (git_ok, git_detail) = detect_git_version();
            let (pi_ok, pi_detail) = detect_pi_version();
            let (native_agent_ok, native_agent_detail) = tui::detect_native_agent_version();
            let isolation = IsolationProbe::probe();
            let profiles = RoleProfile::load_embedded_defaults()?;
            let mcp = McpRegistry::load_embedded_defaults()?;
            let skills_count = if skills_dir.exists() {
                SkillRegistry::load_from_dir(skills_dir)?.len()
            } else {
                0
            };
            let store_ok = SqliteStore::open(&cli.state_dir).is_ok();
            let github_token_present = std::env::var_os("GITHUB_TOKEN").is_some();
            let agent_dir = harness_agent::settings::agent_dir();
            let model_reg = harness_agent::model::ModelRegistry::load(&agent_dir)
                .unwrap_or_else(|_| harness_agent::model::ModelRegistry::default());
            let all_statuses = harness_agent::auth::provider_statuses(&model_reg, &agent_dir);
            let connected_providers: Vec<String> = all_statuses
                .iter()
                .filter(|s| {
                    s.connected && !matches!(s.source, harness_agent::auth::AuthSource::LocalNoAuth)
                })
                .map(|s| s.provider.clone())
                .collect();
            let providers_total = all_statuses.len();
            let llm_creds_present = !connected_providers.is_empty();

            let mode_str = cli.effective_runtime_mode().as_str();
            let wf_mode = cli.effective_workflows_mode();
            let backend_str = cli.effective_agent_backend().as_str();
            let workflow_count = if wf_mode.is_enabled() {
                WorkflowCatalog::load_embedded_defaults()
                    .map(|c| c.entries().len())
                    .unwrap_or(0)
            } else {
                0
            };
            let val = json!({
                "git": { "ok": git_ok, "detail": git_detail },
                "pi": { "pinned": PINNED_PI_VERSION, "matches_pinned": pi_ok, "detail": pi_detail },
                "native_agent": { "ok": native_agent_ok, "detail": native_agent_detail },
                "agent_backend": backend_str,
                "runtime_mode": mode_str,
                "workflows_mode": wf_mode.as_str(),
                "workflow_count": workflow_count,
                "isolation": { "kind": format!("{:?}", isolation.kind), "verified": isolation.verified, "detail": isolation.detail },
                "store_ok": store_ok,
                "roles_loaded": profiles.len(),
                "mcp_servers": mcp.list_servers().len(),
                "skills_loaded": skills_count,
                "providers_connected": connected_providers,
                "providers_total": providers_total,
                "credentials_present": {
                    "github_token": github_token_present,
                    "llm_api_key": llm_creds_present,
                },
                "live_network_mode": if github_token_present && llm_creds_present { "available" } else { "offline-mock-only" },
            });
            let prov_display = if connected_providers.is_empty() {
                "none (run `ohmyfave login`)".to_string()
            } else {
                connected_providers.join(", ")
            };
            let human = format!(
                "Doctor Report:\n- Git: {git_detail} (ok={git_ok})\n- Pi (pinned {PINNED_PI_VERSION}): {pi_detail} (ok={pi_ok}) | mode={mode_str} | workflows={} ({workflow_count})\n- Native Agent (ohmyfave-agent): {native_agent_detail} (ok={native_agent_ok}) | active_backend={backend_str}\n- Isolation: {:?} (verified={})\n- SQLite Store: ok={store_ok}\n- Roles: {}, MCP servers: {}, Skills: {skills_count}\n- Providers connected: {}/{} [{prov_display}]\n- Credentials present (values hidden): github_token={github_token_present}, llm_api_key={llm_creds_present}",
                wf_mode.as_str(),
                isolation.kind,
                isolation.verified,
                profiles.len(),
                mcp.list_servers().len(),
                connected_providers.len(),
                providers_total,
            );
            emit_output(cli.json, &val, &human);
            Ok(())
        }
        Some(Commands::Roles { sub }) => {
            let profiles = RoleProfile::load_embedded_defaults()?;
            match sub {
                RolesCmd::List => {
                    let list: Vec<&RoleProfile> = profiles.values().collect();
                    let val = serde_json::to_value(&list)
                        .map_err(|e| HarnessError::Validation(e.to_string()))?;
                    let mut human = String::from("Available Roles:\n");
                    for p in list {
                        human.push_str(&format!("- {}: {}\n", p.role, p.description));
                    }
                    emit_output(cli.json, &val, human.trim_end());
                }
                RolesCmd::Inspect { role } => {
                    let parsed: Role = role.parse()?;
                    let profile = profiles.get(&parsed).ok_or_else(|| {
                        HarnessError::NotFound(format!("role profile missing: {parsed}"))
                    })?;
                    let val = serde_json::to_value(profile)
                        .map_err(|e| HarnessError::Validation(e.to_string()))?;
                    let human = serde_json::to_string_pretty(profile).unwrap_or_default();
                    emit_output(cli.json, &val, &human);
                }
                RolesCmd::Validate { file } => {
                    let raw = std::fs::read_to_string(file)
                        .map_err(|e| HarnessError::Io(format!("read custom role: {e}")))?;
                    let spec = CustomRoleSpec::from_toml_str(&raw)?;
                    let compiled = spec.validate_and_compile()?;
                    let val = json!({
                        "ok": true,
                        "name": spec.name,
                        "inherits_from": spec.inherits_from,
                        "policy_tests": spec.policy_tests.len(),
                        "compiled_role": compiled,
                    });
                    emit_output(
                        cli.json,
                        &val,
                        &format!(
                            "Validated custom role '{}' (inherits {}, {} policy tests passed)",
                            spec.name,
                            spec.inherits_from,
                            spec.policy_tests.len()
                        ),
                    );
                }
            }
            Ok(())
        }
        Some(Commands::Mcp { sub }) => {
            let McpCmd::List { role } = sub;
            let filter_role: Option<Role> = role.as_deref().map(str::parse).transpose()?;
            let reg = McpRegistry::load_embedded_defaults()?;
            let tools: Vec<Value> = reg
                .all_tools()
                .into_iter()
                .filter(|t| filter_role.is_none_or(|r| t.allowed_roles.contains(&r)))
                .map(|t| {
                    json!({
                        "server_id": t.server_id,
                        "tool": t.tool.name,
                        "capability": t.required_capability,
                        "roles": t.allowed_roles,
                        "schema_hash": t.schema_hash,
                    })
                })
                .collect();
            let val = json!({ "tools": tools });
            let human = format!(
                "Approved MCP tools ({}):\n{}",
                tools.len(),
                serde_json::to_string_pretty(&tools).unwrap_or_default()
            );
            emit_output(cli.json, &val, &human);
            Ok(())
        }
        Some(Commands::Skills { sub }) => match sub {
            SkillsCmd::List { role, skills_dir } => {
                let filter_role: Option<Role> = role.as_deref().map(str::parse).transpose()?;
                let reg = SkillRegistry::load_from_dir(skills_dir)?;
                let summaries: Vec<_> = reg
                    .all_summaries()
                    .into_iter()
                    .filter(|s| filter_role.is_none_or(|r| s.compatible_roles.contains(&r)))
                    .collect();
                let val = serde_json::to_value(&summaries)
                    .map_err(|e| HarnessError::Validation(e.to_string()))?;
                let mut human = format!("Vetted skills ({}):\n", summaries.len());
                for s in &summaries {
                    human.push_str(&format!(
                        "- {} v{} (~{} tokens): {}\n",
                        s.name, s.version, s.estimated_tokens, s.description
                    ));
                }
                emit_output(cli.json, &val, human.trim_end());
                Ok(())
            }
            SkillsCmd::Scaffold {
                name,
                role,
                description,
                out,
            } => {
                let parsed_role: Role = role.parse()?;
                let res = scaffold_skill_package(
                    out,
                    name,
                    std::collections::BTreeSet::from([parsed_role]),
                    description,
                    std::collections::BTreeSet::new(),
                )?;
                let val = json!({
                    "ok": true,
                    "name": name,
                    "skill_dir": res.skill_dir,
                    "sha256": res.sha256,
                });
                emit_output(
                    cli.json,
                    &val,
                    &format!(
                        "Scaffolded verified skill '{}' at {} (sha256 {})",
                        name,
                        res.skill_dir.display(),
                        res.sha256
                    ),
                );
                Ok(())
            }
        },
        Some(Commands::Plan(args)) => handle_plan_cmd(cli, args),
        Some(Commands::Templates { sub }) => {
            let reg = TemplateRegistry::load_embedded_defaults()?;
            match sub {
                TemplatesCmd::List => {
                    let list: Vec<_> = reg.list();
                    let val = serde_json::to_value(&list)
                        .map_err(|e| HarnessError::Validation(e.to_string()))?;
                    let mut human = String::from("Workflow Templates:\n");
                    for t in &list {
                        human.push_str(&format!(
                            "- {} ({}): {} stages, max_concurrency={}\n",
                            t.id,
                            t.name,
                            t.stages.len(),
                            t.max_concurrency
                        ));
                    }
                    emit_output(cli.json, &val, human.trim_end());
                }
                TemplatesCmd::Inspect { id } => {
                    let tpl = reg.get(id)?;
                    let val = serde_json::to_value(tpl)
                        .map_err(|e| HarnessError::Validation(e.to_string()))?;
                    let human = serde_json::to_string_pretty(tpl).unwrap_or_default();
                    emit_output(cli.json, &val, &human);
                }
                TemplatesCmd::Instantiate {
                    id,
                    title,
                    plan_id,
                    dir,
                } => {
                    let tpl = reg.get(id)?;
                    let (store, proj) = open_store(cli)?;
                    ensure_project(&store, &proj, dir)?;
                    let pid = PlanId::new(plan_id)?;
                    let policy = DefaultPolicyEngine::with_defaults()?;
                    let plan = instantiate_plan_from_template(tpl, &proj, &pid, title, &policy)?;
                    store_validated_draft_plan(&store, &policy, &plan)?;
                    let val = json!({
                        "ok": true,
                        "template": tpl.id,
                        "plan_id": plan.plan_id,
                        "digest": plan.digest,
                        "tickets": plan.tickets.len(),
                    });
                    emit_output(
                        cli.json,
                        &val,
                        &format!(
                            "Instantiated template '{}' -> draft plan '{}' (digest {}, {} tickets)",
                            tpl.id,
                            plan.plan_id,
                            plan.digest,
                            plan.tickets.len()
                        ),
                    );
                }
            }
            Ok(())
        }
        Some(Commands::Github { sub }) => handle_github_cmd(cli, sub),
        Some(Commands::Run {
            role,
            interactive,
            ticket,
            plan,
            offline_demo,
            dir,
        }) => handle_run_cmd(
            cli,
            role.as_deref(),
            *interactive,
            ticket.as_deref(),
            plan.as_deref(),
            *offline_demo,
            dir,
        ),
        Some(Commands::Runs { sub }) => handle_runs_cmd(cli, sub),
        Some(Commands::Approvals { sub }) => handle_approvals_cmd(cli, sub),
        Some(Commands::Report {
            run_id,
            format,
            out,
        }) => handle_report_cmd(cli, run_id, *format, out.as_deref()),
        Some(Commands::Workflows { sub }) => handle_workflows_cmd(cli, sub),
        Some(Commands::Login {
            provider,
            api_key,
            api_key_stdin,
            oauth,
            public,
            import,
            test,
            agent_dir,
        }) => handle_login_cmd(
            cli,
            provider.as_deref(),
            api_key.as_deref(),
            *api_key_stdin,
            *oauth,
            *public,
            *import,
            *test,
            agent_dir.as_deref(),
        ),
        Some(Commands::Logout {
            provider,
            all,
            agent_dir,
        }) => handle_logout_cmd(cli, provider.as_deref(), *all, agent_dir.as_deref()),
        Some(Commands::Providers { sub }) => handle_providers_cmd(cli, sub),
        Some(Commands::Structure { sub }) => handle_structure_cmd(cli, sub),
    }
}

fn handle_workflows_cmd(cli: &Cli, sub: &WorkflowsCmd) -> Result<()> {
    let wf_mode = cli.effective_workflows_mode();
    if !wf_mode.is_enabled() && !matches!(sub, WorkflowsCmd::Status { .. }) {
        return Err(HarnessError::PolicyDenied(
            "native workflows are disabled (--workflows-mode disabled / OHMYFAVE_WORKFLOWS_MODE=disabled)".into(),
        ));
    }
    let catalog = WorkflowCatalog::load_embedded_defaults()?;
    match sub {
        WorkflowsCmd::List { role } => {
            let role_filter = role.as_deref().map(str::parse::<Role>).transpose()?;
            let all_entries = catalog.entries();
            let entries: Vec<_> = all_entries
                .iter()
                .filter(|e| {
                    role_filter
                        .map(|r| e.definition.eligible_roles.contains(&r))
                        .unwrap_or(true)
                })
                .collect();
            let val = json!({
                "workflows_mode": wf_mode.as_str(),
                "count": entries.len(),
                "workflows": entries.iter().map(|e| json!({
                    "id": e.definition.id,
                    "wf_id": e.definition.wf_id,
                    "command": e.resolved_command,
                    "aliases": e.definition.aliases,
                    "category": e.definition.category,
                    "priority": format!("{:?}", e.definition.priority),
                    "eligible_roles": e.definition.eligible_roles,
                    "mutation_class": e.definition.mutation_class,
                    "summary": e.definition.summary,
                })).collect::<Vec<_>>(),
            });
            let mut human = format!("Bundled Native Workflows ({}):\n", entries.len());
            for e in entries {
                human.push_str(&format!(
                    "- /{} [{} | {:?} | {:?}] — {}\n",
                    e.resolved_command,
                    e.definition.wf_id,
                    e.definition.priority,
                    e.definition.mutation_class,
                    e.definition.summary
                ));
            }
            emit_output(cli.json, &val, human.trim_end());
        }
        WorkflowsCmd::Inspect { name } => {
            let entry = catalog.resolve_invocation(name)?;
            let val =
                serde_json::to_value(entry).map_err(|e| HarnessError::Validation(e.to_string()))?;
            let human = serde_json::to_string_pretty(&val).unwrap_or_default();
            emit_output(cli.json, &val, &human);
        }
        WorkflowsCmd::Run {
            command,
            args,
            role,
            dir,
            request_id,
        } => {
            let entry = catalog.resolve_invocation(command)?;
            let effective_role = if let Some(r) = role.as_deref() {
                r.parse::<Role>()?
            } else {
                entry
                    .definition
                    .eligible_roles
                    .first()
                    .copied()
                    .unwrap_or(Role::GodMode)
            };
            let proj = ProjectId::new(&cli.project)?;
            let engine = NativeWorkflowEngine::new(proj, dir, &cli.state_dir, effective_role)?;
            let req_id = request_id.clone().unwrap_or_else(|| {
                format!("req-cli-{}", &Uuid::new_v4().simple().to_string()[..8])
            });
            let joined_args = args.join(" ");
            let rec = engine.request_run(command, &joined_args, &req_id)?;
            let val =
                serde_json::to_value(&rec).map_err(|e| HarnessError::Validation(e.to_string()))?;
            let human = format!(
                "{} /{} [{:?}|{:?}] (role={}, artifacts={})\n{}",
                rec.run_id,
                rec.resolved_command,
                rec.state,
                rec.verdict,
                rec.effective_role,
                rec.artifact_paths.len(),
                rec.summary
            );
            emit_output(cli.json, &val, &human);
        }
        WorkflowsCmd::Status { run_id, dir } => {
            let proj = ProjectId::new(&cli.project)?;
            let engine = NativeWorkflowEngine::new(proj, dir, &cli.state_dir, Role::GodMode)?;
            if let Some(id) = run_id {
                let rec = engine.get_run(id)?;
                let events = engine.read_events(id).unwrap_or_default();
                let val = json!({ "run": rec, "events": events });
                let human = format!(
                    "{} /{} [{:?}|{:?}] (artifacts={}) — {}",
                    rec.run_id,
                    rec.resolved_command,
                    rec.state,
                    rec.verdict,
                    rec.artifact_paths.len(),
                    rec.summary
                );
                emit_output(cli.json, &val, &human);
            } else {
                let runs = engine.list_runs()?;
                let val = json!({ "count": runs.len(), "runs": runs });
                let mut human = format!("Native Workflow Runs ({}):\n", runs.len());
                for r in &runs {
                    human.push_str(&format!(
                        "- {} /{} [{:?}] — {}\n",
                        r.run_id, r.resolved_command, r.state, r.summary
                    ));
                }
                emit_output(cli.json, &val, human.trim_end());
            }
        }
        WorkflowsCmd::Approve { run_id, role, dir } => {
            let proj = ProjectId::new(&cli.project)?;
            let effective_role = role
                .as_deref()
                .map(str::parse::<Role>)
                .transpose()?
                .unwrap_or(Role::GodMode);
            let engine = NativeWorkflowEngine::new(proj, dir, &cli.state_dir, effective_role)?;
            let rec = engine.approve_run(run_id)?;
            let val =
                serde_json::to_value(&rec).map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!("Approved {} [{:?}]: {}", rec.run_id, rec.state, rec.summary),
            );
        }
        WorkflowsCmd::Resume { run_id, role, dir } => {
            let proj = ProjectId::new(&cli.project)?;
            let effective_role = role
                .as_deref()
                .map(str::parse::<Role>)
                .transpose()?
                .unwrap_or(Role::GodMode);
            let engine = NativeWorkflowEngine::new(proj, dir, &cli.state_dir, effective_role)?;
            let rec = engine.resume_run(run_id)?;
            let val =
                serde_json::to_value(&rec).map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!("Resumed {} [{:?}]: {}", rec.run_id, rec.state, rec.summary),
            );
        }
        WorkflowsCmd::Cancel {
            run_id,
            reason,
            dir,
        } => {
            let proj = ProjectId::new(&cli.project)?;
            let engine = NativeWorkflowEngine::new(proj, dir, &cli.state_dir, Role::GodMode)?;
            let rec = engine.cancel_run(run_id, reason)?;
            let val =
                serde_json::to_value(&rec).map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Cancelled {} [{:?}]: {}",
                    rec.run_id, rec.state, rec.summary
                ),
            );
        }
    }
    Ok(())
}

fn handle_plan_cmd(cli: &Cli, args: &PlanArgs) -> Result<()> {
    let (store, proj) = open_store(cli)?;
    let policy = DefaultPolicyEngine::with_defaults()?;

    match &args.sub {
        None => {
            if !args.offline_mock {
                return Err(HarnessError::Runtime(
                    "live LLM planning requires provider credentials and active Pi session; pass --offline-mock for deterministic fixture generation"
                        .into(),
                ));
            }
            ensure_project(&store, &proj, &args.dir)?;
            let plan_id = PlanId::new(&args.plan_id)?;
            let redactor = Redactor::new();
            let preview = inspect_to_create(
                &args.dir,
                &plan_id,
                DEFAULT_MAX_INTAKE_FILE_BYTES,
                &redactor,
            )?;
            let mut generator = DeterministicFixturePmGenerator {
                project_id: proj.clone(),
                plan_id: plan_id.clone(),
                preview: preview.clone(),
            };
            let payload = generate_validated_pm_payload(&mut generator, 2)?;
            let run_id = RunId::new(format!(
                "run-pm-{}",
                &Uuid::new_v4().simple().to_string()[..8]
            ))?;
            store.create_run(&RunRecord {
                id: run_id.clone(),
                project_id: proj.clone(),
                plan_id: Some(plan_id.clone()),
                role: Role::ProjectManager,
                status: RunStatus::Completed,
                revision: 1,
                policy_revision: 0,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })?;
            let session_id = SessionId::new(format!(
                "sess-pm-{}",
                &Uuid::new_v4().simple().to_string()[..8]
            ))?;
            let rendered =
                render_pm_artifacts(&args.dir, &policy, &preview, &payload, &run_id, &session_id)?;
            store_validated_draft_plan(&store, &policy, &rendered.plan)?;

            let val = json!({
                "ok": true,
                "mode": "offline-mock",
                "plan_id": rendered.plan.plan_id,
                "revision": rendered.plan.revision,
                "status": "draft",
                "digest": rendered.plan.digest,
                "ticket_count": rendered.plan.tickets.len(),
                "generated_files": rendered.manifest.generated_files.len(),
            });
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Draft plan '{}' rev {} created (digest {}, {} tickets, {} PM files).\nApprove with:\n  harness plan approve {} --revision {} --digest {} --confirm-operator",
                    rendered.plan.plan_id,
                    rendered.plan.revision,
                    rendered.plan.digest,
                    rendered.plan.tickets.len(),
                    rendered.manifest.generated_files.len(),
                    rendered.plan.plan_id,
                    rendered.plan.revision,
                    rendered.plan.digest,
                ),
            );
            Ok(())
        }
        Some(PlanCmd::Review { plan_id, revision }) => {
            let pid = PlanId::new(plan_id)?;
            let rev: PlanRevision = store.get_plan_revision(&proj, &pid, *revision)?;
            let val =
                serde_json::to_value(&rev).map_err(|e| HarnessError::Validation(e.to_string()))?;
            let human = format!(
                "Plan {} rev {} [{:?}]\nDigest: {}\nRequirements: {}, ACs: {}, Tickets: {}\nOpen Decisions: {}",
                rev.plan_id,
                rev.revision,
                rev.status,
                rev.digest,
                rev.requirements.len(),
                rev.acceptance_criteria.len(),
                rev.tickets.len(),
                rev.open_decisions.len(),
            );
            emit_output(cli.json, &val, &human);
            Ok(())
        }
        Some(PlanCmd::Approve {
            plan_id,
            revision,
            digest,
            confirm_operator,
        }) => {
            if !confirm_operator {
                return Err(HarnessError::ApprovalRequired(
                    "plan approval requires explicit --confirm-operator confirmation (never self-approved)".into(),
                ));
            }
            let pid = PlanId::new(plan_id)?;
            let sha = Sha256Digest::new(digest)?;
            let approved = approve_plan_revision(&store, &policy, &proj, &pid, *revision, &sha)?;
            let val = json!({
                "ok": true,
                "plan_id": approved.plan_id,
                "revision": approved.revision,
                "status": "approved",
                "digest": approved.digest,
            });
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Approved immutable plan {} rev {} (digest {})",
                    approved.plan_id, approved.revision, approved.digest
                ),
            );
            Ok(())
        }
    }
}

fn handle_github_cmd(cli: &Cli, sub: &GithubCmd) -> Result<()> {
    let GithubCmd::Sync {
        plan_id,
        revision,
        dry_run,
        approval_id,
        mock,
    } = sub;
    let (store, proj) = open_store(cli)?;
    let pid = PlanId::new(plan_id)?;
    let plan = store.get_plan_revision(&proj, &pid, *revision)?;

    if *dry_run {
        let adapter = MockGitHubAdapter::default();
        let report = tokio::runtime::Runtime::new()
            .map_err(|e| HarnessError::Runtime(e.to_string()))?
            .block_on(adapter.preview_sync(&plan))?;
        let val =
            serde_json::to_value(&report).map_err(|e| HarnessError::Validation(e.to_string()))?;
        let human = format!(
            "GitHub Sync DRY RUN (0 remote mutations, mode=mock-preview):\n- Plan: {} rev {}\n- Planned items: {}",
            report.plan_id,
            plan.revision,
            report.previews.len()
        );
        emit_output(cli.json, &val, &human);
        return Ok(());
    }

    let Some(aid_str) = approval_id else {
        return Err(HarnessError::ApprovalRequired(
            "non-dry-run github sync requires explicit --approval-id bound to plan digest".into(),
        ));
    };
    let aid = ApprovalId::new(aid_str)?;
    let approval = store.get_approval(&proj, &aid)?;
    if !*mock && std::env::var_os("GITHUB_TOKEN").is_none() {
        return Err(HarnessError::PolicyDenied(
            "GITHUB_TOKEN environment variable not set for live GitHub sync; pass --mock or --dry-run".into(),
        ));
    }

    let adapter = MockGitHubAdapter::default();
    let report = tokio::runtime::Runtime::new()
        .map_err(|e| HarnessError::Runtime(e.to_string()))?
        .block_on(adapter.apply_sync(&plan, &approval))?;
    store.consume_approval(&proj, &aid)?;
    let val = serde_json::to_value(&report).map_err(|e| HarnessError::Validation(e.to_string()))?;
    let human = format!(
        "GitHub Sync complete (mode={}): synced {} issues, conflicts={}",
        if *mock { "mock" } else { "live" },
        report.synced_issues.len(),
        report.conflicts.len()
    );
    emit_output(cli.json, &val, &human);
    Ok(())
}

fn handle_run_cmd(
    cli: &Cli,
    role_arg: Option<&str>,
    interactive: bool,
    ticket_arg: Option<&str>,
    plan_arg: Option<&str>,
    offline_demo: bool,
    dir: &Path,
) -> Result<()> {
    let role = select_role(role_arg, interactive)?;
    let (store, proj) = open_store(cli)?;
    ensure_project(&store, &proj, dir)?;

    let plan_id = plan_arg.map(PlanId::new).transpose()?;
    if let Some(ref pid) = plan_id {
        let rev = store.get_plan_revision(&proj, pid, 1)?;
        if rev.status != harness_core::PlanStatus::Approved && role != Role::ProjectManager {
            return Err(HarnessError::StateConflict(format!(
                "plan {pid} is {:?}; approve before running {role}",
                rev.status
            )));
        }
    }
    if let Some(tid) = ticket_arg {
        let _ = TicketId::new(tid)?;
    }
    if !offline_demo {
        return Err(HarnessError::Runtime(
            "live Pi LLM execution is gated on provider credentials; pass --offline-demo for local fixture run recording".into(),
        ));
    }

    let run_id = RunId::new(format!(
        "run-{}",
        &Uuid::new_v4().simple().to_string()[..10]
    ))?;
    let now = Utc::now();
    let rec = RunRecord {
        id: run_id.clone(),
        project_id: proj.clone(),
        plan_id,
        role,
        status: RunStatus::Running,
        revision: 1,
        policy_revision: 0,
        created_at: now,
        updated_at: now,
    };
    store.create_run(&rec)?;
    let val = json!({
        "ok": true,
        "mode": "offline-demo",
        "run_id": run_id,
        "role": role,
        "status": "running",
        "ticket": ticket_arg,
    });
    emit_output(
        cli.json,
        &val,
        &format!("Started offline-demo run '{run_id}' for role '{role}'"),
    );
    Ok(())
}

fn handle_runs_cmd(cli: &Cli, sub: &RunsCmd) -> Result<()> {
    let (store, proj) = open_store(cli)?;
    match sub {
        RunsCmd::Status { run_id } => {
            let rid = RunId::new(run_id)?;
            let rec = store.get_run(&proj, &rid)?;
            let val =
                serde_json::to_value(&rec).map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Run {} (role={}, status={:?}, rev={})",
                    rec.id, rec.role, rec.status, rec.revision
                ),
            );
        }
        RunsCmd::Resume { run_id, dir } => {
            let rid = RunId::new(run_id)?;
            let rec = store.get_run(&proj, &rid)?;
            let head_out = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(dir)
                .output();
            let recovery = if let (Some(pid), Ok(out)) = (&rec.plan_id, head_out)
                && out.status.success()
            {
                let sha = harness_core::GitSha::new(String::from_utf8_lossy(&out.stdout).trim())?;
                let plan = store.get_plan_revision(&proj, pid, 1)?;
                Some(reconcile_after_crash(
                    &store,
                    dir,
                    &proj,
                    &plan,
                    &sha,
                    rec.policy_revision,
                    std::slice::from_ref(&rid),
                )?)
            } else {
                None
            };
            let updated = if rec.status == RunStatus::Paused {
                store.update_run_status_cas(&proj, &rid, rec.revision, RunStatus::Running)?
            } else {
                rec
            };
            let val = json!({ "run": updated, "recovery": recovery });
            emit_output(
                cli.json,
                &val,
                &format!("Resumed run {} (status={:?})", updated.id, updated.status),
            );
        }
        RunsCmd::Cancel { run_id } => {
            let rid = RunId::new(run_id)?;
            let rec = store.get_run(&proj, &rid)?;
            let updated =
                store.update_run_status_cas(&proj, &rid, rec.revision, RunStatus::Canceled)?;
            let val = serde_json::to_value(&updated)
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!("Canceled run {} (rev={})", updated.id, updated.revision),
            );
        }
    }
    Ok(())
}

fn handle_approvals_cmd(cli: &Cli, sub: &ApprovalsCmd) -> Result<()> {
    let (store, proj) = open_store(cli)?;
    match sub {
        ApprovalsCmd::List => {
            let list = store.list_approvals(&proj)?;
            let val =
                serde_json::to_value(&list).map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Approvals ({}):\n{}",
                    list.len(),
                    serde_json::to_string_pretty(&list).unwrap_or_default()
                ),
            );
        }
        ApprovalsCmd::Approve {
            id,
            operation,
            plan_id,
            revision,
            digest,
            scope,
            confirm_operator,
        } => {
            if !confirm_operator {
                return Err(HarnessError::ApprovalRequired(
                    "recording external approval requires explicit --confirm-operator flag".into(),
                ));
            }
            let aid = ApprovalId::new(id)?;
            let pid = PlanId::new(plan_id)?;
            let sha = Sha256Digest::new(digest)?;
            let now = Utc::now();
            let rec = ApprovalRecord {
                schema_version: 1,
                id: aid,
                project_id: proj.clone(),
                actor: "operator".into(),
                operation_type: operation.clone(),
                canonical_arg_digest: sha,
                scope: scope.clone(),
                plan_id: Some(pid),
                plan_revision: Some(*revision),
                created_at: now,
                expires_at: now + Duration::hours(4),
                nonce: Uuid::new_v4().to_string(),
                consumed_at: None,
            };
            store.save_approval(&rec)?;
            let val =
                serde_json::to_value(&rec).map_err(|e| HarnessError::Validation(e.to_string()))?;
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Recorded operator approval '{}' for '{}'",
                    rec.id, rec.operation_type
                ),
            );
        }
    }
    Ok(())
}

fn handle_report_cmd(
    cli: &Cli,
    run_id: &str,
    format: ReportFormat,
    out_path: Option<&Path>,
) -> Result<()> {
    let (store, proj) = open_store(cli)?;
    let rid = RunId::new(run_id)?;
    let run = store.get_run(&proj, &rid)?;
    let plan = run
        .plan_id
        .as_ref()
        .and_then(|pid| store.get_plan_revision(&proj, pid, 1).ok());
    let commits = std::collections::BTreeMap::new();
    let report = RunReport::build_from_store(RunReportParams {
        store: &store,
        project_id: &proj,
        run_id: &rid,
        plan: plan.as_ref(),
        review_package: None,
        commit_by_ticket: &commits,
        execution_mode: ExecutionMode::OfflineMock,
        cost: CostEstimate::Unknown {
            reason: "offline/mock execution".into(),
        },
        extra_unresolved: vec![],
    })?;
    let redactor = Redactor::new();

    let json_text = report.render_json_redacted(&redactor)?;
    let body = match format {
        ReportFormat::Json => json_text.clone(),
        ReportFormat::Md => report.render_markdown_redacted(&redactor),
    };

    if let Some(path) = out_path {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| HarnessError::Io(e.to_string()))?;
        }
        std::fs::write(path, body.as_bytes()).map_err(|e| HarnessError::Io(e.to_string()))?;
    }

    if cli.json {
        println!("{json_text}");
    } else {
        println!("{body}");
    }
    Ok(())
}

fn resolve_agent_dir(override_dir: Option<&Path>) -> PathBuf {
    override_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(harness_agent::settings::agent_dir)
}

fn map_agent_err(e: harness_agent::AgentError) -> HarnessError {
    match e {
        harness_agent::AgentError::Invalid(m) | harness_agent::AgentError::Config(m) => {
            HarnessError::Validation(m)
        }
        harness_agent::AgentError::Io(io) => HarnessError::Io(io.to_string()),
        other => HarnessError::Runtime(other.to_string()),
    }
}

fn read_secret_from_stdin() -> Result<String> {
    use std::io::Read;
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| HarnessError::Io(format!("read secret from stdin: {e}")))?;
    let trimmed = buf.trim().to_string();
    if trimmed.is_empty() {
        return Err(HarnessError::Validation(
            "API key from stdin was empty".into(),
        ));
    }
    Ok(trimmed)
}

/// Safe, cross-platform masked secret reader using `crossterm` raw mode (zero `unsafe`).
fn prompt_secret_masked(prompt_label: &str) -> Result<String> {
    if !io::stdin().is_terminal() {
        return Err(HarnessError::Validation(
            "interactive secret entry requires a TTY; use --api-key-stdin or --public".into(),
        ));
    }
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    print!("{prompt_label}");
    let _ = io::stdout().flush();
    enable_raw_mode().map_err(|e| HarnessError::Io(e.to_string()))?;
    let mut buf = String::new();
    let res = loop {
        match crossterm::event::read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(buf),
                KeyCode::Esc => break Err(HarnessError::Validation("login cancelled".into())),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err(HarnessError::Validation("login cancelled".into()));
                }
                KeyCode::Backspace => {
                    if buf.pop().is_some() {
                        print!("\x08 \x08");
                        let _ = io::stdout().flush();
                    }
                }
                KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                    buf.push(c);
                    print!("*");
                    let _ = io::stdout().flush();
                }
                _ => {}
            },
            Ok(Event::Paste(s)) => {
                let t = s.trim();
                buf.push_str(t);
                print!("{}", "*".repeat(t.chars().count()));
                let _ = io::stdout().flush();
            }
            Ok(_) => {}
            Err(e) => break Err(HarnessError::Io(e.to_string())),
        }
    };
    let _ = disable_raw_mode();
    println!();
    res.map(|s| s.trim().to_string())
}

fn prompt_line(label: &str) -> Result<String> {
    print!("{label}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| HarnessError::Io(e.to_string()))?;
    Ok(line.trim().to_string())
}

/// Interactive provider login wizard invoked by `ohmyfave login` and TUI `/login`.
pub fn run_interactive_provider_login(
    provider_arg: Option<&str>,
    agent_dir: &Path,
) -> Result<String> {
    let reg = harness_agent::model::ModelRegistry::load(agent_dir).map_err(map_agent_err)?;
    let chosen_name = match provider_arg {
        Some(p) if !p.trim().is_empty() => p.trim().to_string(),
        _ => {
            if !io::stdin().is_terminal() {
                return Err(HarnessError::Validation(
                    "specify a provider (e.g. `ohmyfave login opencode`) in non-interactive mode"
                        .into(),
                ));
            }
            let statuses = harness_agent::auth::provider_statuses(&reg, agent_dir);
            println!("Select a provider to connect:");
            for (i, s) in statuses.iter().enumerate() {
                let dot = if s.connected { "●" } else { "○" };
                let aliases = if s.aliases.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", s.aliases.join(", "))
                };
                println!(
                    "  {:>2}) {dot} {:<18} {}{aliases}",
                    i + 1,
                    s.provider,
                    s.display_name
                );
            }
            println!(
                "  {:>2}) ⇄ Import from local CLIs (Pi, OpenCode, Command Code, Codex, Copilot)",
                statuses.len() + 1
            );
            println!(
                "  {:>2}) + Add custom OpenAI/Anthropic-compatible provider",
                statuses.len() + 2
            );
            let raw = prompt_line(&format!("Choice [1-{}]: ", statuses.len() + 2))?;
            if let Ok(n) = raw.parse::<usize>() {
                if n >= 1 && n <= statuses.len() {
                    statuses[n - 1].provider.clone()
                } else if n == statuses.len() + 1 {
                    let home = harness_agent::settings::home_dir();
                    let report = harness_agent::auth::import_external_credentials(
                        &home, agent_dir, &reg, None,
                    )
                    .map_err(map_agent_err)?;
                    if report.imported.is_empty() {
                        return Ok("No external CLI credentials found to import.".into());
                    }
                    let summary: Vec<String> = report
                        .imported
                        .iter()
                        .map(|c| format!("{} ({})", c.provider, c.source_name))
                        .collect();
                    return Ok(format!(
                        "Imported {} provider(s): {}",
                        report.imported.len(),
                        summary.join(", ")
                    ));
                } else if n == statuses.len() + 2 {
                    let name = prompt_line("Provider ID (e.g. my-proxy): ")?;
                    let base_url = prompt_line("Base URL (e.g. https://api.example.com/v1): ")?;
                    let api_s = prompt_line("API style [openai-completions]: ")?;
                    let api = if api_s.is_empty() {
                        harness_agent::model::Api::OpenAiCompletions
                    } else {
                        harness_agent::model::Api::parse(&api_s).map_err(map_agent_err)?
                    };
                    let model = prompt_line("Default model id (optional): ")?;
                    harness_agent::model::ModelRegistry::save_custom_provider(
                        agent_dir,
                        &harness_agent::model::CustomProviderSpec {
                            name: name.clone(),
                            display_name: Some(name.clone()),
                            base_url,
                            api,
                            api_key_env: None,
                            default_model: (!model.is_empty()).then_some(model),
                            auth_header: harness_agent::model::AuthHeaderStyle::Default,
                            headers: std::collections::BTreeMap::new(),
                            context_window: None,
                            max_tokens: None,
                        },
                    )
                    .map_err(map_agent_err)?;
                    let secret = prompt_secret_masked("API key (Enter to skip for local): ")?;
                    if !secret.is_empty() {
                        let mut store = harness_agent::auth::AuthStore::load(agent_dir)
                            .map_err(map_agent_err)?;
                        store.set_api_key(&name, &secret, None);
                        store.save(agent_dir).map_err(map_agent_err)?;
                    }
                    return Ok(format!("Saved custom provider '{name}'."));
                } else {
                    return Err(HarnessError::Validation(format!("invalid choice '{raw}'")));
                }
            } else {
                raw
            }
        }
    };

    let info = reg
        .provider(&chosen_name)
        .ok_or_else(|| {
            HarnessError::Validation(format!(
                "unknown provider '{chosen_name}' (run `ohmyfave providers list`)"
            ))
        })?
        .clone();

    if info.name == "opencode" {
        let mode = prompt_line("OpenCode Zen mode: [1] API key  [2] Public free tier: ")?;
        if mode == "2" || mode.eq_ignore_ascii_case("public") {
            let mut store =
                harness_agent::auth::AuthStore::load(agent_dir).map_err(map_agent_err)?;
            store.set_api_key("opencode", "public", Some("public free tier".into()));
            store.save(agent_dir).map_err(map_agent_err)?;
            return Ok("Connected OpenCode Zen (public free tier).".into());
        }
    }
    if info.name == "github-copilot" {
        let mode = prompt_line("GitHub Copilot mode: [1] OAuth Device Flow  [2] Token/PAT: ")?;
        if mode.is_empty() || mode == "1" {
            let entry = run_copilot_device_flow_cli()?;
            let mut store =
                harness_agent::auth::AuthStore::load(agent_dir).map_err(map_agent_err)?;
            store.set_oauth("github-copilot", entry);
            store.save(agent_dir).map_err(map_agent_err)?;
            return Ok("Connected GitHub Copilot via OAuth Device Flow.".into());
        }
    }
    if info.name == "openai-codex" {
        let mode = prompt_line("OpenAI Codex mode: [1] OAuth PKCE Browser  [2] API key/token: ")?;
        if mode.is_empty() || mode == "1" {
            let entry = run_pkce_flow_cli("openai-codex")?;
            let mut store =
                harness_agent::auth::AuthStore::load(agent_dir).map_err(map_agent_err)?;
            store.set_oauth("openai-codex", entry);
            store.save(agent_dir).map_err(map_agent_err)?;
            return Ok("Connected OpenAI Codex via OAuth PKCE.".into());
        }
    }
    if let Some(url) = &info.key_url {
        println!("Get your {} API key at: {url}", info.display());
    }
    let key = prompt_secret_masked(&format!("Enter {} API key: ", info.display()))?;
    if key.is_empty() {
        return Err(HarnessError::Validation("API key cannot be empty".into()));
    }
    let mut store = harness_agent::auth::AuthStore::load(agent_dir).map_err(map_agent_err)?;
    store.set_api_key(&info.name, &key, None);
    store.save(agent_dir).map_err(map_agent_err)?;
    Ok(format!(
        "Connected {} ({}) — saved to auth.json ({}).",
        info.display(),
        info.name,
        harness_agent::auth::mask_secret(&key)
    ))
}

fn run_copilot_device_flow_cli() -> Result<harness_agent::auth::AuthEntry> {
    let rt = tokio::runtime::Runtime::new().map_err(|e| HarnessError::Runtime(e.to_string()))?;
    rt.block_on(async {
        let client = harness_agent::provider::http_client().map_err(map_agent_err)?;
        let cfg = harness_agent::auth::DeviceFlowConfig::github_copilot();
        let auth = harness_agent::auth::start_device_flow(&client, &cfg)
            .await
            .map_err(map_agent_err)?;
        println!(
            "Open {} and enter code: {}",
            auth.verification_uri, auth.user_code
        );
        let _ = harness_agent::auth::open_browser(&auth.verification_uri);
        println!("Waiting for GitHub authorization...");
        let abort = harness_agent::AbortSignal::new();
        let mut entry = harness_agent::auth::poll_device_flow(&client, &cfg, &auth, &abort)
            .await
            .map_err(map_agent_err)?;
        if let harness_agent::auth::AuthEntry::OAuth {
            ref access,
            ref mut session_token,
            ref mut session_expires,
            ..
        } = entry
            && let Ok((st, exp)) = harness_agent::auth::exchange_github_copilot_token(
                &client,
                access,
                harness_agent::auth::GITHUB_COPILOT_TOKEN_EXCHANGE_URL,
            )
            .await
        {
            *session_token = Some(st);
            *session_expires = Some(exp);
        }
        Ok(entry)
    })
}

fn run_pkce_flow_cli(provider: &str) -> Result<harness_agent::auth::AuthEntry> {
    let rt = tokio::runtime::Runtime::new().map_err(|e| HarnessError::Runtime(e.to_string()))?;
    rt.block_on(async {
        let cfg = harness_agent::auth::PkceFlowConfig::openai_codex();
        let pkce = harness_agent::auth::PkceChallenge::generate();
        let (listener, redirect_uri) =
            match harness_agent::auth::bind_callback_listener(Some(1455), &cfg.redirect_path).await
            {
                Ok(x) => x,
                Err(_) => harness_agent::auth::bind_callback_listener(None, &cfg.redirect_path)
                    .await
                    .map_err(map_agent_err)?,
            };
        let url = harness_agent::auth::build_pkce_authorize_url(&cfg, &pkce, &redirect_uri);
        println!("Open this URL to sign in with {provider}:\n  {url}");
        let _ = harness_agent::auth::open_browser(&url);
        println!("Waiting for browser redirect on {redirect_uri} ...");
        let abort = harness_agent::AbortSignal::new();
        let code = harness_agent::auth::wait_for_pkce_callback(
            listener,
            &pkce.state,
            std::time::Duration::from_secs(180),
            &abort,
        )
        .await
        .map_err(map_agent_err)?;
        let client = harness_agent::provider::http_client().map_err(map_agent_err)?;
        harness_agent::auth::exchange_pkce_code(&client, &cfg, &code, &pkce.verifier, &redirect_uri)
            .await
            .map_err(map_agent_err)
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_login_cmd(
    cli: &Cli,
    provider: Option<&str>,
    api_key: Option<&str>,
    api_key_stdin: bool,
    oauth: bool,
    public: bool,
    import: bool,
    test: bool,
    agent_dir_override: Option<&Path>,
) -> Result<()> {
    let agent_dir = resolve_agent_dir(agent_dir_override);
    let reg = harness_agent::model::ModelRegistry::load(&agent_dir).map_err(map_agent_err)?;

    if import {
        let home = harness_agent::settings::home_dir();
        let report =
            harness_agent::auth::import_external_credentials(&home, &agent_dir, &reg, provider)
                .map_err(map_agent_err)?;
        let val =
            serde_json::to_value(&report).map_err(|e| HarnessError::Validation(e.to_string()))?;
        let human = if report.imported.is_empty() {
            "No external CLI credentials found to import.".to_string()
        } else {
            let lines: Vec<String> = report
                .imported
                .iter()
                .map(|c| {
                    format!(
                        "  ● {} ({}) from {}",
                        c.provider, c.masked_key, c.source_name
                    )
                })
                .collect();
            format!(
                "Imported {} provider(s):\n{}",
                report.imported.len(),
                lines.join("\n")
            )
        };
        emit_output(cli.json, &val, &human);
        return Ok(());
    }

    let chosen = match provider {
        Some(p) => p,
        None => {
            if cli.json {
                return Err(HarnessError::Validation(
                    "specify provider for non-interactive JSON login".into(),
                ));
            }
            let msg = run_interactive_provider_login(None, &agent_dir)?;
            println!("{msg}");
            return Ok(());
        }
    };

    let info = reg
        .provider(chosen)
        .ok_or_else(|| {
            HarnessError::Validation(format!(
                "unknown provider '{chosen}' (run `ohmyfave providers list`)"
            ))
        })?
        .clone();

    if oauth {
        let entry = match info.name.as_str() {
            "github-copilot" => run_copilot_device_flow_cli()?,
            "openai-codex" => run_pkce_flow_cli("openai-codex")?,
            other => {
                return Err(HarnessError::Validation(format!(
                    "provider '{other}' does not support built-in OAuth login; use API key login"
                )));
            }
        };
        let mut store = harness_agent::auth::AuthStore::load(&agent_dir).map_err(map_agent_err)?;
        let masked = entry
            .effective_secret()
            .map(harness_agent::auth::mask_secret)
            .unwrap_or_default();
        store.set_oauth(&info.name, entry);
        store.save(&agent_dir).map_err(map_agent_err)?;
        let val = json!({
            "ok": true,
            "provider": info.name,
            "displayName": info.display(),
            "method": "oauth",
            "maskedKey": masked,
        });
        emit_output(
            cli.json,
            &val,
            &format!("Connected {} via OAuth ({masked}).", info.display()),
        );
        return Ok(());
    }

    let key = if public {
        "public".to_string()
    } else if api_key_stdin {
        read_secret_from_stdin()?
    } else if let Some(k) = api_key {
        let t = k.trim();
        if t.is_empty() {
            return Err(HarnessError::Validation("API key cannot be empty".into()));
        }
        t.to_string()
    } else if !cli.json && io::stdin().is_terminal() {
        if let Some(url) = &info.key_url {
            println!("Get your {} API key at: {url}", info.display());
        }
        let k = prompt_secret_masked(&format!("Enter {} API key: ", info.display()))?;
        if k.is_empty() {
            return Err(HarnessError::Validation("API key cannot be empty".into()));
        }
        k
    } else {
        return Err(HarnessError::Validation(
            "provide --api-key-stdin, --api-key, --public, --oauth, or run in an interactive TTY"
                .into(),
        ));
    };

    let mut store = harness_agent::auth::AuthStore::load(&agent_dir).map_err(map_agent_err)?;
    let label = public.then(|| "public free tier".to_string());
    store.set_api_key(&info.name, &key, label);
    store.save(&agent_dir).map_err(map_agent_err)?;
    let masked = harness_agent::auth::mask_secret(&key);

    let test_res = if test {
        let rt =
            tokio::runtime::Runtime::new().map_err(|e| HarnessError::Runtime(e.to_string()))?;
        Some(rt.block_on(async {
            let client = harness_agent::provider::http_client().map_err(map_agent_err)?;
            harness_agent::auth::test_provider_connection(&client, &reg, &info.name, &agent_dir)
                .await
                .map_err(map_agent_err)
        })?)
    } else {
        None
    };

    let val = json!({
        "ok": true,
        "provider": info.name,
        "displayName": info.display(),
        "method": if public { "public" } else { "api_key" },
        "maskedKey": masked,
        "authFile": harness_agent::auth::AuthStore::path(&agent_dir).display().to_string(),
        "test": test_res,
    });
    let mut human = format!(
        "Connected {} ({}) — saved to auth.json ({masked}).",
        info.display(),
        info.name
    );
    if let Some(tr) = &test_res {
        human.push_str(&format!("\nConnection test: {}", tr.message));
    }
    emit_output(cli.json, &val, &human);
    Ok(())
}

fn handle_logout_cmd(
    cli: &Cli,
    provider: Option<&str>,
    all: bool,
    agent_dir_override: Option<&Path>,
) -> Result<()> {
    let agent_dir = resolve_agent_dir(agent_dir_override);
    let reg = harness_agent::model::ModelRegistry::load(&agent_dir).map_err(map_agent_err)?;
    let mut store = harness_agent::auth::AuthStore::load(&agent_dir).map_err(map_agent_err)?;

    if all {
        let removed_count = store.clear_all();
        store.save(&agent_dir).map_err(map_agent_err)?;
        let val = json!({ "ok": true, "removedCount": removed_count });
        emit_output(
            cli.json,
            &val,
            &format!("Removed {removed_count} saved credential(s) from auth.json."),
        );
        return Ok(());
    }
    let Some(target) = provider else {
        return Err(HarnessError::Validation(
            "specify a provider name or pass --all".into(),
        ));
    };
    let canonical = reg
        .canonical_provider_name(target)
        .unwrap_or(target)
        .to_string();
    let removed = store.remove(&canonical) || store.remove(target);
    if removed {
        store.save(&agent_dir).map_err(map_agent_err)?;
    }
    let val = json!({ "ok": true, "provider": canonical, "removed": removed });
    let human = if removed {
        format!("Logged out of {canonical}.")
    } else {
        format!("No saved login found for '{canonical}'.")
    };
    emit_output(cli.json, &val, &human);
    Ok(())
}

fn handle_providers_cmd(cli: &Cli, sub: &ProvidersCmd) -> Result<()> {
    match sub {
        ProvidersCmd::List {
            connected,
            agent_dir,
        } => {
            let dir = resolve_agent_dir(agent_dir.as_deref());
            let reg = harness_agent::model::ModelRegistry::load(&dir).map_err(map_agent_err)?;
            let mut statuses = harness_agent::auth::provider_statuses(&reg, &dir);
            if *connected {
                statuses.retain(|s| s.connected);
            }
            let val = serde_json::to_value(&statuses)
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            let human = harness_agent::auth::format_provider_status_table(&statuses);
            emit_output(cli.json, &val, &human);
            Ok(())
        }
        ProvidersCmd::Status { agent_dir } => {
            let dir = resolve_agent_dir(agent_dir.as_deref());
            let reg = harness_agent::model::ModelRegistry::load(&dir).map_err(map_agent_err)?;
            let statuses = harness_agent::auth::provider_statuses(&reg, &dir);
            let val = serde_json::to_value(&statuses)
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            let human = harness_agent::auth::format_provider_status_table(&statuses);
            emit_output(cli.json, &val, &human);
            Ok(())
        }
        ProvidersCmd::Test {
            provider,
            agent_dir,
        } => {
            let dir = resolve_agent_dir(agent_dir.as_deref());
            let reg = harness_agent::model::ModelRegistry::load(&dir).map_err(map_agent_err)?;
            let targets: Vec<String> = match provider {
                Some(p) => {
                    let canon = reg.canonical_provider_name(p).ok_or_else(|| {
                        HarnessError::Validation(format!("unknown provider '{p}'"))
                    })?;
                    vec![canon.to_string()]
                }
                None => harness_agent::auth::connected_remote_providers(&reg, &dir)
                    .into_iter()
                    .map(|s| s.provider)
                    .collect(),
            };
            if targets.is_empty() {
                let val = json!({ "results": [] });
                emit_output(
                    cli.json,
                    &val,
                    "No remote providers connected to test. Run `ohmyfave login` first.",
                );
                return Ok(());
            }
            let rt =
                tokio::runtime::Runtime::new().map_err(|e| HarnessError::Runtime(e.to_string()))?;
            let results = rt.block_on(async {
                let client = harness_agent::provider::http_client().map_err(map_agent_err)?;
                let mut out = Vec::new();
                for t in targets {
                    out.push(
                        harness_agent::auth::test_provider_connection(&client, &reg, &t, &dir)
                            .await
                            .map_err(map_agent_err)?,
                    );
                }
                Ok::<_, HarnessError>(out)
            })?;
            let val = json!({ "results": results });
            let lines: Vec<String> = results
                .iter()
                .map(|r| {
                    format!(
                        "  {} {:<18} {}",
                        if r.ok { "●" } else { "✗" },
                        r.provider,
                        r.message
                    )
                })
                .collect();
            emit_output(
                cli.json,
                &val,
                &format!("Connection test results:\n{}", lines.join("\n")),
            );
            Ok(())
        }
        ProvidersCmd::Add {
            name,
            base_url,
            api,
            model,
            api_key_env,
            api_key,
            api_key_stdin,
            agent_dir,
        } => {
            let dir = resolve_agent_dir(agent_dir.as_deref());
            let parsed_api = harness_agent::model::Api::parse(api).map_err(map_agent_err)?;
            let spec = harness_agent::model::CustomProviderSpec {
                name: name.clone(),
                display_name: Some(name.clone()),
                base_url: base_url.clone(),
                api: parsed_api,
                api_key_env: api_key_env.clone(),
                default_model: model.clone(),
                auth_header: harness_agent::model::AuthHeaderStyle::Default,
                headers: std::collections::BTreeMap::new(),
                context_window: None,
                max_tokens: None,
            };
            harness_agent::model::ModelRegistry::save_custom_provider(&dir, &spec)
                .map_err(map_agent_err)?;

            let key = if *api_key_stdin {
                Some(read_secret_from_stdin()?)
            } else {
                api_key.clone().filter(|s| !s.trim().is_empty())
            };
            let masked = if let Some(k) = key {
                let mut store =
                    harness_agent::auth::AuthStore::load(&dir).map_err(map_agent_err)?;
                store.set_api_key(name.to_ascii_lowercase(), &k, None);
                store.save(&dir).map_err(map_agent_err)?;
                Some(harness_agent::auth::mask_secret(&k))
            } else {
                None
            };
            let val = json!({
                "ok": true,
                "provider": name.to_ascii_lowercase(),
                "baseUrl": base_url,
                "api": parsed_api.as_str(),
                "model": model,
                "maskedKey": masked,
            });
            emit_output(
                cli.json,
                &val,
                &format!(
                    "Saved custom provider '{}' ({base_url}).",
                    name.to_ascii_lowercase()
                ),
            );
            Ok(())
        }
        ProvidersCmd::Import {
            provider,
            agent_dir,
        } => {
            let dir = resolve_agent_dir(agent_dir.as_deref());
            let reg = harness_agent::model::ModelRegistry::load(&dir).map_err(map_agent_err)?;
            let home = harness_agent::settings::home_dir();
            let report = harness_agent::auth::import_external_credentials(
                &home,
                &dir,
                &reg,
                provider.as_deref(),
            )
            .map_err(map_agent_err)?;
            let val = serde_json::to_value(&report)
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            let human = if report.imported.is_empty() {
                "No external CLI credentials found to import.".to_string()
            } else {
                let lines: Vec<String> = report
                    .imported
                    .iter()
                    .map(|c| {
                        format!(
                            "  ● {} ({}) from {}",
                            c.provider, c.masked_key, c.source_name
                        )
                    })
                    .collect();
                format!(
                    "Imported {} provider(s):\n{}",
                    report.imported.len(),
                    lines.join("\n")
                )
            };
            emit_output(cli.json, &val, &human);
            Ok(())
        }
    }
}

fn handle_structure_cmd(cli: &Cli, sub: &StructureCmd) -> Result<()> {
    match sub {
        StructureCmd::Map {
            dir,
            max_depth,
            max_tokens,
            role,
        } => {
            let parsed_role = role.as_deref().map(str::parse::<Role>).transpose()?;
            let opts = FolderScanOptions {
                max_depth: *max_depth,
                ..FolderScanOptions::default()
            };
            let idx = FolderStructureIndex::scan(dir, &opts)?;
            let map = idx.render_compact_map(*max_tokens, parsed_role);
            let report = idx.audit(parsed_role);
            let val = json!({
                "root": idx.root.display().to_string(),
                "total_folders": report.total_folders,
                "documented_folders": report.documented_folders,
                "coverage_pct": report.coverage_pct,
                "raw_baseline_est_tokens": report.raw_baseline_est_tokens,
                "compact_map_est_tokens": report.compact_map_est_tokens,
                "token_reduction_pct": report.token_reduction_pct,
                "token_estimator": report.token_estimator,
                "map": map,
            });
            let human = format!(
                "Folder Map ({}/{} documented, {:.1}% coverage | ~{} vs {} raw est tokens, {:.1}% reduction):\n\n{map}",
                report.documented_folders,
                report.total_folders,
                report.coverage_pct,
                report.compact_map_est_tokens,
                report.raw_baseline_est_tokens,
                report.token_reduction_pct,
            );
            emit_output(cli.json, &val, human.trim_end());
            Ok(())
        }
        StructureCmd::Audit {
            dir,
            max_depth,
            strict,
            role,
        } => {
            let parsed_role = role.as_deref().map(str::parse::<Role>).transpose()?;
            let opts = FolderScanOptions {
                max_depth: *max_depth,
                ..FolderScanOptions::default()
            };
            let idx = FolderStructureIndex::scan(dir, &opts)?;
            let report = idx.audit(parsed_role);
            let val = serde_json::to_value(&report)
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            let mut human = format!(
                "Structure Audit: {} ({}/{} documented, {:.1}% coverage)\n\
                 - Missing guides: {}\n\
                 - Empty guides:   {}\n\
                 - Oversized (>12KB): {}\n\
                 - Broken links:   {}\n\
                 - Token footprint: ~{} compact vs ~{} raw ({:.1}% reduction, {})\n",
                if report.passed { "PASS" } else { "FAIL" },
                report.documented_folders,
                report.total_folders,
                report.coverage_pct,
                report.missing_guide_folders,
                report.empty_guide_folders,
                report.oversized_guide_folders,
                report.broken_link_count,
                report.compact_map_est_tokens,
                report.raw_baseline_est_tokens,
                report.token_reduction_pct,
                report.token_estimator,
            );
            if !report.by_role_missing.is_empty() {
                human.push_str("\nMissing by owner role:\n");
                for (r, folders) in &report.by_role_missing {
                    human.push_str(&format!("  {r}: {}\n", folders.join(", ")));
                }
            }
            if !report.findings.is_empty() {
                human.push_str("\nFindings (up to 30):\n");
                for f in report.findings.iter().take(30) {
                    human.push_str(&format!("  [{:?}] {}: {}\n", f.kind, f.folder, f.detail));
                }
            }
            emit_output(cli.json, &val, human.trim_end());
            if *strict && !report.passed {
                return Err(HarnessError::Validation(format!(
                    "folder structure audit failed: {} missing, {} empty, {} broken link(s)",
                    report.missing_guide_folders,
                    report.empty_guide_folders,
                    report.broken_link_count
                )));
            }
            Ok(())
        }
        StructureCmd::Scaffold {
            dir,
            max_depth,
            role,
            apply,
        } => {
            let parsed_role = role.as_deref().map(str::parse::<Role>).transpose()?;
            let report = scaffold_missing_folder_guides(
                dir,
                &ScaffoldFolderDocsOptions {
                    dry_run: !*apply,
                    role_filter: parsed_role,
                    max_depth: *max_depth,
                },
            )?;
            let val = serde_json::to_value(&report)
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            let mode = if report.dry_run { "DRY-RUN" } else { "APPLIED" };
            let mut human = format!(
                "Structure Scaffold [{mode}]: {} planned, {} written, {} out-of-scope, {} existing kept\n",
                report.planned_files.len(),
                report.written_files.len(),
                report.skipped_out_of_scope.len(),
                report.skipped_existing
            );
            for pf in &report.planned_files {
                human.push_str(&format!("  + {} ({} bytes)\n", pf.relative_path, pf.bytes));
            }
            if !report.skipped_out_of_scope.is_empty() {
                human.push_str(&format!(
                    "  ! Skipped out-of-scope for role: {}\n",
                    report.skipped_out_of_scope.join(", ")
                ));
            }
            emit_output(cli.json, &val, human.trim_end());
            Ok(())
        }
    }
}

pub fn main_entry() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(cli.json_logs);
    match run_cli(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => emit_error(cli.json, &err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_version_subcommand() {
        let cli = Cli::try_parse_from(["harness", "--json-logs", "version"]).unwrap();
        assert!(cli.json_logs);
        assert!(matches!(cli.command, Some(Commands::Version)));
    }
}
