pub mod read_model;
pub mod theme;
pub mod views;

use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use harness_context::SkillRegistry;
use harness_core::{
    ApprovalId, ApprovalRecord, HarnessError, ProjectId, Result, Role, RunId, RunStatus, SessionId,
    Sha256Digest, Ticket,
};
use harness_mcp::{McpGateway, McpRegistry};
use harness_pi::{GatewayHttpServer, PINNED_PI_VERSION, RoleSessionFactory, WorkflowGatewayHooks};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use harness_store::{ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    NativeWorkflowEngine, WorkflowCatalog, WorkflowRunRecord, WorkflowRunState,
};
use harness_workspace::{IsolationProbe, SessionIdentity};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend, TestBackend};
use uuid::Uuid;

use crate::workflow_bridge::{LiveWorkflowHooks, WorkspaceFsBackend};

pub use read_model::{
    CancelTarget, CompactToolRecord, CriticalNotice, CriticalNoticeKind, PmRevisionDiff,
    RecoveryState, SLASH_COMMANDS, ShaQaMatrixRow, SlashCommandEntry, SteerMode, SteeringQueueItem,
    TuiEventReducer, TuiReadModel, UiPromptModal, UiPromptModalKind, UsageDisplay,
    WorkerProjection,
};
pub use views::draw_ui;

