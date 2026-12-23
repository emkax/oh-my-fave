//! TUI state. `apply` folds agent events into a transcript; `on_key` turns
//! keys into edits or [`Action`]s that need the runtime. Rendering lives in
//! `view.rs` and reads this state only, so it can be snapshot-tested.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;
use serde_json::Value;

use super::editor::Editor;
use crate::agent::{AgentEvent, Approval, ApprovalSender, RunOutcome};
use crate::model::ThinkingLevel;
use crate::permission::Mode;
use crate::provider::StreamEvent;
use crate::runtime::{CommandInfo, Runtime};
use crate::tools::TodoItem;
use crate::types::{Content, Message, Usage};

const MAX_TOOL_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Ok,
    Error,
    Denied,
}

#[derive(Debug, Clone)]
pub struct ToolItem {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub status: ToolStatus,
    pub output: String,
    pub details: Option<Value>,
    pub started: Option<Instant>,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub enum ItemKind {
    User(String),
    Assistant {
        thinking: String,
        text: String,
        streaming: bool,
    },
    Tool(ToolItem),
    Notice {
        level: NoticeLevel,
        text: String,
    },
    /// Output of a slash command.
    Info(String),
}

/// Cached render: (width, version, expanded, lines).
pub type RenderCache = RefCell<Option<(u16, u64, bool, Vec<Line<'static>>)>>;

pub struct Item {
    pub kind: ItemKind,
    pub version: u64,
    pub cache: RenderCache,
}

impl Item {
    fn new(kind: ItemKind) -> Self {
        Self {
            kind,
            version: 0,
            cache: RefCell::new(None),
        }
    }

    /// Animated items are re-rendered every frame.
    pub fn is_live(&self) -> bool {
        matches!(
            &self.kind,
            ItemKind::Assistant {
                streaming: true,
                ..
            } | ItemKind::Tool(ToolItem {
                status: ToolStatus::Running,
                ..
            })
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct Header {
    pub provider: String,
    pub model_id: String,
    pub model_name: String,
    pub reasoning: bool,
    pub offline_model: bool,
    pub thinking: ThinkingLevel,
    pub mode: Mode,
    pub role: Option<String>,
    pub cwd: String,
    pub branch: Option<String>,
    pub session_name: Option<String>,
    pub session_saved: bool,
    pub context_window: u32,
    pub context_files: Vec<String>,
    pub skills: usize,
    pub templates: usize,
}

fn git_branch(cwd: &std::path::Path) -> Option<String> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        let head = d.join(".git").join("HEAD");
        if let Ok(s) = std::fs::read_to_string(&head) {
            return Some(match s.trim().strip_prefix("ref: refs/heads/") {
                Some(b) => b.to_string(),
                None => s.trim().chars().take(8).collect(),
            });
        }
        dir = d.parent();
    }
    None
}

pub fn short_path(p: &std::path::Path) -> String {
    let home = crate::settings::home_dir();
    match p.strip_prefix(&home) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        Ok(_) => "~".into(),
        Err(_) => p.display().to_string(),
    }
}

impl Header {
    pub fn from_runtime(rt: &Runtime) -> Self {
        Self {
            provider: rt.model.provider.clone(),
            model_id: rt.model.id.clone(),
            model_name: rt.model.name.clone(),
            reasoning: rt.model.reasoning,
            offline_model: rt.model.provider == "scripted",
            thinking: rt.thinking,
            mode: rt.mode(),
            role: rt.gate.role.as_ref().map(|r| r.name.clone()),
            cwd: short_path(&rt.cwd),
            branch: git_branch(&rt.cwd),
            session_name: rt.session.lock().ok().and_then(|s| s.name()),
            session_saved: rt.session_path().is_some(),
            context_window: rt.model.context_window,
            context_files: rt
                .context_files
                .iter()
                .map(|f| short_path(&f.path))
                .collect(),
            skills: rt.active_skills().len(),
            templates: rt.templates.len(),
        }
    }
}

pub struct PendingApproval {
    pub id: String,
    pub tool: String,
    pub summary: String,
    pub reason: String,
    pub preview: Option<String>,
    pub rule: String,
    pub args: Value,
    pub ready: bool,
    sender: Option<ApprovalSender>,
}

impl PendingApproval {
    pub fn is_ready(&self) -> bool {
        self.ready && self.sender.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Model,
    Session,
    Thinking,
    Mode,
    LoginProvider,
    LoginMethod,
    LogoutProvider,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginModalKind {
    ApiKey {
        provider: String,
        display_name: String,
        key_url: Option<String>,
        env_var: Option<String>,
    },
    CustomProvider {
        step: u8,
        name: String,
        base_url: String,
        api: String,
        model: String,
        api_key: String,
    },
    PkceManualCode {
        provider: String,
        display_name: String,
        auth_url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginModal {
    pub kind: LoginModalKind,
    pub input: String,
    pub masked: bool,
    pub show_secret: bool,
}

impl LoginModal {
    pub fn api_key(
        provider: impl Into<String>,
        display_name: impl Into<String>,
        key_url: Option<String>,
        env_var: Option<String>,
    ) -> Self {
        Self {
            kind: LoginModalKind::ApiKey {
                provider: provider.into(),
                display_name: display_name.into(),
                key_url,
                env_var,
            },
            input: String::new(),
            masked: true,
            show_secret: false,
        }
    }

    pub fn custom_provider() -> Self {
        Self {
            kind: LoginModalKind::CustomProvider {
                step: 0,
                name: String::new(),
                base_url: String::new(),
                api: "openai-completions".into(),
                model: String::new(),
                api_key: String::new(),
            },
            input: String::new(),
            masked: false,
            show_secret: false,
        }
    }

    pub fn title(&self) -> String {
        match &self.kind {
            LoginModalKind::ApiKey { display_name, .. } => format!("Connect {display_name}"),
            LoginModalKind::CustomProvider { step, .. } => {
                format!("Add Custom Provider ({}/5)", step + 1)
            }
            LoginModalKind::PkceManualCode { display_name, .. } => {
                format!("OAuth Login — {display_name}")
            }
        }
    }

    pub fn prompt_label(&self) -> &str {
        match &self.kind {
            LoginModalKind::ApiKey { .. } => "API Key:",
            LoginModalKind::CustomProvider { step, .. } => match step {
                0 => "Provider ID (e.g. my-proxy):",
                1 => "Base URL (e.g. https://api.example.com/v1):",
                2 => "API style (openai-completions or anthropic-messages):",
                3 => "Default model ID (optional, e.g. gpt-4.1):",
                _ => "API Key (optional, leave empty for local server):",
            },
            LoginModalKind::PkceManualCode { .. } => {
                "Paste redirect URL or authorization code (Esc to cancel):"
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct PickItem {
    pub label: String,
    pub detail: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub kind: PickerKind,
    pub title: String,
    pub items: Vec<PickItem>,
    pub filter: String,
    pub selected: usize,
}

impl Picker {
    pub fn new(
        kind: PickerKind,
        title: impl Into<String>,
        items: Vec<PickItem>,
        current: Option<&str>,
    ) -> Self {
        let selected = current
            .and_then(|c| items.iter().position(|i| i.value == c))
            .unwrap_or(0);
        Self {
            kind,
            title: title.into(),
            items,
            filter: String::new(),
            selected,
        }
    }

    pub fn visible(&self) -> Vec<&PickItem> {
        let f = self.filter.to_lowercase();
        self.items
            .iter()
            .filter(|i| {
                f.is_empty()
                    || i.label.to_lowercase().contains(&f)
                    || i.detail.to_lowercase().contains(&f)
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Submit(String),
    Abort,
    Quit,
    CycleMode,
    CycleThinking,
    OpenModelPicker,
    Picked(PickerKind, String),
    SubmitLogin(LoginModal),
    Redraw,
}

pub struct App {
    pub items: Vec<Item>,
    pub editor: Editor,
    pub header: Header,
    pub commands: Vec<CommandInfo>,
    pub running: bool,
    pub run_started: Option<Instant>,
    pub turn: u32,
    pub spinner: usize,
    pub usage: Usage,
    pub context_tokens: u64,
    pub queue: (Vec<String>, Vec<String>),
    pub todos: Vec<TodoItem>,
    pub approvals: VecDeque<PendingApproval>,
    pub picker: Option<Picker>,
    pub login_modal: Option<LoginModal>,
    pub scroll: usize,
    /// Largest useful scroll offset, written by the view.
    pub max_scroll: Cell<usize>,
    pub expand: bool,
    pub hint: Option<(String, Instant)>,
    pub palette_sel: usize,
    pub retry: Option<String>,
    pub compacting: bool,
    /// The session's tools, for card summaries when a transcript is reloaded.
    pub tools: Vec<std::sync::Arc<dyn crate::tools::Tool>>,
    last_ctrl_c: Option<Instant>,
    current_assistant: Option<usize>,
}

impl App {
    pub fn new(header: Header, commands: Vec<CommandInfo>) -> Self {
        Self {
            items: Vec::new(),
            editor: Editor::default(),
            header,
            commands,
            running: false,
            run_started: None,
            turn: 0,
            spinner: 0,
            usage: Usage::default(),
            context_tokens: 0,
            queue: (Vec::new(), Vec::new()),
            todos: Vec::new(),
            approvals: VecDeque::new(),
            picker: None,
            login_modal: None,
            scroll: 0,
            max_scroll: Cell::new(0),
            expand: false,
            hint: None,
            palette_sel: 0,
            retry: None,
            compacting: false,
            tools: crate::tools::builtin_tools(),
            last_ctrl_c: None,
            current_assistant: None,
        }
    }

    pub fn from_runtime(rt: &Runtime) -> Self {
        let mut app = Self::new(Header::from_runtime(rt), rt.commands());
        let msgs = rt.display_messages();
        app.editor.seed_history(
            msgs.iter()
                .filter(|m| m.role() == "user")
                .map(Message::plain_text),
        );
        app.tools = rt.tools.clone();
        app.load_messages(&msgs);
        app.sync(rt);
        app.todos = rt.ctx.todos.lock().map(|t| t.clone()).unwrap_or_default();
        app
    }

    pub fn sync(&mut self, rt: &Runtime) {
        self.header = Header::from_runtime(rt);
        self.commands = rt.commands();
        self.usage = rt.usage;
        self.context_tokens = rt.context_tokens();
    }

    pub fn clear_items(&mut self) {
        self.items.clear();
        self.current_assistant = None;
        self.scroll = 0;
        self.todos.clear();
    }

    pub fn reload(&mut self, rt: &Runtime) {
        self.clear_items();
        self.load_messages(&rt.display_messages());
        self.sync(rt);
    }

    fn push(&mut self, kind: ItemKind) -> usize {
        self.items.push(Item::new(kind));
        self.items.len() - 1
    }

    fn touch(&mut self, i: usize) {
        if let Some(it) = self.items.get_mut(i) {
            it.version += 1;
        }
    }

    pub fn notice(&mut self, level: NoticeLevel, text: impl Into<String>) {
        self.push(ItemKind::Notice {
            level,
            text: text.into(),
        });
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push(ItemKind::Info(text.into()));
    }

    pub fn set_hint(&mut self, text: impl Into<String>) {
        self.hint = Some((text.into(), Instant::now()));
    }

    pub fn invalidate(&mut self) {
        for it in &mut self.items {
            it.version += 1;
        }
    }

    /// Rebuilds the transcript from saved messages (resume, branch, switch).
    pub fn load_messages(&mut self, msgs: &[Message]) {
        let results: std::collections::HashMap<&str, &crate::types::ToolResultMessage> = msgs
            .iter()
            .filter_map(|m| match m {
                Message::ToolResult(r) => Some((r.tool_call_id.as_str(), r)),
                _ => None,
            })
            .collect();
        for m in msgs {
            match m {
                Message::User(_) => {
                    let text = m.plain_text();
                    if text.starts_with("<summary>") {
                        self.notice(
                            NoticeLevel::Info,
                            "Earlier context was compacted into a summary.",
                        );
                    } else {
                        self.push(ItemKind::User(text));
                    }
                }
                Message::Assistant(a) => {
                    let thinking = thinking_text(&a.content);
                    let text = a.text();
                    if !text.is_empty() || !thinking.is_empty() {
                        self.push(ItemKind::Assistant {
                            thinking,
                            text,
                            streaming: false,
                        });
                    }
                    for tc in a.tool_calls() {
                        let r = results.get(tc.id.as_str());
                        let summary = self
                            .tools
                            .iter()
                            .find(|t| t.name() == tc.name)
                            .map_or_else(|| tc.name.clone(), |t| t.summary(&tc.arguments));
                        self.push(ItemKind::Tool(ToolItem {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            summary,
                            status: match r {
                                None => ToolStatus::Error,
                                Some(r) if r.is_error => denied_or_error(&r.text()),
                                Some(_) => ToolStatus::Ok,
                            },
                            output: r
                                .map(|r| r.text())
                                .unwrap_or_else(|| "(no result recorded)".into()),
                            details: r.and_then(|r| r.details.clone()),
                            started: None,
                            duration: None,
                        }));
                    }
                    if let Some(err) = &a.error_message {
                        self.notice(NoticeLevel::Error, err.clone());
                    }
                }
                Message::ToolResult(_) => {}
            }
        }
    }

    pub fn start_run(&mut self) {
        self.running = true;
        self.run_started = Some(Instant::now());
        self.turn = 0;
        self.scroll = 0;
        self.retry = None;
    }

    pub fn finish_run(&mut self, out: &RunOutcome) {
        self.running = false;
        self.current_assistant = None;
        self.retry = None;
        self.compacting = false;
        self.queue = (Vec::new(), Vec::new());
        for it in &mut self.items {
            match &mut it.kind {
                ItemKind::Assistant { streaming, .. } if *streaming => {
                    *streaming = false;
                    it.version += 1;
                }
                ItemKind::Tool(t) if t.status == ToolStatus::Running => {
                    t.status = ToolStatus::Error;
                    t.output = "Interrupted.".into();
                    it.version += 1;
                }
                _ => {}
            }
        }
        // Approvals that never got answered were denied by the loop.
        self.approvals.clear();
        let secs = self
            .run_started
            .map(|s| s.elapsed().as_secs_f32())
            .unwrap_or(0.0);
        if out.error.is_none() && !out.aborted && out.turns > 1 {
            self.set_hint(format!(
                "Done in {secs:.1}s · {} turns · ${:.4}",
                out.turns, out.usage.cost.total
            ));
        }
    }

    pub fn tick(&mut self) {
        self.spinner = self.spinner.wrapping_add(1);
        if self
            .hint
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(4))
        {
            self.hint = None;
        }
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.items
            .iter()
            .rposition(|it| matches!(&it.kind, ItemKind::Tool(t) if t.id == id))
    }

    pub fn apply(&mut self, e: AgentEvent) {
        match e {
            AgentEvent::AgentStart => self.running = true,
            AgentEvent::TurnStart { turn } => self.turn = turn,
            AgentEvent::MessageStart { message } => match message {
                Message::User(_) => {
                    let text = message.plain_text();
                    self.push(ItemKind::User(text.clone()));
                    // A delivered queued message leaves the queue strip.
                    self.queue.0.retain(|q| *q != text);
                    self.queue.1.retain(|q| *q != text);
                }
                Message::Assistant(_) => {
                    let i = self.push(ItemKind::Assistant {
                        thinking: String::new(),
                        text: String::new(),
                        streaming: true,
                    });
                    self.current_assistant = Some(i);
                }
                Message::ToolResult(_) => {}
            },
            AgentEvent::Stream { event, .. } => {
                let Some(i) = self.current_assistant else {
                    return;
                };
                if let Some(ItemKind::Assistant { thinking, text, .. }) =
                    self.items.get_mut(i).map(|it| &mut it.kind)
                {
                    match event {
                        StreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
                        StreamEvent::ThinkingDelta { delta, .. } => thinking.push_str(&delta),
                        _ => return,
                    }
                }
                self.touch(i);
            }
            AgentEvent::MessageEnd {
                message: Message::Assistant(a),
            } => {
                self.usage.add(&a.usage);
                let ctx = a.usage.context_tokens();
                if ctx > 0 {
                    self.context_tokens = ctx;
                }
                let text = a.text();
                let thinking = thinking_text(&a.content);
                if let Some(i) = self.current_assistant.take() {
                    if text.is_empty() && thinking.is_empty() {
                        if i == self.items.len() - 1 {
                            self.items.pop();
                        }
                    } else if let Some(it) = self.items.get_mut(i) {
                        it.kind = ItemKind::Assistant {
                            thinking,
                            text,
                            streaming: false,
                        };
                        it.version += 1;
                    }
                }
                if let Some(err) = a.error_message {
                    self.notice(NoticeLevel::Error, err);
                }
            }
            AgentEvent::MessageEnd { .. } => {}
            AgentEvent::ToolExecutionStart { call, summary } => {
                self.push(ItemKind::Tool(ToolItem {
                    id: call.id,
                    name: call.name,
                    summary,
                    status: ToolStatus::Running,
                    output: String::new(),
                    details: None,
                    started: Some(Instant::now()),
                    duration: None,
                }));
            }
            AgentEvent::ToolExecutionUpdate {
                call_id, partial, ..
            } => {
                if let Some(i) = self.tool_index(&call_id) {
                    if let ItemKind::Tool(t) = &mut self.items[i].kind {
                        t.output.push_str(&partial);
                        if t.output.len() > MAX_TOOL_OUTPUT {
                            let mut cut = t.output.len() - MAX_TOOL_OUTPUT / 2;
                            while !t.output.is_char_boundary(cut) {
                                cut += 1;
                            }
                            t.output.drain(..cut);
                        }
                    }
                    self.touch(i);
                }
            }
            AgentEvent::ToolExecutionEnd { call, result } => {
                let text = result.text();
                if (call.name == "todo" || call.name == "plan")
                    && let Some(list) = result.details.as_ref().and_then(|d| d.get("todos"))
                    && let Ok(t) = serde_json::from_value::<Vec<TodoItem>>(list.clone())
                {
                    self.todos = t;
                }
                let i = self.tool_index(&call.id).unwrap_or_else(|| {
                    self.push(ItemKind::Tool(ToolItem {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        summary: call.name.clone(),
                        status: ToolStatus::Running,
                        output: String::new(),
                        details: None,
                        started: None,
                        duration: None,
                    }))
                });
                if let ItemKind::Tool(t) = &mut self.items[i].kind {
                    t.status = if result.is_error {
                        denied_or_error(&text)
                    } else {
                        ToolStatus::Ok
                    };
                    t.output = text;
                    t.details = result.details;
                    t.duration = t.started.map(|s| s.elapsed());
                }
                self.touch(i);
            }
            AgentEvent::PermissionRequest {
                id,
                call,
                summary,
                reason,
                preview,
                suggested_rule,
            } => {
                let entry = self.approval_entry(&id);
                entry.tool = call.name;
                entry.args = call.arguments;
                entry.summary = summary;
                entry.reason = reason;
                entry.preview = preview;
                entry.rule = suggested_rule;
                entry.ready = true;
            }
            AgentEvent::PermissionResolved { id, .. } => self.approvals.retain(|a| a.id != id),
            AgentEvent::TurnEnd { .. } => {}
            AgentEvent::QueueUpdate {
                steering,
                follow_up,
            } => self.queue = (steering, follow_up),
            AgentEvent::AutoRetryStart {
                attempt,
                max_attempts,
                delay_ms,
                error,
            } => {
                self.retry = Some(format!(
                    "retry {attempt}/{max_attempts} in {:.0}s",
                    delay_ms as f64 / 1000.0
                ));
                self.notice(NoticeLevel::Warn, format!("{error} — retrying"));
            }
            AgentEvent::AutoRetryEnd { .. } => self.retry = None,
            AgentEvent::AutoCompactionStart { .. } => self.compacting = true,
            AgentEvent::AutoCompactionEnd {
                tokens_before,
                error,
                ..
            } => {
                self.compacting = false;
                match error {
                    Some(e) => self.notice(NoticeLevel::Warn, format!("Compaction failed: {e}")),
                    None => self.notice(
                        NoticeLevel::Info,
                        format!(
                            "Compacted {} of context into a summary to stay within the window.",
                            fmt_tokens(tokens_before)
                        ),
                    ),
                }
            }
            AgentEvent::Notice { level, message } => {
                let level = match level {
                    "error" => NoticeLevel::Error,
                    "warning" | "warn" => NoticeLevel::Warn,
                    _ => NoticeLevel::Info,
                };
                self.notice(level, message);
            }
            AgentEvent::AgentEnd { aborted, error, .. } => {
                if aborted {
                    self.notice(NoticeLevel::Warn, "Stopped.");
                } else if let Some(e) = error
                    && !e.contains("max_turns")
                    && !e.contains("stop controller")
                {
                    self.notice(NoticeLevel::Error, e);
                }
            }
            AgentEvent::AgentSettled { .. } => self.running = false,
            AgentEvent::Verification {
                status,
                round,
                summary,
            } => {
                use crate::agent::CompletionStatus as S;
                let level = match status {
                    S::Verified | S::NoChanges => NoticeLevel::Info,
                    S::Failed => NoticeLevel::Error,
                    _ => NoticeLevel::Warn,
                };
                // Stops already arrive as a notice.
                if !matches!(status, S::NoChanges | S::Stopped) {
                    let r = if round > 0 {
                        format!(" (round {round})")
                    } else {
                        String::new()
                    };
                    self.notice(
                        level,
                        format!(
                            "Verification {}{r}: {summary}",
                            status.as_str().replace('_', " ")
                        ),
                    );
                }
            }
        }
    }

    fn approval_entry(&mut self, id: &str) -> &mut PendingApproval {
        let pos = match self.approvals.iter().position(|a| a.id == id) {
            Some(p) => p,
            None => {
                self.approvals.push_back(PendingApproval {
                    id: id.to_string(),
                    tool: String::new(),
                    summary: String::new(),
                    reason: String::new(),
                    preview: None,
                    rule: String::new(),
                    args: Value::Null,
                    ready: false,
                    sender: None,
                });
                self.approvals.len() - 1
            }
        };
        &mut self.approvals[pos]
    }

    pub fn add_approval_sender(&mut self, id: String, tx: ApprovalSender) {
        self.approval_entry(&id).sender = Some(tx);
    }

    pub fn current_approval(&self) -> Option<&PendingApproval> {
        self.approvals.iter().find(|a| a.is_ready())
    }

    fn answer(&mut self, a: Approval) {
        if let Some(pos) = self.approvals.iter().position(PendingApproval::is_ready)
            && let Some(mut p) = self.approvals.remove(pos)
        {
            if let Some(tx) = p.sender.take() {
                let _ = tx.send(a);
            }
            if a == Approval::Always {
                self.set_hint(format!("Always allowing {} for this session", p.rule));
            }
        }
    }

    /// Restores queued messages into the editor after an abort.
    pub fn restore_queued(&mut self, steering: Vec<String>, follow_up: Vec<String>) {
        let mut all: Vec<String> = steering.into_iter().chain(follow_up).collect();
        if !self.editor.is_empty() {
            all.push(self.editor.text().to_string());
        }
        if !all.is_empty() {
            self.editor.set(&all.join("\n"));
        }
        self.queue = (Vec::new(), Vec::new());
    }

    pub fn palette_matches(&self) -> Vec<&CommandInfo> {
        let text = self.editor.text();
        let Some(q) = text.strip_prefix('/') else {
            return Vec::new();
        };
        if q.contains(char::is_whitespace) || self.running {
            return Vec::new();
        }
        let mut starts: Vec<&CommandInfo> = self
            .commands
            .iter()
            .filter(|c| c.name.starts_with(q))
            .collect();
        let contains = self
            .commands
            .iter()
            .filter(|c| !c.name.starts_with(q) && c.name.contains(q));
        starts.extend(contains);
        starts
    }

    fn scroll_by(&mut self, delta: isize) {
        let max = self.max_scroll.get();
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
    }

    pub fn on_paste(&mut self, s: &str) {
        if let Some(m) = &mut self.login_modal {
            m.input.push_str(s.trim());
        } else if let Some(p) = &mut self.picker {
            p.filter.push_str(s.trim());
            p.selected = 0;
        } else if self.current_approval().is_none() {
            self.editor.insert_str(s);
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Option<Action> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);

        if ctrl && k.code == KeyCode::Char('c') {
            if self.running {
                return Some(Action::Abort);
            }
            if !self.editor.is_empty() || self.picker.is_some() || self.login_modal.is_some() {
                self.editor.clear();
                self.picker = None;
                self.login_modal = None;
                return Some(Action::Redraw);
            }
            if self
                .last_ctrl_c
                .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
            {
                return Some(Action::Quit);
            }
            self.last_ctrl_c = Some(Instant::now());
            self.set_hint("Press Ctrl+C again to exit");
            return Some(Action::Redraw);
        }

        // Permission dialog has the keyboard while it is open.
        if self.current_approval().is_some() {
            match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.answer(Approval::Once)
                }
                KeyCode::Char('a') | KeyCode::Char('A') => self.answer(Approval::Always),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.answer(Approval::Deny)
                }
                _ => {}
            }
            return Some(Action::Redraw);
        }

        if let Some(m) = &mut self.login_modal {
            match k.code {
                KeyCode::Esc => {
                    self.login_modal = None;
                    return Some(Action::Redraw);
                }
                KeyCode::Tab if m.masked => {
                    m.show_secret = !m.show_secret;
                    return Some(Action::Redraw);
                }
                KeyCode::Backspace => {
                    m.input.pop();
                    return Some(Action::Redraw);
                }
                KeyCode::Char('u') if ctrl => {
                    m.input.clear();
                    return Some(Action::Redraw);
                }
                KeyCode::Enter => {
                    if let LoginModalKind::CustomProvider {
                        step,
                        name,
                        base_url,
                        api,
                        model,
                        api_key,
                    } = &mut m.kind
                    {
                        let val = m.input.trim().to_string();
                        match *step {
                            0 => {
                                if val.is_empty() {
                                    return Some(Action::Redraw);
                                }
                                *name = val;
                                m.input.clear();
                                *step = 1;
                                return Some(Action::Redraw);
                            }
                            1 => {
                                if val.is_empty() {
                                    return Some(Action::Redraw);
                                }
                                *base_url = val;
                                m.input = api.clone();
                                *step = 2;
                                return Some(Action::Redraw);
                            }
                            2 => {
                                *api = if val.is_empty() {
                                    "openai-completions".into()
                                } else {
                                    val
                                };
                                m.input.clear();
                                *step = 3;
                                return Some(Action::Redraw);
                            }
                            3 => {
                                *model = val;
                                m.input.clear();
                                m.masked = true;
                                m.show_secret = false;
                                *step = 4;
                                return Some(Action::Redraw);
                            }
                            _ => {
                                *api_key = val;
                                let finished = self.login_modal.take().unwrap();
                                return Some(Action::SubmitLogin(finished));
                            }
                        }
                    }
                    let finished = self.login_modal.take().unwrap();
                    return Some(Action::SubmitLogin(finished));
                }
                KeyCode::Char(c) if !ctrl => {
                    m.input.push(c);
                    return Some(Action::Redraw);
                }
                _ => return Some(Action::Redraw),
            }
        }

        if let Some(p) = &mut self.picker {
            let n = p.visible().len();
            match k.code {
                KeyCode::Esc => self.picker = None,
                KeyCode::Up => {
                    p.selected = p.selected.checked_sub(1).unwrap_or(n.saturating_sub(1))
                }
                KeyCode::Down | KeyCode::Tab => {
                    p.selected = if n == 0 { 0 } else { (p.selected + 1) % n }
                }
                KeyCode::Backspace => {
                    p.filter.pop();
                    p.selected = 0;
                }
                KeyCode::Enter => {
                    let kind = p.kind;
                    let v = p.visible().get(p.selected).map(|i| i.value.clone());
                    self.picker = None;
                    return v.map(|v| Action::Picked(kind, v)).or(Some(Action::Redraw));
                }
                KeyCode::Char(c) if !ctrl => {
                    p.filter.push(c);
                    p.selected = 0;
                }
                _ => {}
            }
            return Some(Action::Redraw);
        }

        let palette = self.palette_matches().len();
        match k.code {
            KeyCode::Esc if self.running => return Some(Action::Abort),
            KeyCode::Esc => {
                if !self.editor.is_empty() && palette > 0 {
                    self.editor.clear();
                }
            }
            KeyCode::Char('d') if ctrl && self.editor.is_empty() && !self.running => {
                return Some(Action::Quit);
            }
            KeyCode::BackTab => return Some(Action::CycleMode),
            KeyCode::Char('t') if ctrl => return Some(Action::CycleThinking),
            KeyCode::Char('l') if ctrl => return Some(Action::OpenModelPicker),
            KeyCode::Char('o') if ctrl => {
                self.expand = !self.expand;
                self.invalidate();
                self.set_hint(if self.expand {
                    "Showing full tool output and thinking"
                } else {
                    "Collapsed tool output"
                });
            }
            KeyCode::PageUp => self.scroll_by(10),
            KeyCode::PageDown => self.scroll_by(-10),
            KeyCode::Up if shift => self.scroll_by(3),
            KeyCode::Down if shift => self.scroll_by(-3),
            KeyCode::Home if ctrl => self.scroll = self.max_scroll.get(),
            KeyCode::End if ctrl => self.scroll = 0,
            KeyCode::Up if palette > 0 => {
                self.palette_sel = self.palette_sel.checked_sub(1).unwrap_or(palette - 1)
            }
            KeyCode::Down if palette > 0 => self.palette_sel = (self.palette_sel + 1) % palette,
            KeyCode::Tab if palette > 0 => {
                let name = self.palette_matches()[self.palette_sel.min(palette - 1)]
                    .name
                    .clone();
                self.editor.set(&format!("/{name} "));
                self.palette_sel = 0;
            }
            KeyCode::Enter if shift || alt => self.editor.newline(),
            KeyCode::Char('j') if ctrl => self.editor.newline(),
            KeyCode::Enter => {
                if self.editor.text().ends_with('\\')
                    && self.editor.cursor() == self.editor.text().len()
                {
                    self.editor.backspace();
                    self.editor.newline();
                    return Some(Action::Redraw);
                }
                // Enter on a partial command name runs the highlighted command.
                if palette > 0 {
                    let typed = self.editor.text().trim_start_matches('/').to_string();
                    let m = self.palette_matches();
                    let exact = m.iter().any(|c| c.name == typed);
                    if !exact {
                        let name = m[self.palette_sel.min(palette - 1)].name.clone();
                        self.editor.set(&format!("/{name}"));
                    }
                }
                self.palette_sel = 0;
                let text = self.editor.take();
                if text.trim().is_empty() {
                    return Some(Action::Redraw);
                }
                self.scroll = 0;
                return Some(Action::Submit(text.trim_end().to_string()));
            }
            KeyCode::Backspace if alt || ctrl => self.editor.delete_word_back(),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            KeyCode::Left if alt || ctrl => self.editor.word_left(),
            KeyCode::Right if alt || ctrl => self.editor.word_right(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Up => self.editor.up(),
            KeyCode::Down => self.editor.down(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            KeyCode::Char('a') if ctrl => self.editor.home(),
            KeyCode::Char('e') if ctrl => self.editor.end(),
            KeyCode::Char('w') if ctrl => self.editor.delete_word_back(),
            KeyCode::Char('u') if ctrl => self.editor.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.editor.kill_to_end(),
            KeyCode::Char('b') if alt => self.editor.word_left(),
            KeyCode::Char('f') if alt => self.editor.word_right(),
            KeyCode::Char(c) if !ctrl => {
                self.editor.insert_char(c);
                self.palette_sel = 0;
            }
            _ => return None,
        }
        Some(Action::Redraw)
    }
}

fn thinking_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Thinking { thinking, .. } if !thinking.is_empty() => Some(thinking.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn denied_or_error(text: &str) -> ToolStatus {
    if text.starts_with("Permission denied") || text.starts_with("The user declined") {
        ToolStatus::Denied
    } else {
        ToolStatus::Error
    }
}

pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.2}M", n as f64 / 1_000_000.0),
    }
}
