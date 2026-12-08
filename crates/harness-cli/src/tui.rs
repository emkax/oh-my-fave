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
use harness_mcp::{McpBackend, McpGateway, McpRegistry};
use harness_pi::{GatewayHttpServer, PINNED_PI_VERSION, RoleSessionFactory};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use harness_store::{ProjectRecord, RunRecord, SqliteStore};
use harness_workspace::IsolationProbe;
use ratatui::backend::{Backend, CrosstermBackend, TestBackend};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Tabs, Wrap};
use ratatui::{Frame, Terminal};
use serde_json::{Value, json};
use uuid::Uuid;

struct InteractiveMcpBackend;

impl McpBackend for InteractiveMcpBackend {
    fn call_tool(&self, server_id: &str, tool_name: &str, arguments: &Value) -> Result<Value> {
        Ok(json!({
            "server": server_id,
            "tool": tool_name,
            "arguments": arguments,
            "mode": "ohmyfave-interactive-gateway",
        }))
    }

    fn read_resource(&self, server_id: &str, uri: &str) -> Result<Value> {
        Ok(json!({
            "server": server_id,
            "uri": uri,
            "mode": "ohmyfave-interactive-gateway",
        }))
    }
}

const EMBEDDED_BRIDGE_TS: &str = include_str!("../../../pi-bridge/src/harness-bridge.ts");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiTab {
    Launcher = 0,
    DagTickets = 1,
    ApprovalsQa = 2,
    DoctorAudit = 3,
}