const EMBEDDED_BRIDGE_TS: &str = include_str!("../../../../pi-bridge/src/harness-bridge.ts");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicSlashCommand {
    pub command: String,
    pub description: String,
    pub category: String,
    pub is_workflow: bool,
    pub role_eligible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiTab {
    Launcher,
    DagTickets,
    ApprovalsQa,
    DoctorAudit,
    ContextTools,
    GodModeQa,
}

impl TuiTab {
    pub const ALL: [TuiTab; 6] = [
        TuiTab::Launcher,
        TuiTab::DagTickets,
        TuiTab::ApprovalsQa,
        TuiTab::DoctorAudit,
        TuiTab::ContextTools,
        TuiTab::GodModeQa,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn title(self) -> &'static str {
        match self {
            TuiTab::Launcher => "1 Agent Launcher",
            TuiTab::DagTickets => "2 Live DAG & Tickets",
            TuiTab::ApprovalsQa => "3 Approvals & QA",
            TuiTab::DoctorAudit => "4 Doctor & Audit",
            TuiTab::ContextTools => "5 Context & Tools",
            TuiTab::GodModeQa => "6 God Mode & QA",
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL[idx % Self::ALL.len()]
    }
}

#[derive(Debug, Clone)]
pub struct DoctorSummary {
    pub git_ok: bool,
    pub git_detail: String,
    pub pi_ok: bool,
    pub pi_detail: String,
    pub native_agent_ok: bool,
    pub native_agent_detail: String,
    pub isolation_kind: String,
    pub isolation_verified: bool,
    pub mcp_count: usize,
    pub skills_count: usize,
    pub github_token_present: bool,
    pub llm_key_present: bool,
    pub connected_providers: Vec<String>,
    pub providers_total: usize,
}

pub struct TuiState {
    pub project_id: String,
    pub workspace_dir: PathBuf,
    pub state_dir: PathBuf,
    pub active_tab: TuiTab,
    pub selected_role_idx: usize,
    pub roles: Vec<RoleProfile>,
    pub tickets: Vec<Ticket>,
    pub runs: Vec<RunRecord>,
    pub approvals: Vec<ApprovalRecord>,
    pub tool_events_count: usize,
    pub gate_results_count: usize,
    pub doctor: DoctorSummary,
    pub agent_backend: String,
    pub workflows_enabled: bool,
    pub workflow_catalog: WorkflowCatalog,
    pub workflow_runs: Vec<WorkflowRunRecord>,
    pub read_model: TuiReadModel,
    pub pending_login: Option<Option<String>>,
    pub status_message: String,
}

impl TuiState {
    pub fn load(
        project_id: &str,
        workspace_dir: &Path,
        state_dir: &Path,
        initial_role: Option<Role>,
    ) -> Result<Self> {
        Self::load_with_options(project_id, workspace_dir, state_dir, initial_role, true)
    }

    pub fn load_with_options(
        project_id: &str,
        workspace_dir: &Path,
        state_dir: &Path,
        initial_role: Option<Role>,
        workflows_enabled: bool,
    ) -> Result<Self> {
        let profiles = RoleProfile::load_embedded_defaults()?;
        let roles: Vec<RoleProfile> = Role::ALL
            .iter()
            .filter_map(|r| profiles.get(r).cloned())
            .collect();

        let selected_role_idx = initial_role
            .and_then(|target| roles.iter().position(|p| p.role == target))
            .unwrap_or(0);
        let workflow_catalog = WorkflowCatalog::load_embedded_defaults()?;

        let mut state = Self {
            project_id: project_id.to_string(),
            workspace_dir: workspace_dir.to_path_buf(),
            state_dir: state_dir.to_path_buf(),
            active_tab: TuiTab::Launcher,
            selected_role_idx,
            roles,
            tickets: Vec::new(),
            runs: Vec::new(),
            approvals: Vec::new(),
            tool_events_count: 0,
            gate_results_count: 0,
            doctor: probe_doctor(workspace_dir),
            agent_backend: "native".into(),
            workflows_enabled,
            workflow_catalog,
            workflow_runs: Vec::new(),
            read_model: TuiReadModel::default(),
            pending_login: None,
            status_message:
                "Ready. Press Enter to launch agent, 'b' to switch pi/native backend, '/' for workflows/commands, or 'o' for offline preview."
                    .into(),
        };
        state.refresh_store()?;
        Ok(state)
    }

    pub fn refresh_store(&mut self) -> Result<()> {
        let db_path = self.state_dir.join("harness.db");
        if db_path.exists() {
            let store = SqliteStore::open(&self.state_dir)?;
            let pid = ProjectId::new(&self.project_id)?;
            self.runs = store.list_runs(&pid)?;
            self.tickets = store.list_tickets(&pid)?;
            self.approvals = store.list_approvals(&pid)?;
            self.tool_events_count = self
                .runs
                .iter()
                .map(|r| {
                    store
                        .list_tool_events(&pid, &r.id)
                        .map(|v| v.len())
                        .unwrap_or(0)
                })
                .sum();
            self.gate_results_count = self
                .tickets
                .iter()
                .map(|t| {
                    store
                        .list_gate_results(&pid, &t.id)
                        .map(|v| v.len())
                        .unwrap_or(0)
                })
                .sum();
        }
        self.doctor = probe_doctor(&self.workspace_dir);
        let role = self
            .selected_role()
            .map(|r| r.role)
            .unwrap_or(Role::GodMode);
        if let Ok(pid) = ProjectId::new(&self.project_id)
            && let Ok(engine) =
                NativeWorkflowEngine::new(pid, &self.workspace_dir, &self.state_dir, role)
        {
            self.workflow_runs = engine.list_runs().unwrap_or_default();
        }
        Ok(())
    }

    pub fn filtered_all_slash_commands(&self) -> Vec<DynamicSlashCommand> {
        let raw = self.read_model.slash_filter.trim();
        let cmd_token = raw
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_start_matches('/')
            .to_ascii_lowercase();
        let active_role = self
            .selected_role()
            .map(|r| r.role)
            .unwrap_or(Role::GodMode);

        let mut out = Vec::new();
        for entry in SLASH_COMMANDS {
            let cmd_lower = entry.command.to_ascii_lowercase();
            let desc_lower = entry.description.to_ascii_lowercase();
            if cmd_token.is_empty()
                || cmd_lower.contains(&cmd_token)
                || desc_lower.contains(&cmd_token)
            {
                out.push(DynamicSlashCommand {
                    command: entry.command.to_string(),
                    description: entry.description.to_string(),
                    category: "tui".to_string(),
                    is_workflow: false,
                    role_eligible: true,
                });
            }
        }

        if self.workflows_enabled {
            for wf in self.workflow_catalog.entries() {
                let slash = format!("/{}", wf.resolved_command);
                let eligible = wf.definition.eligible_roles.contains(&active_role);
                let role_tag = if eligible { "ok" } else { "role-locked" };
                let hint = if wf.definition.argument_hint.is_empty() {
                    String::new()
                } else {
                    format!(" {}", wf.definition.argument_hint)
                };
                if cmd_token.is_empty()
                    || wf
                        .resolved_command
                        .to_ascii_lowercase()
                        .contains(&cmd_token)
                    || wf
                        .definition
                        .summary
                        .to_ascii_lowercase()
                        .contains(&cmd_token)
                    || wf.definition.aliases.iter().any(|a| a.contains(&cmd_token))
                {
                    out.push(DynamicSlashCommand {
                        command: slash,
                        description: format!(
                            "[{}:{}|{}] {}{}",
                            wf.definition.wf_id,
                            role_tag,
                            wf.definition.category,
                            wf.definition.summary,
                            if hint.is_empty() {
                                String::new()
                            } else {
                                format!(" (args:{hint})")
                            }
                        ),
                        category: wf.definition.category.clone(),
                        is_workflow: true,
                        role_eligible: eligible,
                    });
                }
            }
            for ctrl in [
                ("/workflows", "List all bundled native workflows"),
                (
                    "/workflow-status",
                    "Show latest or targeted workflow run status",
                ),
                (
                    "/workflow-approve",
                    "Approve a waiting workflow run (arg: <run-id>)",
                ),
                (
                    "/workflow-resume",
                    "Resume a waiting or interrupted workflow run (arg: <run-id>)",
                ),
                (
                    "/workflow-cancel",
                    "Cancel a workflow run cleanly (arg: <run-id>)",
                ),
            ] {
                if cmd_token.is_empty()
                    || ctrl.0.contains(&cmd_token)
                    || ctrl.1.to_ascii_lowercase().contains(&cmd_token)
                {
                    out.push(DynamicSlashCommand {
                        command: ctrl.0.to_string(),
                        description: ctrl.1.to_string(),
                        category: "workflow-control".to_string(),
                        is_workflow: true,
                        role_eligible: true,
                    });
                }
            }
        }
        out
    }

    pub fn execute_slash_input(&mut self, raw_input: &str) -> Result<bool> {
        let trimmed = raw_input.trim().trim_start_matches('/');
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let typed_cmd = parts.next().unwrap_or("").trim();
        let args = parts.next().unwrap_or("").trim();

        let matched = self
            .filtered_all_slash_commands()
            .into_iter()
            .find(|c| c.command.trim_start_matches('/') == typed_cmd)
            .or_else(|| self.filtered_all_slash_commands().into_iter().next());

        let Some(entry) = matched else {
            return Ok(false);
        };

        match entry.command.as_str() {
            "/login" => {
                self.pending_login = Some((!args.is_empty()).then(|| args.to_string()));
                self.status_message = "Opening interactive provider login wizard...".into();
            }
            "/logout" => {
                let agent_dir = harness_agent::settings::agent_dir();
                let reg = harness_agent::model::ModelRegistry::load(&agent_dir)
                    .unwrap_or_else(|_| harness_agent::model::ModelRegistry::default());
                let mut store = harness_agent::auth::AuthStore::load(&agent_dir)
                    .map_err(|e| HarnessError::Runtime(e.to_string()))?;
                if args.is_empty() {
                    let names: Vec<String> = store.entries.keys().cloned().collect();
                    self.status_message = if names.is_empty() {
                        "No saved provider logins in auth.json.".into()
                    } else {
                        format!(
                            "Saved logins: {} (run /logout <provider> or /logout all)",
                            names.join(", ")
                        )
                    };
                } else if args.eq_ignore_ascii_case("all") {
                    let n = store.clear_all();
                    store
                        .save(&agent_dir)
                        .map_err(|e| HarnessError::Runtime(e.to_string()))?;
                    let _ = self.refresh_store();
                    self.status_message = format!("Removed {n} saved provider login(s).");
                } else {
                    let canon = reg
                        .canonical_provider_name(args)
                        .unwrap_or(args)
                        .to_string();
                    let removed = store.remove(&canon) || store.remove(args);
                    if removed {
                        store
                            .save(&agent_dir)
                            .map_err(|e| HarnessError::Runtime(e.to_string()))?;
                        let _ = self.refresh_store();
                        self.status_message = format!("Logged out of {canon}.");
                    } else {
                        self.status_message = format!("No saved login found for '{canon}'.");
                    }
                }
            }
            "/providers" => {
                self.refresh_store()?;
                self.active_tab = TuiTab::DoctorAudit;
                let list = if self.doctor.connected_providers.is_empty() {
                    "none — run /login".to_string()
                } else {
                    self.doctor.connected_providers.join(", ")
                };
                self.status_message = format!(
                    "Providers connected: {}/{} [{list}]",
                    self.doctor.connected_providers.len(),
                    self.doctor.providers_total
                );
            }
            "/approve" => {
                if let Some(waiting) = self
                    .workflow_runs
                    .iter()
                    .find(|r| r.state == WorkflowRunState::WaitingApproval)
                    .cloned()
                {
                    let role = self
                        .selected_role()
                        .map(|r| r.role)
                        .unwrap_or(Role::GodMode);
                    let pid = ProjectId::new(&self.project_id)?;
                    let engine =
                        NativeWorkflowEngine::new(pid, &self.workspace_dir, &self.state_dir, role)?;
                    let approved = engine.approve_run(&waiting.run_id)?;
                    self.refresh_store()?;
                    self.status_message = approved.summary;
                } else {
                    self.record_operator_approval()?;
                }
            }
            "/inspect" => self.active_tab = TuiTab::ContextTools,
            "/god" => self.active_tab = TuiTab::GodModeQa,
            "/recover" => {
                self.read_model.recovery = RecoveryState::Healthy;
                self.status_message = "Recovery state acknowledged cleanly.".into();
            }
            "/quit" => return Ok(true),
            "/workflows" => {
                self.active_tab = TuiTab::Launcher;
                self.status_message = format!(
                    "Loaded {} native workflows (role: {}).",
                    self.workflow_catalog.entries().len(),
                    self.selected_role()
                        .map(|r| r.role.as_str())
                        .unwrap_or("god-mode")
                );
            }
            "/workflow-status" => {
                self.refresh_store()?;
                self.active_tab = TuiTab::DagTickets;
                self.status_message = self
                    .workflow_runs
                    .first()
                    .map(|r| format!("{} [{:?}]: {}", r.run_id, r.state, r.summary))
                    .unwrap_or_else(|| "No native workflow runs recorded yet.".into());
            }
            "/workflow-approve" => {
                let target_id = if !args.is_empty() {
                    args.to_string()
                } else if let Some(waiting) = self
                    .workflow_runs
                    .iter()
                    .find(|r| r.state == WorkflowRunState::WaitingApproval)
                {
                    waiting.run_id.clone()
                } else {
                    self.status_message = "No waiting workflow run found to approve.".into();
                    return Ok(false);
                };
                let role = self
                    .selected_role()
                    .map(|r| r.role)
                    .unwrap_or(Role::GodMode);
                let engine = NativeWorkflowEngine::new(
                    ProjectId::new(&self.project_id)?,
                    &self.workspace_dir,
                    &self.state_dir,
                    role,
                )?;
                let rec = engine.approve_run(&target_id)?;
                self.refresh_store()?;
                self.active_tab = TuiTab::DagTickets;
                self.status_message = rec.summary;
            }
            "/workflow-resume" => {
                let target_id = if !args.is_empty() {
                    args.to_string()
                } else if let Some(latest) = self.workflow_runs.first() {
                    latest.run_id.clone()
                } else {
                    self.status_message = "No workflow run found to resume.".into();
                    return Ok(false);
                };
                let role = self
                    .selected_role()
                    .map(|r| r.role)
                    .unwrap_or(Role::GodMode);
                let engine = NativeWorkflowEngine::new(
                    ProjectId::new(&self.project_id)?,
                    &self.workspace_dir,
                    &self.state_dir,
                    role,
                )?;
                let rec = engine.resume_run(&target_id)?;
                self.refresh_store()?;
                self.active_tab = TuiTab::DagTickets;
                self.status_message = rec.summary;
            }
            "/workflow-cancel" => {
                let target_id = if !args.is_empty() {
                    args.to_string()
                } else if let Some(latest) = self.workflow_runs.first() {
                    latest.run_id.clone()
                } else {
                    self.status_message = "No workflow run found to cancel.".into();
                    return Ok(false);
                };
                let role = self
                    .selected_role()
                    .map(|r| r.role)
                    .unwrap_or(Role::GodMode);
                let engine = NativeWorkflowEngine::new(
                    ProjectId::new(&self.project_id)?,
                    &self.workspace_dir,
                    &self.state_dir,
                    role,
                )?;
                let rec = engine.cancel_run(&target_id, "cancelled via TUI slash palette")?;
                self.refresh_store()?;
                self.active_tab = TuiTab::DagTickets;
                self.status_message = rec.summary;
            }
            cmd if entry.is_workflow => {
                let role = self
                    .selected_role()
                    .map(|r| r.role)
                    .unwrap_or(Role::GodMode);
                let engine = NativeWorkflowEngine::new(
                    ProjectId::new(&self.project_id)?,
                    &self.workspace_dir,
                    &self.state_dir,
                    role,
                )?;
                let req_id = format!("req-tui-{}", &Uuid::new_v4().simple().to_string()[..8]);
                let rec = engine.request_run(cmd, args, &req_id)?;
                self.refresh_store()?;
                self.active_tab = TuiTab::DagTickets;
                self.status_message = format!("{} [{:?}]: {}", rec.run_id, rec.state, rec.summary);
            }
            cmd => {
                self.status_message = format!("Slash command queued: {cmd}");
            }
        }
        Ok(false)
    }

    pub fn selected_role(&self) -> Option<&RoleProfile> {
        self.roles.get(self.selected_role_idx)
    }

    pub fn next_role(&mut self) {
        if !self.roles.is_empty() {
            self.selected_role_idx = (self.selected_role_idx + 1) % self.roles.len();
        }
    }

    pub fn prev_role(&mut self) {
        if !self.roles.is_empty() {
            self.selected_role_idx = if self.selected_role_idx == 0 {
                self.roles.len() - 1
            } else {
                self.selected_role_idx - 1
            };
        }
    }

    pub fn next_tab(&mut self) {
        self.active_tab = TuiTab::from_index(self.active_tab.index() + 1);
    }

    fn record_operator_approval(&mut self) -> Result<()> {
        let store = SqliteStore::open(&self.state_dir)?;
        let pid = ProjectId::new(&self.project_id)?;
        let abs =
            fs::canonicalize(&self.workspace_dir).unwrap_or_else(|_| self.workspace_dir.clone());
        store.create_or_get_project(&ProjectRecord {
            id: pid.clone(),
            name: pid.as_str().to_string(),
            repo_path: abs.to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })?;
        let aid = ApprovalId::new(format!(
            "appr-tui-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))?;
        let now = Utc::now();
        store.save_approval(&ApprovalRecord {
            schema_version: 1,
            id: aid.clone(),
            project_id: pid,
            actor: "operator-tui".into(),
            operation_type: "interactive_session_operator_grant".into(),
            canonical_arg_digest: Sha256Digest::from_bytes(b"tui-session-grant"),
            scope: "local_workspace".into(),
            plan_id: None,
            plan_revision: None,
            created_at: now,
            expires_at: now + chrono::Duration::hours(2),
            nonce: Uuid::new_v4().to_string(),
            consumed_at: None,
        })?;
        self.refresh_store()?;
        self.status_message = format!("Recorded scoped operator approval {aid}.");
        Ok(())
    }
}

fn probe_doctor(workspace_dir: &Path) -> DoctorSummary {
    let (git_ok, git_detail) = match Command::new("git").arg("--version").output() {
        Ok(out) if out.status.success() => (
            true,
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ),
        Ok(out) => (
            false,
            format!("error: {}", String::from_utf8_lossy(&out.stderr).trim()),
        ),
        Err(e) => (false, format!("unavailable: {e}")),
    };

    let (pi_ok, pi_detail) = find_pi_program()
        .and_then(|prog| {
            Command::new(&prog)
                .arg("--version")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| {
                    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    (v.contains(PINNED_PI_VERSION), format!("{prog} ({v})"))
                })
        })
        .unwrap_or((false, "not found on PATH".into()));

    let isolation = IsolationProbe::probe();
    let mcp_count = McpRegistry::load_embedded_defaults()
        .map(|r| r.list_servers().len())
        .unwrap_or(0);
    let skills_dir = workspace_dir.join("skills");
    let skills_count = if skills_dir.exists() {
        SkillRegistry::load_from_dir(&skills_dir)
            .map(|r| r.len())
            .unwrap_or(0)
    } else {
        0
    };

    let (native_agent_ok, native_agent_detail) = detect_native_agent_version();
    let agent_dir = harness_agent::settings::agent_dir();
    let model_reg = harness_agent::model::ModelRegistry::load(&agent_dir)
        .unwrap_or_else(|_| harness_agent::model::ModelRegistry::default());
    let statuses = harness_agent::auth::provider_statuses(&model_reg, &agent_dir);
    let connected_providers: Vec<String> = statuses
        .iter()
        .filter(|s| {
            s.connected && !matches!(s.source, harness_agent::auth::AuthSource::LocalNoAuth)
        })
        .map(|s| s.provider.clone())
        .collect();
    let providers_total = statuses.len();

    DoctorSummary {
        git_ok,
        git_detail,
        pi_ok,
        pi_detail,
        native_agent_ok,
        native_agent_detail,
        isolation_kind: format!("{:?}", isolation.kind),
        isolation_verified: isolation.verified,
        mcp_count,
        skills_count,
        github_token_present: std::env::var_os("GITHUB_TOKEN").is_some(),
        llm_key_present: !connected_providers.is_empty(),
        connected_providers,
        providers_total,
    }
}

fn find_pi_program() -> Option<String> {
    let candidates: &[&str] = if cfg!(windows) {
        &["pi.cmd", "pi"]
    } else {
        &["pi"]
    };
    for prog in candidates {
        if let Ok(out) = Command::new(prog).arg("--version").output()
            && out.status.success()
        {
            return Some((*prog).to_string());
        }
    }
    None
}

pub fn find_native_agent_program() -> Option<String> {
    if let Ok(explicit) = std::env::var("OHMYFAVE_AGENT_BIN")
        && !explicit.trim().is_empty()
    {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    let bin_name = if cfg!(windows) {
        "ohmyfave-agent.exe"
    } else {
        "ohmyfave-agent"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling.to_string_lossy().into_owned());
        }
    }
    let candidates: &[&str] = if cfg!(windows) {
        &["ohmyfave-agent.exe", "ohmyfave-agent"]
    } else {
        &["ohmyfave-agent"]
    };
    for prog in candidates {
        if let Ok(out) = Command::new(prog).arg("--version").output()
            && out.status.success()
        {
            return Some((*prog).to_string());
        }
    }
    None
}

pub fn detect_native_agent_version() -> (bool, String) {
    let Some(prog) = find_native_agent_program() else {
        return (false, "not found next to ohmyfave or on PATH".into());
    };
    match Command::new(&prog).arg("--version").output() {
        Ok(out) if out.status.success() => {
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (true, format!("{prog} ({v})"))
        }
        Ok(out) => (
            false,
            format!(
                "{prog} error: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ),
        Err(e) => (false, format!("{prog} unavailable: {e}")),
    }
}

fn normalize_backend(raw: &str) -> String {
    if raw.eq_ignore_ascii_case("pi") || raw.eq_ignore_ascii_case("guarded-pi") {
        "pi".into()
    } else {
        "native".into()
    }
}

pub fn render_snapshot_lines(state: &TuiState, width: u16, height: u16) -> Result<Vec<String>> {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).map_err(|e| HarnessError::Io(e.to_string()))?;
    terminal
        .draw(|f| draw_ui(f, state))
        .map_err(|e| HarnessError::Io(e.to_string()))?;
    let buf = terminal.backend().buffer();
    let mut out = Vec::with_capacity(height as usize);
    for y in 0..height {
        let mut line = String::with_capacity(width as usize);
        for x in 0..width {
            if let Some(cell) = buf.cell((x, y)) {
                line.push_str(cell.symbol());
            }
        }
        out.push(line.trim_end().to_string());
    }
    Ok(out)
}

pub fn run_smoke_render(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    role: Option<Role>,
) -> Result<()> {
    run_smoke_render_with_mode(project_id, workspace_dir, state_dir, role, "specialized")
}

pub fn run_smoke_render_with_mode(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    role: Option<Role>,
    runtime_mode: &str,
) -> Result<()> {
    run_smoke_render_with_options(
        project_id,
        workspace_dir,
        state_dir,
        role,
        runtime_mode,
        true,
    )
}

pub fn run_smoke_render_with_options(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    role: Option<Role>,
    runtime_mode: &str,
    workflows_enabled: bool,
) -> Result<()> {
    run_smoke_render_with_backend(
        project_id,
        workspace_dir,
        state_dir,
        role,
        runtime_mode,
        workflows_enabled,
        "native",
    )
}

pub fn run_smoke_render_with_backend(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    role: Option<Role>,
    runtime_mode: &str,
    workflows_enabled: bool,
    agent_backend: &str,
) -> Result<()> {
    let mut state = TuiState::load_with_options(
        project_id,
        workspace_dir,
        state_dir,
        role,
        workflows_enabled,
    )?;
    state.read_model.runtime_mode = runtime_mode.to_string();
    state.agent_backend = normalize_backend(agent_backend);
    for tab in TuiTab::ALL {
        state.active_tab = tab;
        let lines = render_snapshot_lines(&state, 100, 24)?;
        println!("=== {} ===", tab.title());
        for line in lines {
            if !line.is_empty() {
                println!("{line}");
            }
        }
    }
    Ok(())
}

pub fn run_tui(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    initial_role: Option<Role>,
) -> Result<()> {
    run_tui_with_options(
        project_id,
        workspace_dir,
        state_dir,
        initial_role,
        "specialized",
        true,
    )
}

pub fn run_tui_with_mode(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    initial_role: Option<Role>,
    runtime_mode: &str,
) -> Result<()> {
    run_tui_with_options(
        project_id,
        workspace_dir,
        state_dir,
        initial_role,
        runtime_mode,
        true,
    )
}

pub fn run_tui_with_options(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    initial_role: Option<Role>,
    runtime_mode: &str,
    workflows_enabled: bool,
) -> Result<()> {
    run_tui_with_backend(
        project_id,
        workspace_dir,
        state_dir,
        initial_role,
        runtime_mode,
        workflows_enabled,
        "native",
    )
}

pub fn run_tui_with_backend(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    initial_role: Option<Role>,
    runtime_mode: &str,
    workflows_enabled: bool,
    agent_backend: &str,
) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(HarnessError::Validation(
            "OhMyFAVE interactive TUI requires a TTY; pass `--smoke-render` or a subcommand (`doctor`, `plan`, `run`)"
                .into(),
        ));
    }

    let mut state = TuiState::load_with_options(
        project_id,
        workspace_dir,
        state_dir,
        initial_role,
        workflows_enabled,
    )?;
    state.read_model.runtime_mode = runtime_mode.to_string();
    state.agent_backend = normalize_backend(agent_backend);
    enable_raw_mode().map_err(|e| HarnessError::Io(e.to_string()))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(|e| HarnessError::Io(e.to_string()))?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|e| HarnessError::Io(e.to_string()))?;

    let loop_res = run_event_loop(&mut terminal, &mut state);

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    loop_res
}

fn run_event_loop<B: Backend + io::Write>(
    terminal: &mut Terminal<B>,
    state: &mut TuiState,
) -> Result<()> {
    loop {
        terminal
            .draw(|f| draw_ui(f, state))
            .map_err(|e| HarnessError::Io(e.to_string()))?;

        if event::poll(Duration::from_millis(250)).map_err(|e| HarnessError::Io(e.to_string()))?
            && let Event::Key(key) = event::read().map_err(|e| HarnessError::Io(e.to_string()))?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if state.read_model.active_modal.is_some() {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('n') => {
                        state.read_model.active_modal = None;
                        state.status_message = "UI prompt declined by operator.".into();
                    }
                    KeyCode::Char('y') | KeyCode::Enter => {
                        state.read_model.active_modal = None;
                        state.status_message = "UI prompt confirmed explicitly by operator.".into();
                    }
                    _ => {}
                }
                continue;
            }
            if state.read_model.slash_palette_open {
                match key.code {
                    KeyCode::Esc => {
                        state.read_model.slash_palette_open = false;
                        state.read_model.slash_filter.clear();
                    }
                    KeyCode::Backspace => {
                        state.read_model.slash_filter.pop();
                    }
                    KeyCode::Enter => {
                        let raw_filter = state.read_model.slash_filter.clone();
                        state.read_model.slash_palette_open = false;
                        state.read_model.slash_filter.clear();
                        match state.execute_slash_input(&raw_filter) {
                            Ok(true) => break,
                            Ok(false) => {
                                if let Some(target) = state.pending_login.take() {
                                    let _ = disable_raw_mode();
                                    let _ = execute!(io::stdout(), LeaveAlternateScreen);
                                    let _ = terminal.show_cursor();
                                    let agent_dir = harness_agent::settings::agent_dir();
                                    let res = crate::cli::run_interactive_provider_login(
                                        target.as_deref(),
                                        &agent_dir,
                                    );
                                    let _ = enable_raw_mode();
                                    let _ = execute!(io::stdout(), EnterAlternateScreen);
                                    let _ = terminal.hide_cursor();
                                    let _ = terminal.clear();
                                    match res {
                                        Ok(msg) => {
                                            let _ = state.refresh_store();
                                            state.status_message = msg;
                                        }
                                        Err(err) => {
                                            state.status_message =
                                                format!("Login cancelled/error: {err}");
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                state.status_message = format!("Slash command error: {err}");
                            }
                        }
                    }
                    KeyCode::Char(ch) => {
                        state.read_model.slash_filter.push(ch);
                    }
                    _ => {}
                }
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('/') => {
                    state.read_model.slash_palette_open = true;
                    state.read_model.slash_filter.clear();
                }
                KeyCode::Char('1') => state.active_tab = TuiTab::Launcher,
                KeyCode::Char('2') => state.active_tab = TuiTab::DagTickets,
                KeyCode::Char('3') => state.active_tab = TuiTab::ApprovalsQa,
                KeyCode::Char('4') => state.active_tab = TuiTab::DoctorAudit,
                KeyCode::Char('5') => state.active_tab = TuiTab::ContextTools,
                KeyCode::Char('6') => state.active_tab = TuiTab::GodModeQa,
                KeyCode::Tab => state.next_tab(),
                KeyCode::Down | KeyCode::Char('j') => state.next_role(),
                KeyCode::Up | KeyCode::Char('k') => state.prev_role(),
                KeyCode::Char('w') => state.read_model.cycle_worker(true),
                KeyCode::Char('x') => state.read_model.toggle_latest_tool_expanded(),
                KeyCode::Char('c') => {
                    state.read_model.cycle_cancel_target();
                    state.status_message = format!(
                        "Cancel target selected: {}",
                        state.read_model.cancel_target.label()
                    );
                }
                KeyCode::Char('r') => {
                    state.refresh_store()?;
                    state.status_message = "Refreshed SQLite state and environment probes.".into();
                }
                KeyCode::Char('b') => {
                    state.agent_backend = if state.agent_backend == "native" {
                        "pi".into()
                    } else {
                        "native".into()
                    };
                    state.status_message = format!(
                        "Active agent backend switched to '{}' (Enter launches {}).",
                        state.agent_backend,
                        if state.agent_backend == "native" {
                            "ohmyfave-agent"
                        } else {
                            "guarded Pi"
                        }
                    );
                }
                KeyCode::Char('a') => {
                    if let Err(err) = state.record_operator_approval() {
                        state.status_message = format!("Approval failed: {err}");
                    }
                }
                KeyCode::Char('o') => {
                    if let Some(rp) = state.selected_role().cloned() {
                        match preview_guarded_session(state, &rp) {
                            Ok(msg) => {
                                state.refresh_store()?;
                                state.status_message = msg;
                            }
                            Err(err) => {
                                state.status_message = format!("Offline preview error: {err}");
                            }
                        }
                    }
                }
                KeyCode::Enter if state.active_tab == TuiTab::Launcher => {
                    if let Some(rp) = state.selected_role().cloned() {
                        let _ = disable_raw_mode();
                        let _ = execute!(io::stdout(), LeaveAlternateScreen);
                        let _ = terminal.show_cursor();

                        let launch_res = launch_interactive_agent(state, &rp);

                        let _ = enable_raw_mode();
                        let _ = execute!(io::stdout(), EnterAlternateScreen);
                        let _ = terminal.hide_cursor();
                        let _ = terminal.clear();

                        match launch_res {
                            Ok(msg) => {
                                let _ = state.refresh_store();
                                state.status_message = msg;
                            }
                            Err(err) => {
                                state.status_message = format!("Agent launch notice: {err}");
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn preview_guarded_session(state: &TuiState, role_profile: &RoleProfile) -> Result<String> {
    let bridge_path = ensure_bridge_file(&state.state_dir)?;
    let policy = DefaultPolicyEngine::with_defaults()?;
    let registry = McpRegistry::load_embedded_defaults()?;
    let skills = load_skills_for_workspace(&state.workspace_dir)?;
    let pid = ProjectId::new(&state.project_id)?;
    let run_id = RunId::new(format!(
        "run-tui-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ))?;
    let session_id = SessionId::new(format!(
        "sess-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ))?;
    let backend = WorkspaceFsBackend::new(
        &state.workspace_dir,
        SessionIdentity {
            project_id: pid.clone(),
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            role: role_profile.role,
            ticket_id: None,
            policy_revision: 0,
        },
    )?;
    let gateway = McpGateway::new(registry, policy, backend, Redactor::new());

    let factory = RoleSessionFactory::new(&bridge_path)?;
    let (mat, _tok) = factory.materialize_session(
        &gateway,
        &skills,
        role_profile,
        &pid,
        &run_id,
        &session_id,
        None,
        &state.workspace_dir,
        &state.state_dir,
        "http://127.0.0.1:0",
        "pi",
        Vec::new(),
    )?;

    Ok(format!(
        "Materialized offline guarded session for {} ({} scoped MCP tools, {} skill dirs) at {}",
        mat.role,
        mat.expected_tools.len(),
        mat.skill_dirs.len(),
        mat.agent_dir.display()
    ))
}

pub fn launch_role_interactive(
    project_id: &str,
    workspace_dir: &Path,
    state_dir: &Path,
    role: Role,
    runtime_mode: &str,
    workflows_enabled: bool,
    agent_backend: &str,
) -> Result<String> {
    let mut state = TuiState::load_with_options(
        project_id,
        workspace_dir,
        state_dir,
        Some(role),
        workflows_enabled,
    )?;
    state.read_model.runtime_mode = runtime_mode.to_string();
    state.agent_backend = normalize_backend(agent_backend);
    let rp = state
        .selected_role()
        .cloned()
        .ok_or_else(|| HarnessError::Validation(format!("role {role} not found")))?;
    launch_interactive_agent(&state, &rp)
}

fn launch_interactive_agent(state: &TuiState, role_profile: &RoleProfile) -> Result<String> {
    if state.agent_backend == "native" {
        launch_interactive_native_agent(state, role_profile)
    } else {
        launch_interactive_pi(state, role_profile)
    }
}

fn launch_interactive_native_agent(state: &TuiState, role_profile: &RoleProfile) -> Result<String> {
    let Some(agent_prog) = find_native_agent_program() else {
        return Err(HarnessError::Runtime(
            "ohmyfave-agent binary was not found next to ohmyfave or on PATH; build `cargo build -p harness-agent --bin ohmyfave-agent` or set OHMYFAVE_AGENT_BIN".into(),
        ));
    };

    let store = SqliteStore::open(&state.state_dir)?;
    let pid = ProjectId::new(&state.project_id)?;
    let abs =
        fs::canonicalize(&state.workspace_dir).unwrap_or_else(|_| state.workspace_dir.clone());
    store.create_or_get_project(&ProjectRecord {
        id: pid.clone(),
        name: pid.as_str().to_string(),
        repo_path: abs.to_string_lossy().into_owned(),
        created_at: Utc::now(),
    })?;

    let run_id = RunId::new(format!(
        "run-native-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ))?;
    store.create_run(&RunRecord {
        id: run_id.clone(),
        project_id: pid.clone(),
        plan_id: None,
        role: role_profile.role,
        status: RunStatus::Running,
        revision: 1,
        policy_revision: 0,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    })?;

    let mut cmd = Command::new(&agent_prog);
    cmd.arg("--role")
        .arg(role_profile.role.as_str())
        .arg("--cwd")
        .arg(&state.workspace_dir)
        .current_dir(&state.workspace_dir)
        .env("HARNESS_INTERACTIVE_ROLE", role_profile.role.as_str())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Ok(exe) = std::env::current_exe() {
        cmd.env("OHMYFAVE_BIN", exe);
    }

    match cmd.status() {
        Ok(status) => {
            let final_status = if status.success() {
                RunStatus::Completed
            } else {
                RunStatus::Failed
            };
            let _ = store.update_run_status_cas(&pid, &run_id, 1, final_status);
            Ok(format!(
                "Native agent interactive session for {} exited with {}",
                role_profile.role, status
            ))
        }
        Err(err) => {
            let _ = store.update_run_status_cas(&pid, &run_id, 1, RunStatus::Failed);
            Err(HarnessError::Runtime(format!("spawn {agent_prog}: {err}")))
        }
    }
}

fn launch_interactive_pi(state: &TuiState, role_profile: &RoleProfile) -> Result<String> {
    let Some(pi_prog) = find_pi_program() else {
        return Err(HarnessError::Runtime(format!(
            "pinned Pi {PINNED_PI_VERSION} was not found on PATH; use [o] for offline guarded session materialization"
        )));
    };

    let bridge_path = ensure_bridge_file(&state.state_dir)?;
    let store = SqliteStore::open(&state.state_dir)?;
    let pid = ProjectId::new(&state.project_id)?;
    let abs =
        fs::canonicalize(&state.workspace_dir).unwrap_or_else(|_| state.workspace_dir.clone());
    store.create_or_get_project(&ProjectRecord {
        id: pid.clone(),
        name: pid.as_str().to_string(),
        repo_path: abs.to_string_lossy().into_owned(),
        created_at: Utc::now(),
    })?;

    let run_id = RunId::new(format!(
        "run-pi-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ))?;
    store.create_run(&RunRecord {
        id: run_id.clone(),
        project_id: pid.clone(),
        plan_id: None,
        role: role_profile.role,
        status: RunStatus::Running,
        revision: 1,
        policy_revision: 0,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    })?;

    let rt = tokio::runtime::Runtime::new().map_err(|e| HarnessError::Runtime(e.to_string()))?;
    let outcome = rt.block_on(async {
        let policy = DefaultPolicyEngine::with_defaults()?;
        let registry = McpRegistry::load_embedded_defaults()?;
        let skills = load_skills_for_workspace(&state.workspace_dir)?;
        let session_id = SessionId::new(format!(
            "sess-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))?;
        let backend = WorkspaceFsBackend::new(
            &state.workspace_dir,
            SessionIdentity {
                project_id: pid.clone(),
                run_id: run_id.clone(),
                session_id: session_id.clone(),
                role: role_profile.role,
                ticket_id: None,
                policy_revision: 0,
            },
        )?;
        let gateway = Arc::new(McpGateway::new(
            registry.clone(),
            policy,
            backend,
            Redactor::new(),
        ));
        let registry_arc = Arc::new(registry);

        let factory = RoleSessionFactory::new(&bridge_path)?;
        let (mat, token) = factory.materialize_session(
            &gateway,
            &skills,
            role_profile,
            &pid,
            &run_id,
            &session_id,
            None,
            &state.workspace_dir,
            &state.state_dir,
            "http://127.0.0.1:0",
            &pi_prog,
            Vec::new(),
        )?;

        let (workflow_hooks, catalog_path): (
            Option<Arc<dyn WorkflowGatewayHooks>>,
            Option<PathBuf>,
        ) = if state.workflows_enabled {
            let wf_engine = NativeWorkflowEngine::new(
                pid.clone(),
                &state.workspace_dir,
                &state.state_dir,
                role_profile.role,
            )?;
            let cat_path = mat.agent_dir.join("workflow-catalog.json");
            let cat_bytes = serde_json::to_vec_pretty(&wf_engine.catalog_json())
                .map_err(|e| HarnessError::Validation(e.to_string()))?;
            fs::write(&cat_path, cat_bytes)
                .map_err(|e| HarnessError::Io(format!("write workflow-catalog.json: {e}")))?;
            let hooks: Arc<dyn WorkflowGatewayHooks> = Arc::new(LiveWorkflowHooks::new(wf_engine));
            (Some(hooks), Some(cat_path))
        } else {
            (None, None)
        };

        let server = GatewayHttpServer::start_with_extensions(
            gateway,
            registry_arc,
            token.clone(),
            None,
            workflow_hooks,
        )
        .await?;
        let gateway_url = server.base_url();

        let mut interactive_args: Vec<String> = Vec::new();
        let mut skip_next = false;
        for arg in &mat.launch_config.base_args {
            if skip_next {
                skip_next = false;
                continue;
            }
            if arg == "--mode" {
                skip_next = true;
                continue;
            }
            interactive_args.push(arg.clone());
        }

        let mut cmd = Command::new(&pi_prog);
        cmd.args(&interactive_args)
            .current_dir(&state.workspace_dir)
            .env("PI_CODING_AGENT_DIR", &mat.agent_dir)
            .env("HARNESS_GATEWAY_URL", &gateway_url)
            .env("HARNESS_SESSION_TOKEN", &token)
            .env("HARNESS_INTERACTIVE_ROLE", role_profile.role.as_str())
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        if let Some(ref cp) = catalog_path {
            cmd.env("HARNESS_WORKFLOW_CATALOG_PATH", cp);
        }

        let status = cmd
            .status()
            .map_err(|e| HarnessError::Runtime(format!("spawn {pi_prog}: {e}")))?;

        server.shutdown().await;
        Ok::<_, HarnessError>(status)
    });

    match outcome {
        Ok(status) => {
            let final_status = if status.success() {
                RunStatus::Completed
            } else {
                RunStatus::Failed
            };
            let _ = store.update_run_status_cas(&pid, &run_id, 1, final_status);
            Ok(format!(
                "Pi interactive session for {} exited with {}",
                role_profile.role, status
            ))
        }
        Err(err) => {
            let _ = store.update_run_status_cas(&pid, &run_id, 1, RunStatus::Failed);
            Err(err)
        }
    }
}

fn ensure_bridge_file(state_dir: &Path) -> Result<PathBuf> {
    let dir = state_dir.join("bridge");
    fs::create_dir_all(&dir).map_err(|e| HarnessError::Io(e.to_string()))?;
    let path = dir.join("harness-bridge.ts");
    fs::write(&path, EMBEDDED_BRIDGE_TS.as_bytes()).map_err(|e| HarnessError::Io(e.to_string()))?;
    Ok(path)
}

fn load_skills_for_workspace(workspace_dir: &Path) -> Result<SkillRegistry> {
    let dir = workspace_dir.join("skills");
    if dir.exists() {
        SkillRegistry::load_from_dir(&dir)
    } else {
        Ok(SkillRegistry::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("ohmyfave-tui-unit-{}", Uuid::new_v4()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_backend_renders_all_four_ohmyfave_tabs() {
        let tmp = TempDir::new();
        let mut state =
            TuiState::load("proj-tui", &tmp.0, &tmp.0.join("state"), None).expect("load tui state");
        for tab in TuiTab::ALL {
            state.active_tab = tab;
            let lines = render_snapshot_lines(&state, 100, 24).expect("render test backend");
            let joined = lines.join("\n");
            assert!(joined.contains("OhMyFAVE"), "banner missing on {tab:?}");
            assert!(
                joined.contains("Agent Launcher"),
                "tab bar missing on {tab:?}"
            );
        }
        state.next_role();
        assert_eq!(state.selected_role_idx, 1);
        state.prev_role();
        assert_eq!(state.selected_role_idx, 0);
        state.next_tab();
        assert_eq!(state.active_tab, TuiTab::Launcher);
        state.next_tab();
        assert_eq!(state.active_tab, TuiTab::DagTickets);
    }
}