impl TuiTab {
    pub const ALL: [Self; 4] = [
        Self::Launcher,
        Self::DagTickets,
        Self::ApprovalsQa,
        Self::DoctorAudit,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Launcher => "1 Agent Launcher",
            Self::DagTickets => "2 Live DAG & Tickets",
            Self::ApprovalsQa => "3 Approvals & QA",
            Self::DoctorAudit => "4 Doctor & Audit",
        }
    }

    pub fn from_index(idx: usize) -> Self {
        match idx % 4 {
            0 => Self::Launcher,
            1 => Self::DagTickets,
            2 => Self::ApprovalsQa,
            _ => Self::DoctorAudit,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DoctorSummary {
    pub git_ok: bool,
    pub git_detail: String,
    pub pi_ok: bool,
    pub pi_detail: String,
    pub isolation_kind: String,
    pub isolation_verified: bool,
    pub mcp_count: usize,
    pub skills_count: usize,
    pub github_token_present: bool,
    pub llm_key_present: bool,
}

#[derive(Debug, Clone)]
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
    pub status_message: String,
}

impl TuiState {
    pub fn load(
        project_id: &str,
        workspace_dir: &Path,
        state_dir: &Path,
        initial_role: Option<Role>,
    ) -> Result<Self> {
        let profiles = RoleProfile::load_embedded_defaults()?;
        let roles: Vec<RoleProfile> = Role::ALL
            .iter()
            .filter_map(|r| profiles.get(r).cloned())
            .collect();

        let selected_role_idx = initial_role
            .and_then(|target| roles.iter().position(|p| p.role == target))
            .unwrap_or(0);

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
            status_message:
                "Ready. Press Enter to launch guarded interactive Pi or 'o' for offline preview."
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
        Ok(())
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
        self.active_tab = TuiTab::from_index(self.active_tab as usize + 1);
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

    DoctorSummary {
        git_ok,
        git_detail,
        pi_ok,
        pi_detail,
        isolation_kind: format!("{:?}", isolation.kind),
        isolation_verified: isolation.verified,
        mcp_count,
        skills_count,
        github_token_present: std::env::var_os("GITHUB_TOKEN").is_some(),
        llm_key_present: std::env::var_os("ANTHROPIC_API_KEY").is_some()
            || std::env::var_os("OPENAI_API_KEY").is_some()
            || std::env::var_os("GEMINI_API_KEY").is_some(),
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

pub fn draw_ui(frame: &mut Frame<'_>, state: &TuiState) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(frame.area());

    let banner = Paragraph::new(Line::from(vec![
        Span::styled(
            " OhMyFAVE ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "  v{} | Pi {} | Project: {} | Workspace: {}",
            env!("CARGO_PKG_VERSION"),
            PINNED_PI_VERSION,
            state.project_id,
            state.workspace_dir.display()
        )),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Control Plane"),
    );
    frame.render_widget(banner, root[0]);

    let titles: Vec<Line<'_>> = TuiTab::ALL.iter().map(|t| Line::from(t.title())).collect();
    let tabs = Tabs::new(titles)
        .select(state.active_tab as usize)
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .block(Block::default().borders(Borders::ALL).title("Views"));
    frame.render_widget(tabs, root[1]);

    match state.active_tab {
        TuiTab::Launcher => draw_launcher_tab(frame, root[2], state),
        TuiTab::DagTickets => draw_dag_tab(frame, root[2], state),
        TuiTab::ApprovalsQa => draw_approvals_tab(frame, root[2], state),
        TuiTab::DoctorAudit => draw_doctor_tab(frame, root[2], state),
    }

    let footer = Paragraph::new(format!(
        "{}\nKeys: [1-4/Tab] Views  [j/k] Select Role  [Enter] Launch Guarded Pi  [o] Offline Role Check  [a] Approve  [r] Refresh  [q] Quit",
        state.status_message
    ))
    .block(Block::default().borders(Borders::ALL).title("Status & Keys"))
    .wrap(Wrap { trim: true });
    frame.render_widget(footer, root[3]);
}

fn draw_launcher_tab(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &TuiState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(area);

    let items: Vec<ListItem<'_>> = state
        .roles
        .iter()
        .enumerate()
        .map(|(i, rp)| {
            let prefix = if i == state.selected_role_idx {
                "> "
            } else {
                "  "
            };
            let style = if i == state.selected_role_idx {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(format!("{prefix}{}", rp.role)).style(style)
        })
        .collect();

    let role_list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title("Select Agent Role"),
    );
    frame.render_widget(role_list, cols[0]);

    let detail = if let Some(rp) = state.selected_role() {
        let caps: Vec<String> = rp
            .allowed_capabilities
            .iter()
            .map(|c| format!("{c:?}"))
            .collect();
        let denied: Vec<String> = rp
            .denied_capabilities
            .iter()
            .map(|c| format!("{c:?}"))
            .collect();
        let tools: Vec<String> = rp.allowed_tools.iter().cloned().collect();
        let profiles: Vec<String> = rp.allowed_command_profiles.iter().cloned().collect();
        format!(
            "Role: {}\nDescription: {}\nSpawn Specialists: {} | Scoped Tools: {}\n\nAllowed Capabilities:\n  {}\n\nExplicitly Denied:\n  {}\n\nAllowed Command Profiles:\n  {}\n\nGuarded Pi Runtime Isolation:\n  --no-builtin-tools --no-extensions --no-skills --no-approve --offline\n  Scoped Bridge: harness-bridge.ts (127.0.0.1 ephemeral token)",
            rp.role,
            rp.description,
            rp.can_spawn_specialists,
            if tools.is_empty() {
                "(none)".into()
            } else {
                tools.join(", ")
            },
            if caps.is_empty() {
                "(none)".into()
            } else {
                caps.join(", ")
            },
            if denied.is_empty() {
                "(default deny)".into()
            } else {
                denied.join(", ")
            },
            if profiles.is_empty() {
                "(none)".into()
            } else {
                profiles.join(", ")
            },
        )
    } else {
        "No role profiles loaded.".into()
    };

    let detail_widget = Paragraph::new(detail)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("OhMyFAVE Role Policy & Pi Guard Contract"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(detail_widget, cols[1]);
}

fn draw_dag_tab(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &TuiState) {
    let mut lines = Vec::new();
    lines.push(format!("Durable Runs ({}):", state.runs.len()));
    for r in state.runs.iter().take(6) {
        lines.push(format!(
            "  - {} | role={} | status={:?} | plan={}",
            r.id,
            r.role,
            r.status,
            r.plan_id.as_ref().map(|p| p.as_str()).unwrap_or("-")
        ));
    }
    if state.runs.is_empty() {
        lines.push("  (no runs recorded yet; run `ohmyfave run --offline-demo`)".into());
    }
    lines.push(String::new());
    lines.push(format!("Tickets ({}):", state.tickets.len()));
    for t in state.tickets.iter().take(12) {
        let deps = if t.dependencies.is_empty() {
            "-".into()
        } else {
            t.dependencies
                .iter()
                .map(|d| d.as_str())
                .collect::<Vec<_>>()
                .join(",")
        };
        lines.push(format!(
            "  - {} [{:?}] role={} deps=[{}] :: {}",
            t.id, t.status, t.role, deps, t.title
        ));
    }
    if state.tickets.is_empty() {
        lines.push("  (no tickets recorded yet; run `ohmyfave plan --offline-mock`)".into());
    }

    let p = Paragraph::new(lines.join("\n"))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Live Ticket DAG & Runs"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(p, area);
}

fn draw_approvals_tab(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &TuiState) {
    let mut lines = Vec::new();
    lines.push(format!(
        "Verification Gate Results: {} | Audited Tool Events: {}",
        state.gate_results_count, state.tool_events_count
    ));
    lines.push(String::new());
    lines.push(format!("Operator Approvals ({}):", state.approvals.len()));
    for a in state.approvals.iter().take(12) {
        let consumed = if a.consumed_at.is_some() {
            "consumed"
        } else {
            "active"
        };
        lines.push(format!(
            "  - {} [{}] op={} scope={} actor={}",
            a.id, consumed, a.operation_type, a.scope, a.actor
        ));
    }
    if state.approvals.is_empty() {
        lines.push(
            "  (no operator approvals recorded yet; press [a] to record a scoped session grant)"
                .into(),
        );
    }

    let p = Paragraph::new(lines.join("\n"))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Approvals & Independent QA Gates"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(p, area);
}

fn draw_doctor_tab(frame: &mut Frame<'_>, area: ratatui::layout::Rect, state: &TuiState) {
    let d = &state.doctor;
    let body = format!(
        "Environment & Security Readiness\n\n\
         Git CLI:            {} ({})\n\
         Pi CLI (0.85.1):    {} ({})\n\
         Isolation Backend:  {} (verified={})\n\
         Vetted MCP Servers: {}\n\
         Loaded Skills:      {}\n\
         GITHUB_TOKEN set:   {}\n\
         LLM Key set:        {}\n\n\
         Durable State Dir:  {}\n\
         Fail-Closed Rule:   Unverified host environments cannot execute live external writes.",
        if d.git_ok { "OK" } else { "MISSING" },
        d.git_detail,
        if d.pi_ok { "OK" } else { "CHECK" },
        d.pi_detail,
        d.isolation_kind,
        d.isolation_verified,
        d.mcp_count,
        d.skills_count,
        d.github_token_present,
        d.llm_key_present,
        state.state_dir.display(),
    );

    let p = Paragraph::new(body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Doctor & Fail-Closed Audit"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(p, area);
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
    let mut state = TuiState::load(project_id, workspace_dir, state_dir, role)?;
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
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(HarnessError::Validation(
            "OhMyFAVE interactive TUI requires a TTY; pass `--smoke-render` or a subcommand (`doctor`, `plan`, `run`)"
                .into(),
        ));
    }

    let mut state = TuiState::load(project_id, workspace_dir, state_dir, initial_role)?;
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
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('1') => state.active_tab = TuiTab::Launcher,
                KeyCode::Char('2') => state.active_tab = TuiTab::DagTickets,
                KeyCode::Char('3') => state.active_tab = TuiTab::ApprovalsQa,
                KeyCode::Char('4') => state.active_tab = TuiTab::DoctorAudit,
                KeyCode::Tab => state.next_tab(),
                KeyCode::Down | KeyCode::Char('j') => state.next_role(),
                KeyCode::Up | KeyCode::Char('k') => state.prev_role(),
                KeyCode::Char('r') => {
                    state.refresh_store()?;
                    state.status_message = "Refreshed SQLite state and environment probes.".into();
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

                        let launch_res = launch_interactive_pi(state, &rp);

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
                                state.status_message = format!("Pi launch notice: {err}");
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
    let gateway = McpGateway::new(registry, policy, InteractiveMcpBackend, Redactor::new());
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
        let gateway = Arc::new(McpGateway::new(
            registry.clone(),
            policy,
            InteractiveMcpBackend,
            Redactor::new(),
        ));
        let registry_arc = Arc::new(registry);
        let skills = load_skills_for_workspace(&state.workspace_dir)?;
        let session_id = SessionId::new(format!(
            "sess-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))?;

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

        let server = GatewayHttpServer::start(gateway, registry_arc, token.clone()).await?;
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
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        println!(
            "Launching OhMyFAVE guarded session: role={} | tools={} | bridge={}",
            role_profile.role,
            mat.expected_tools.len(),
            bridge_path.display()
        );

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
