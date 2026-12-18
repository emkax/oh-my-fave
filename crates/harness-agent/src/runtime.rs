//! Runtime: one agent session with everything wired together. Loads
//! settings, models, API keys, context files, skills and prompt templates;
//! keeps the session file in step with the conversation; compacts the
//! context automatically; and handles slash commands. The interactive TUI,
//! print mode and RPC mode all drive this type.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::abort::AbortSignal;
use crate::agent::{
    Agent, AgentConfig, AgentEvent, ApprovalSender, CompactionOutcome, ContextHook, MessageSink,
    Queues, RunHandles, RunOutcome,
};
use crate::compaction::{self, context_tokens, should_compact};
use crate::context::{ContextFile, PromptInputs, build_system_prompt, load_context_files};
use crate::error::{AgentError, Result};
use crate::model::{ModelInfo, ModelRegistry, ThinkingLevel};
use crate::permission::{Gate, Mode, RoleProfile, Rule};
use crate::provider::{Provider, create_provider};
use crate::redact::Redactor;
use crate::resources::{
    PromptTemplate, Skill, expand_template, load_skills, load_templates, resource_dirs,
};
use crate::session::{EntryData, Session, list_sessions, sessions_dir};
use crate::settings::{Settings, resolve_api_key, secret_env_names};
use crate::tools::{Tool, ToolContext, builtin_tools};
use crate::types::{Content, Message, Usage};

/// How to start a runtime. `None` fields fall back to settings.
#[derive(Clone, Default)]
pub struct RuntimeOptions {
    pub cwd: PathBuf,
    pub agent_dir: Option<PathBuf>,
    /// `provider/model` or a model id.
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub mode: Option<Mode>,
    pub role: Option<String>,
    /// Do not write a session file.
    pub no_session: bool,
    /// Continue the most recent session for this folder.
    pub continue_last: bool,
    /// Open this session file.
    pub session_path: Option<PathBuf>,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<String>,
    /// Only expose these tools (by name).
    pub tools: Option<Vec<String>>,
    pub allow_rules: Vec<String>,
    /// Use this provider instead of building one from the model (tests).
    pub provider_override: Option<Arc<dyn Provider>>,
    /// Skip AGENTS.md / CLAUDE.md discovery.
    pub no_context_files: bool,
    /// Store and look up sessions here instead of `<agent_dir>/sessions/<cwd>`.
    pub session_dir: Option<PathBuf>,
    /// Ignore project-local `.ohmyfave/` settings, skills and prompts (Pi's `--no-approve`).
    pub no_project_config: bool,
    /// Skip skills and prompt templates entirely.
    pub no_resources: bool,
}

/// One slash command (built-in, prompt template or skill).
#[derive(Debug, Clone, PartialEq)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    /// builtin | prompt | skill | workflow
    pub source: &'static str,
    pub path: Option<PathBuf>,
}

/// Bundled OhMyFAVE engineering workflows & control commands forwarded to `ohmyfave workflows`.
/// None start with `co` or `he` so built-in `/co*` and `/he*` autocomplete prefixes stay unchanged.
pub const WORKFLOW_BRIDGE_COMMANDS: &[(&str, &str)] = &[
    (
        "workflows",
        "List bundled engineering workflows (via ohmyfave CLI)",
    ),
    (
        "workflow-status",
        "Inspect latest or specific workflow run status",
    ),
    (
        "workflow-approve",
        "Approve a paused workflow run: /workflow-approve <run-id>",
    ),
    (
        "workflow-resume",
        "Resume a paused workflow run: /workflow-resume <run-id>",
    ),
    (
        "workflow-cancel",
        "Cancel a workflow run: /workflow-cancel <run-id> [reason]",
    ),
    ("onboard", "Workflow: inspect repository & architecture"),
    (
        "plan",
        "Workflow: generate PM requirements, contracts, and DAG",
    ),
    (
        "feature",
        "Workflow: structured feature implementation pipeline",
    ),
    (
        "implement",
        "Workflow: implement an approved feature or ticket",
    ),
    ("debug", "Workflow: structured root-cause investigation"),
    ("fix", "Workflow alias for /debug"),
    ("test", "Workflow: run & verify repository test suite"),
    ("review", "Workflow: read-only multi-aspect code review"),
    ("review-loop", "Workflow: bounded review/repair loop"),
    ("optimize", "Workflow: benchmark & optimize hot paths"),
    ("refactor", "Workflow: safe structural refactoring"),
    ("audit", "Workflow: read-only security & dependency audit"),
    ("design", "Workflow: architecture & interface design"),
    (
        "sync-project",
        "Workflow: reconcile GitHub Issues / Project v2",
    ),
    ("release", "Workflow: pre-release verification & packaging"),
    ("ship", "Workflow alias for /release"),
    ("document", "Workflow: generate/update documentation"),
];

pub const BUILTIN_COMMANDS: &[(&str, &str)] = &[
    ("help", "Show commands and keys"),
    ("model", "Show or switch the model: /model provider/id"),
    ("models", "List available models"),
    (
        "thinking",
        "Set thinking level: off, minimal, low, medium, high, xhigh",
    ),
    ("mode", "Set permission mode: plan, ask, auto-edit, yolo"),
    ("role", "Restrict writes to a harness role, or /role none"),
    (
        "allow",
        "Always allow matching calls, e.g. /allow bash(cargo test*)",
    ),
    ("rules", "List always-allow rules"),
    ("compact", "Summarize old context now, with optional focus"),
    ("new", "Start a new session"),
    (
        "resume",
        "List sessions for this folder, or /resume <n|id> to open one",
    ),
    (
        "fork",
        "Copy the conversation into a new session (optionally before message <n>)",
    ),
    (
        "branch",
        "Go back to before user message <n> and continue from there",
    ),
    ("tree", "Show the session tree"),
    ("name", "Name this session"),
    ("export", "Export the session to Markdown"),
    ("session", "Show session file, tokens and cost"),
    ("todo", "Show the agent's todo list"),
    ("context", "Show loaded context files, skills and templates"),
    ("copy", "Print the last assistant reply"),
    ("clear", "Clear the screen (TUI)"),
    ("quit", "Exit"),
];

/// What a slash command asked the caller to do.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandResult {
    /// Show this text to the user.
    Info(String),
    /// Send this text to the model as the user's prompt.
    Prompt(String),
    Quit,
    Clear,
}

pub struct Runtime {
    pub settings: Settings,
    pub registry: ModelRegistry,
    pub agent_dir: PathBuf,
    pub cwd: PathBuf,
    pub model: ModelInfo,
    pub thinking: ThinkingLevel,
    pub provider: Arc<dyn Provider>,
    provider_override: bool,
    pub tools: Vec<Arc<dyn Tool>>,
    pub ctx: ToolContext,
    pub gate: Arc<Gate>,
    pub queues: Arc<Queues>,
    pub session: Arc<Mutex<Session>>,
    pub context_files: Vec<ContextFile>,
    pub skills: Vec<Skill>,
    pub templates: Vec<PromptTemplate>,
    pub system_prompt: String,
    custom_prompt: Option<String>,
    append_prompt: Option<String>,
    pub usage: Usage,
    pub auto_compaction: bool,
    pub is_running: bool,
    sessions_root: PathBuf,
}

impl Runtime {
    pub fn new(opts: RuntimeOptions) -> Result<Self> {
        let cwd = std::fs::canonicalize(&opts.cwd).map_err(|e| {
            AgentError::Config(format!("working directory {}: {e}", opts.cwd.display()))
        })?;
        let agent_dir = opts
            .agent_dir
            .clone()
            .unwrap_or_else(crate::settings::agent_dir);
        let settings = if opts.no_project_config {
            Settings::load(&agent_dir, Path::new("/nonexistent-ohmyfave-project"))?
        } else {
            Settings::load(&agent_dir, &cwd)?
        };
        let registry = ModelRegistry::load(&agent_dir)?;
        let spec = opts.model.clone().or_else(|| {
            match (&settings.default_provider, &settings.default_model) {
                (Some(p), Some(m)) => Some(format!("{p}/{m}")),
                (None, Some(m)) => Some(m.clone()),
                _ => None,
            }
        });
        let model = match spec {
            Some(s) => registry.find(&s)?,
            None => default_model(&registry, &agent_dir),
        };
        let thinking = opts.thinking.unwrap_or(settings.default_thinking_level);
        let provider_override = opts.provider_override.is_some();
        let provider = match opts.provider_override.clone() {
            Some(p) => p,
            None => build_provider(&registry, &model, &agent_dir)?,
        };

        let mut tools = builtin_tools();
        if let Some(only) = &opts.tools {
            tools.retain(|t| only.iter().any(|n| n == t.name()));
        }
        let secrets = secret_env_names(&registry);
        let mut ctx = ToolContext::new(&cwd);
        ctx.redactor = Arc::new(Redactor::from_env(&secrets));
        ctx.secret_env = Arc::new(secrets);
        if let Some(sh) = &settings.shell_path {
            ctx.shell = sh.clone();
        }
        let role = match opts.role.as_deref() {
            None | Some("") | Some("none") => None,
            Some(r) => Some(RoleProfile::load(r, &cwd).ok_or_else(|| {
                AgentError::Config(format!(
                    "unknown role '{r}' ({})",
                    RoleProfile::BUILTIN_NAMES.join(", ")
                ))
            })?),
        };
        let gate = Gate::new(opts.mode.unwrap_or(settings.permission_mode), &cwd)
            .with_role(role)
            .with_allowed_dirs(settings.allowed_dirs.clone());
        for r in &opts.allow_rules {
            gate.add_rule(Rule::parse(r)?);
        }

        let dir = opts
            .session_dir
            .clone()
            .unwrap_or_else(|| sessions_dir(&agent_dir, &cwd));
        let session = if opts.no_session {
            Session::in_memory(&cwd)
        } else if let Some(p) = &opts.session_path {
            Session::open(p)?
        } else if opts.continue_last {
            match list_sessions(&dir).first() {
                Some(info) => Session::open(&info.path)?,
                None => Session::create(&dir, &cwd)?,
            }
        } else {
            Session::create(&dir, &cwd)?
        };
        let context_files = if opts.no_context_files {
            Vec::new()
        } else {
            load_context_files(&agent_dir, &cwd)
        };
        let dirs = |kind: &str| {
            let mut d = resource_dirs(&agent_dir, &cwd, kind);
            if opts.no_project_config {
                d.truncate(1);
            }
            d
        };
        let (skills, templates) = if opts.no_resources {
            (Vec::new(), Vec::new())
        } else {
            (
                load_skills(&dirs("skills")),
                load_templates(&dirs("prompts")),
            )
        };
        let mut rt = Self {
            settings,
            registry,
            agent_dir,
            cwd,
            model,
            thinking,
            provider,
            provider_override,
            tools,
            ctx,
            gate: Arc::new(gate),
            queues: Arc::new(Queues::default()),
            session: Arc::new(Mutex::new(session)),
            context_files,
            skills,
            templates,
            system_prompt: String::new(),
            custom_prompt: opts.system_prompt,
            append_prompt: opts.append_system_prompt,
            usage: Usage::default(),
            auto_compaction: true,
            is_running: false,
            sessions_root: dir,
        };
        rt.auto_compaction = rt.settings.compaction.enabled;
        rt.rebuild_prompt();
        rt.usage = rt.session_usage();
        Ok(rt)
    }

    pub fn rebuild_prompt(&mut self) {
        let specs: Vec<_> = self
            .tools
            .iter()
            .map(|t| crate::tools::spec(t.as_ref()))
            .collect();
        self.system_prompt = build_system_prompt(&PromptInputs {
            cwd: &self.cwd,
            tools: &specs,
            context_files: &self.context_files,
            skills: &self.skills,
            mode: self.gate.mode,
            role: self.gate.role.as_ref(),
            custom: self.custom_prompt.as_deref(),
            append: self.append_prompt.as_deref(),
            model_name: &self.model.name,
        });
    }

    fn session_usage(&self) -> Usage {
        let mut u = Usage::default();
        if let Ok(s) = self.session.lock() {
            for m in s.all_messages() {
                if let Message::Assistant(a) = m {
                    u.add(&a.usage);
                }
            }
        }
        u
    }

    pub fn mode(&self) -> Mode {
        self.gate.mode
    }

    /// Rebuilds the gate with a new mode or role, keeping saved rules.
    pub fn set_gate(&mut self, mode: Mode, role: Option<RoleProfile>) {
        let g = Gate::new(mode, &self.cwd)
            .with_role(role)
            .with_allowed_dirs(self.settings.allowed_dirs.clone());
        for r in self.gate.rules() {
            g.add_rule(r);
        }
        self.gate = Arc::new(g);
        self.rebuild_prompt();
    }

    pub fn set_model(&mut self, spec: &str) -> Result<()> {
        let model = self.registry.find(spec)?;
        if !self.provider_override {
            self.provider = build_provider(&self.registry, &model, &self.agent_dir)?;
        }
        if let Ok(mut s) = self.session.lock() {
            s.append(EntryData::ModelChange {
                provider: model.provider.clone(),
                model_id: model.id.clone(),
            })?;
        }
        if !model.reasoning {
            self.thinking = ThinkingLevel::Off;
        }
        self.model = model;
        self.rebuild_prompt();
        Ok(())
    }

    pub fn set_thinking(&mut self, level: ThinkingLevel) -> Result<()> {
        self.thinking = if self.model.reasoning {
            level
        } else {
            ThinkingLevel::Off
        };
        if let Ok(mut s) = self.session.lock() {
            s.append(EntryData::ThinkingLevelChange {
                thinking_level: self.thinking,
            })?;
        }
        Ok(())
    }

    pub fn messages(&self) -> Vec<Message> {
        self.session
            .lock()
            .map(|s| s.context_messages())
            .unwrap_or_default()
    }

    pub fn display_messages(&self) -> Vec<Message> {
        self.session
            .lock()
            .map(|s| s.all_messages())
            .unwrap_or_default()
    }

    pub fn context_tokens(&self) -> u64 {
        context_tokens(&self.messages()) + (self.system_prompt.len() as u64).div_ceil(4)
    }

    pub fn session_path(&self) -> Option<PathBuf> {
        self.session.lock().ok().and_then(|s| s.path.clone())
    }

    pub fn session_id(&self) -> String {
        self.session
            .lock()
            .map(|s| s.id().to_string())
            .unwrap_or_default()
    }

    fn compaction_hook(&self) -> Option<ContextHook> {
        if !self.auto_compaction {
            return None;
        }
        let provider = self.provider.clone();
        let settings = self.settings.compaction.clone();
        let session = self.session.clone();
        Some(Arc::new(
            move |messages: &[Message], model: &ModelInfo, abort: &AbortSignal| {
                let provider = provider.clone();
                let settings = settings.clone();
                let session = session.clone();
                let messages = messages.to_vec();
                let model = model.clone();
                let abort = abort.clone();
                Box::pin(async move {
                    if !should_compact(&messages, &model, &settings) {
                        return None;
                    }
                    let c = compaction::compact(
                        provider.as_ref(),
                        &model,
                        &messages,
                        settings.keep_recent_tokens,
                        None,
                        &abort,
                    )
                    .await
                    .ok()??;
                    record_compaction(&session, &messages, &c).ok()?;
                    let mut out = vec![crate::session::summary_message(&c.summary)];
                    out.extend_from_slice(&messages[c.cut..]);
                    Some(CompactionOutcome {
                        messages: out,
                        summary: c.summary,
                        tokens_before: c.tokens_before,
                    })
                }) as crate::provider::BoxFuture<'_, Option<CompactionOutcome>>
            },
        ))
    }

    pub fn agent(&self) -> Agent {
        let session = self.session.clone();
        let sink: MessageSink = Arc::new(move |m: &Message| {
            if let Ok(mut s) = session.lock() {
                let _ = s.append_message(m);
            }
        });
        Agent {
            config: AgentConfig {
                model: self.model.clone(),
                thinking: self.thinking,
                system_prompt: self.system_prompt.clone(),
                max_turns: self.settings.max_turns,
                retry: self.settings.retry.clone(),
                steering_mode: self.settings.steering_mode,
                follow_up_mode: self.settings.follow_up_mode,
            },
            provider: self.provider.clone(),
            tools: self.tools.clone(),
            ctx: self.ctx.clone(),
            gate: self.gate.clone(),
            queues: self.queues.clone(),
            before_request: self.compaction_hook(),
            on_message: Some(sink),
        }
    }

    /// Expands `/template args` and `/skill:name args`; other text passes through.
    pub fn expand_input(&self, text: &str) -> String {
        let Some(rest) = text.strip_prefix('/') else {
            return text.to_string();
        };
        let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if let Some(skill) = name
            .strip_prefix("skill:")
            .and_then(|n| self.skills.iter().find(|s| s.name == n))
        {
            let body = std::fs::read_to_string(&skill.path).unwrap_or_default();
            return format!(
                "Use the \"{}\" skill. Its instructions ({}):\n\n{}\n\n{}",
                skill.name,
                skill.path.display(),
                crate::resources::frontmatter(&body).1.trim(),
                args.trim()
            );
        }
        if let Some(t) = self.templates.iter().find(|t| t.name == name) {
            return expand_template(&t.body, args);
        }
        text.to_string()
    }

    pub fn is_builtin_command(&self, text: &str) -> bool {
        let Some(rest) = text.strip_prefix('/') else {
            return false;
        };
        let name = rest.split_whitespace().next().unwrap_or("");
        BUILTIN_COMMANDS.iter().any(|(n, _)| *n == name)
            || WORKFLOW_BRIDGE_COMMANDS.iter().any(|(n, _)| *n == name)
    }

    pub fn commands(&self) -> Vec<CommandInfo> {
        let mut out: Vec<CommandInfo> = BUILTIN_COMMANDS
            .iter()
            .map(|(n, d)| CommandInfo {
                name: (*n).into(),
                description: (*d).into(),
                source: "builtin",
                path: None,
            })
            .collect();
        out.extend(self.templates.iter().map(|t| CommandInfo {
            name: t.name.clone(),
            description: t.description.clone(),
            source: "prompt",
            path: Some(t.path.clone()),
        }));
        out.extend(self.skills.iter().map(|s| CommandInfo {
            name: format!("skill:{}", s.name),
            description: s.description.clone(),
            source: "skill",
            path: Some(s.path.clone()),
        }));
        out.extend(WORKFLOW_BRIDGE_COMMANDS.iter().map(|(n, d)| CommandInfo {
            name: (*n).into(),
            description: (*d).into(),
            source: "workflow",
            path: None,
        }));
        out
    }

    /// Runs one prompt. Events go to `events`; permission requests to `approvals`.
    pub async fn prompt(
        &mut self,
        content: Vec<Content>,
        events: &mpsc::UnboundedSender<AgentEvent>,
        approvals: &mpsc::UnboundedSender<(String, ApprovalSender)>,
        abort: &AbortSignal,
    ) -> RunOutcome {
        let content: Vec<Content> = content
            .into_iter()
            .map(|c| match c {
                Content::Text { text } => Content::Text {
                    text: self.expand_input(&text),
                },
                other => other,
            })
            .collect();
        let history = self.messages();
        let agent = self.agent();
        self.is_running = true;
        let out = agent
            .run(
                &history,
                content,
                RunHandles {
                    events,
                    approvals,
                    abort,
                },
            )
            .await;
        self.is_running = false;
        self.usage.add(&out.usage);
        out
    }

    /// Compacts the current context now. Returns `None` when there is too little to compact.
    pub async fn compact_now(
        &mut self,
        instructions: Option<&str>,
        abort: &AbortSignal,
    ) -> Result<Option<compaction::Compacted>> {
        let messages = self.messages();
        let keep = self
            .settings
            .compaction
            .keep_recent_tokens
            .min((context_tokens(&messages) / 3) as u32)
            .max(1000);
        let Some(c) = compaction::compact(
            self.provider.as_ref(),
            &self.model,
            &messages,
            keep,
            instructions,
            abort,
        )
        .await?
        else {
            return Ok(None);
        };
        record_compaction(&self.session, &messages, &c)?;
        self.usage.add(&c.usage);
        Ok(Some(c))
    }

    pub fn new_session(&mut self) -> Result<()> {
        let s = if self.session_path().is_none() {
            Session::in_memory(&self.cwd)
        } else {
            Session::create(&self.sessions_root.clone(), &self.cwd)?
        };
        self.session = Arc::new(Mutex::new(s));
        self.usage = Usage::default();
        if let Ok(mut t) = self.ctx.todos.lock() {
            t.clear();
        }
        Ok(())
    }

    pub fn switch_session(&mut self, path: &Path) -> Result<()> {
        let s = Session::open(path)?;
        self.session = Arc::new(Mutex::new(s));
        self.usage = self.session_usage();
        Ok(())
    }

    pub fn sessions(&self) -> Vec<crate::session::SessionInfo> {
        list_sessions(&self.sessions_root.clone())
    }

    /// Forks into a new session file, optionally stopping before entry `before`.
    pub fn fork(&mut self, before: Option<&str>) -> Result<PathBuf> {
        let dir = self.sessions_root.clone();
        let forked = self
            .session
            .lock()
            .map_err(|_| AgentError::Session("session lock poisoned".into()))?
            .fork(&dir, before)?;
        let path = forked.path.clone().unwrap_or_default();
        self.session = Arc::new(Mutex::new(forked));
        Ok(path)
    }

    pub fn last_assistant_text(&self) -> Option<String> {
        self.display_messages().iter().rev().find_map(|m| match m {
            Message::Assistant(a) if !a.text().trim().is_empty() => Some(a.text()),
            _ => None,
        })
    }

    pub fn stats_json(&self) -> Value {
        let msgs = self.display_messages();
        let count = |r: &str| msgs.iter().filter(|m| m.role() == r).count();
        let tool_calls: usize = msgs
            .iter()
            .map(|m| {
                if let Message::Assistant(a) = m {
                    a.tool_calls().len()
                } else {
                    0
                }
            })
            .sum();
        let ctx = self.context_tokens();
        json!({
            "sessionFile": self.session_path(),
            "sessionId": self.session_id(),
            "userMessages": count("user"),
            "assistantMessages": count("assistant"),
            "toolCalls": tool_calls,
            "toolResults": count("toolResult"),
            "totalMessages": msgs.len(),
            "tokens": {"input": self.usage.input, "output": self.usage.output, "cacheRead": self.usage.cache_read, "cacheWrite": self.usage.cache_write, "total": self.usage.total_tokens},
            "cost": self.usage.cost.total,
            "contextUsage": {"tokens": ctx, "contextWindow": self.model.context_window, "percent": if self.model.context_window > 0 { (ctx * 100 / u64::from(self.model.context_window)).min(100) } else { 0 }}
        })
    }

    /// Handles a built-in slash command. Long-running ones (`/compact`) are async.
    pub async fn run_command(&mut self, text: &str, abort: &AbortSignal) -> Result<CommandResult> {
        let rest = text.trim().trim_start_matches('/');
        let (name, args) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(n, a)| (n, a.trim()));
        let info = |s: String| Ok(CommandResult::Info(s));
        match name {
            "help" => {
                let mut s = String::from("Commands:\n");
                for c in self.commands() {
                    s.push_str(&format!("  /{:<16} {}\n", c.name, c.description));
                }
                s.push_str("\nKeys: Enter send · Shift+Enter or Alt+Enter newline · Esc abort · Shift+Tab cycle mode · Ctrl+T thinking · Ctrl+L model · Ctrl+O expand tools · Ctrl+C twice quit");
                info(s)
            }
            "model" if args.is_empty() => info(format!(
                "Model: {}/{} ({}), context {} tokens, thinking {}",
                self.model.provider,
                self.model.id,
                self.model.name,
                self.model.context_window,
                self.thinking.as_str()
            )),
            "model" => {
                self.set_model(args)?;
                info(format!(
                    "Model set to {}/{}",
                    self.model.provider, self.model.id
                ))
            }
            "models" => {
                let mut s = String::from("Models (use /model provider/id):\n");
                for m in self.registry.models() {
                    let key = m.provider == "scripted"
                        || resolve_api_key(&self.registry, &m.provider, &self.agent_dir).is_some()
                        || m.base_url.starts_with("http://127.0.0.1");
                    s.push_str(&format!(
                        "  {} {}/{}  {}  {}k ctx\n",
                        if key { "●" } else { "○" },
                        m.provider,
                        m.id,
                        m.name,
                        m.context_window / 1000
                    ));
                }
                s.push_str("● key available or local  ○ needs an API key");
                info(s)
            }
            "thinking" => {
                if args.is_empty() {
                    return info(format!(
                        "Thinking: {} (levels for this model: {})",
                        self.thinking.as_str(),
                        ThinkingLevel::levels_for(&self.model)
                            .iter()
                            .map(|l| l.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                self.set_thinking(ThinkingLevel::parse(args)?)?;
                info(format!("Thinking set to {}", self.thinking.as_str()))
            }
            "mode" => {
                if args.is_empty() {
                    return info(format!(
                        "Mode: {} ({})",
                        self.mode().as_str(),
                        self.mode().describe()
                    ));
                }
                let m = Mode::parse(args)?;
                self.set_gate(m, self.gate.role.clone());
                info(format!("Mode set to {}: {}", m.as_str(), m.describe()))
            }
            "role" => {
                if args.is_empty() {
                    return info(match &self.gate.role {
                        Some(r) => format!(
                            "Role: {} — may write {}",
                            r.name,
                            if r.write_globs.is_empty() {
                                "nothing".into()
                            } else {
                                r.write_globs.join(", ")
                            }
                        ),
                        None => format!(
                            "No role restriction. Roles: {}",
                            RoleProfile::BUILTIN_NAMES.join(", ")
                        ),
                    });
                }
                let role = if args == "none" {
                    None
                } else {
                    Some(
                        RoleProfile::load(args, &self.cwd)
                            .ok_or_else(|| AgentError::Invalid(format!("unknown role '{args}'")))?,
                    )
                };
                self.set_gate(self.mode(), role.clone());
                info(role.map_or("Role restriction removed".into(), |r| {
                    format!("Role set to {}", r.name)
                }))
            }
            "allow" => {
                let rule = Rule::parse(args)?;
                self.gate.add_rule(rule.clone());
                info(format!("Always allowing {rule} for this session"))
            }
            "rules" => {
                let r = self.gate.rules();
                info(if r.is_empty() {
                    "No always-allow rules.".into()
                } else {
                    r.iter()
                        .map(|x| format!("  {x}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            "compact" => match self
                .compact_now(Some(args).filter(|a| !a.is_empty()), abort)
                .await?
            {
                Some(c) => info(format!(
                    "Compacted {} tokens into a summary ({} chars). {} messages kept.",
                    c.tokens_before,
                    c.summary.len(),
                    self.messages().len() - 1
                )),
                None => info("Nothing to compact yet.".into()),
            },
            "new" => {
                self.new_session()?;
                Ok(CommandResult::Clear)
            }
            "resume" => {
                let list = self.sessions();
                if args.is_empty() {
                    if list.is_empty() {
                        return info("No saved sessions for this folder.".into());
                    }
                    let mut s = String::from("Sessions (newest first; /resume <n>):\n");
                    for (i, x) in list.iter().enumerate().take(20) {
                        let when = chrono::DateTime::<chrono::Local>::from(x.modified)
                            .format("%m-%d %H:%M");
                        s.push_str(&format!(
                            "  {:>2}. {when}  {:>3} msgs  {}\n",
                            i + 1,
                            x.message_count,
                            x.name.clone().unwrap_or_else(|| x.first_prompt.clone())
                        ));
                    }
                    return info(s);
                }
                let target = args
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| list.get(n.wrapping_sub(1)))
                    .or_else(|| list.iter().find(|x| x.id.starts_with(args)))
                    .ok_or_else(|| AgentError::Invalid(format!("no session '{args}'")))?;
                let path = target.path.clone();
                self.switch_session(&path)?;
                Ok(CommandResult::Clear)
            }
            "fork" | "branch" => {
                let users = self
                    .session
                    .lock()
                    .map(|s| s.user_messages())
                    .unwrap_or_default();
                let target = if args.is_empty() {
                    None
                } else {
                    Some(
                        args.parse::<usize>()
                            .ok()
                            .and_then(|n| users.get(n.wrapping_sub(1)))
                            .ok_or_else(|| {
                                AgentError::Invalid(format!(
                                    "no user message #{args} (there are {})",
                                    users.len()
                                ))
                            })?
                            .clone(),
                    )
                };
                if name == "fork" {
                    let path = self.fork(target.as_ref().map(|(id, _)| id.as_str()))?;
                    return info(format!("Forked into {}", path.display()));
                }
                let Some((id, text)) = target else {
                    return info(format!(
                        "Usage: /branch <n>  (user messages 1..{})",
                        users.len()
                    ));
                };
                let parent = self
                    .session
                    .lock()
                    .ok()
                    .and_then(|s| s.get(&id).and_then(|e| e.parent_id.clone()));
                if let Ok(mut s) = self.session.lock() {
                    s.set_leaf(parent.as_deref())?;
                }
                Ok(CommandResult::Prompt(text))
            }
            "tree" => {
                let s = self
                    .session
                    .lock()
                    .map_err(|_| AgentError::Session("lock".into()))?;
                let leaf = s.leaf.clone();
                let mut out = String::new();
                fn walk(
                    n: &crate::session::TreeNode,
                    depth: usize,
                    leaf: &Option<String>,
                    out: &mut String,
                ) {
                    let label = match &n.entry.data {
                        EntryData::Message { message } => format!(
                            "{}: {}",
                            message.role(),
                            message
                                .plain_text()
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(60)
                                .collect::<String>()
                        ),
                        EntryData::Compaction { tokens_before, .. } => {
                            format!("compaction ({tokens_before} tokens)")
                        }
                        other => serde_json::to_value(other)
                            .ok()
                            .and_then(|v| v["type"].as_str().map(String::from))
                            .unwrap_or_default(),
                    };
                    let mark = if leaf.as_deref() == Some(n.entry.id.as_str()) {
                        " ◀"
                    } else {
                        ""
                    };
                    out.push_str(&format!(
                        "{}{} {label}{mark}\n",
                        "  ".repeat(depth),
                        n.entry.id
                    ));
                    for c in &n.children {
                        walk(c, depth + usize::from(n.children.len() > 1), leaf, out);
                    }
                }
                for n in s.tree() {
                    walk(&n, 0, &leaf, &mut out);
                }
                info(if out.is_empty() {
                    "Session is empty.".into()
                } else {
                    out
                })
            }
            "name" => {
                if let Ok(mut s) = self.session.lock() {
                    s.append(EntryData::SessionInfo {
                        name: Some(args.to_string()).filter(|a| !a.is_empty()),
                    })?;
                }
                info(format!("Session named '{args}'"))
            }
            "export" => {
                let md = self
                    .session
                    .lock()
                    .map(|s| s.to_markdown())
                    .unwrap_or_default();
                let path = if args.is_empty() {
                    self.cwd.join(format!(
                        "session-{}.md",
                        &self.session_id()[..8.min(self.session_id().len())]
                    ))
                } else {
                    self.ctx.resolve(args)
                };
                std::fs::write(&path, md)?;
                info(format!("Exported to {}", path.display()))
            }
            "session" => {
                let st = self.stats_json();
                info(format!(
                    "Session {}\nFile: {}\nMessages: {} ({} tool calls)\nTokens: {} in, {} out, {} cached\nCost: ${:.4}\nContext: {} / {} tokens ({}%)",
                    st["sessionId"].as_str().unwrap_or(""),
                    st["sessionFile"].as_str().unwrap_or("(not saved)"),
                    st["totalMessages"],
                    st["toolCalls"],
                    self.usage.input,
                    self.usage.output,
                    self.usage.cache_read,
                    self.usage.cost.total,
                    st["contextUsage"]["tokens"],
                    self.model.context_window,
                    st["contextUsage"]["percent"]
                ))
            }
            "todo" => info(crate::tools::todo::render(
                &self.ctx.todos.lock().map(|t| t.clone()).unwrap_or_default(),
            )),
            "context" => {
                let mut s = format!("Context files ({}):\n", self.context_files.len());
                for f in &self.context_files {
                    s.push_str(&format!(
                        "  {} ({} bytes)\n",
                        f.path.display(),
                        f.content.len()
                    ));
                }
                s.push_str(&format!("Skills ({}):\n", self.skills.len()));
                for k in &self.skills {
                    s.push_str(&format!("  /skill:{} — {}\n", k.name, k.description));
                }
                s.push_str(&format!("Prompt templates ({}):\n", self.templates.len()));
                for t in &self.templates {
                    s.push_str(&format!("  /{} — {}\n", t.name, t.description));
                }
                s.push_str(&format!(
                    "System prompt: {} chars (~{} tokens)",
                    self.system_prompt.len(),
                    self.system_prompt.len() / 4
                ));
                info(s)
            }
            "copy" => info(
                self.last_assistant_text()
                    .unwrap_or_else(|| "No assistant reply yet.".into()),
            ),
            "clear" => Ok(CommandResult::Clear),
            "quit" | "exit" => Ok(CommandResult::Quit),
            other if WORKFLOW_BRIDGE_COMMANDS.iter().any(|(n, _)| *n == other) => {
                let role_name = self.gate.role.as_ref().map(|r| r.name.as_str());
                let out = run_workflow_bridge(other, args, &self.cwd, role_name).await?;
                info(out)
            }
            other => Err(AgentError::Invalid(format!(
                "unknown command /{other}; try /help"
            ))),
        }
    }
}

fn record_compaction(
    session: &Arc<Mutex<Session>>,
    messages: &[Message],
    c: &compaction::Compacted,
) -> Result<()> {
    let mut s = session
        .lock()
        .map_err(|_| AgentError::Session("session lock poisoned".into()))?;
    // Map the kept message back to its entry id on the current branch.
    let kept = &messages[c.cut];
    let first_kept = s
        .branch()
        .iter()
        .rev()
        .find(|e| matches!(&e.data, EntryData::Message { message } if message == kept))
        .map(|e| e.id.clone());
    s.append(EntryData::Compaction {
        summary: c.summary.clone(),
        first_kept_entry_id: first_kept,
        tokens_before: c.tokens_before,
        read_files: c.ops.read.iter().cloned().collect(),
        modified_files: c.ops.modified.iter().cloned().collect(),
    })?;
    Ok(())
}

fn build_provider(
    registry: &ModelRegistry,
    model: &ModelInfo,
    agent_dir: &Path,
) -> Result<Arc<dyn Provider>> {
    let key = resolve_api_key(registry, &model.provider, agent_dir);
    let env = registry
        .provider(&model.provider)
        .and_then(|p| p.api_key_env.clone());
    create_provider(model, key, env)
}

/// First model with an available key, else the offline scripted model.
fn default_model(registry: &ModelRegistry, agent_dir: &Path) -> ModelInfo {
    for spec in [
        "anthropic/claude-sonnet-4-5",
        "openai/gpt-5",
        "google/gemini-2.5-pro",
        "openrouter/anthropic/claude-sonnet-4.5",
        "xai/grok-4",
        "deepseek/deepseek-chat",
    ] {
        if let Ok(m) = registry.find(spec)
            && resolve_api_key(registry, &m.provider, agent_dir).is_some()
        {
            return m;
        }
    }
    registry
        .find("scripted/scripted")
        .expect("scripted model is built in")
}

fn find_ohmyfave_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("OHMYFAVE_BIN")
        && !explicit.trim().is_empty()
    {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let bin_name = if cfg!(windows) {
        "ohmyfave.exe"
    } else {
        "ohmyfave"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn run_workflow_bridge(
    name: &str,
    args: &str,
    cwd: &Path,
    role: Option<&str>,
) -> Result<String> {
    let bin = find_ohmyfave_bin().ok_or_else(|| {
        AgentError::Invalid(
            "ohmyfave CLI not found next to ohmyfave-agent, in OHMYFAVE_BIN, or on PATH".into(),
        )
    })?;
    let cwd_str = cwd.to_string_lossy().into_owned();
    let mut cli_args: Vec<String> = vec!["workflows".into()];
    match name {
        "workflows" => {
            cli_args.push("list".into());
            if let Some(r) = role {
                cli_args.push("--role".into());
                cli_args.push(r.into());
            }
        }
        "workflow-status" => {
            cli_args.push("status".into());
            if !args.is_empty() {
                cli_args.push(args.into());
            }
            cli_args.push("--dir".into());
            cli_args.push(cwd_str);
        }
        "workflow-approve" => {
            if args.is_empty() {
                return Err(AgentError::Invalid(
                    "usage: /workflow-approve <run-id>".into(),
                ));
            }
            cli_args.push("approve".into());
            cli_args.push(args.into());
            if let Some(r) = role {
                cli_args.push("--role".into());
                cli_args.push(r.into());
            }
            cli_args.push("--dir".into());
            cli_args.push(cwd_str);
        }
        "workflow-resume" => {
            if args.is_empty() {
                return Err(AgentError::Invalid(
                    "usage: /workflow-resume <run-id>".into(),
                ));
            }
            cli_args.push("resume".into());
            cli_args.push(args.into());
            if let Some(r) = role {
                cli_args.push("--role".into());
                cli_args.push(r.into());
            }
            cli_args.push("--dir".into());
            cli_args.push(cwd_str);
        }
        "workflow-cancel" => {
            let mut parts = args.splitn(2, char::is_whitespace);
            let run_id = parts.next().unwrap_or("").trim();
            if run_id.is_empty() {
                return Err(AgentError::Invalid(
                    "usage: /workflow-cancel <run-id> [reason]".into(),
                ));
            }
            cli_args.push("cancel".into());
            cli_args.push(run_id.into());
            if let Some(reason) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
                cli_args.push("--reason".into());
                cli_args.push(reason.into());
            }
            cli_args.push("--dir".into());
            cli_args.push(cwd_str);
        }
        wf_cmd => {
            cli_args.push("run".into());
            cli_args.push(wf_cmd.into());
            for tok in args.split_whitespace() {
                cli_args.push(tok.into());
            }
            if let Some(r) = role {
                cli_args.push("--role".into());
                cli_args.push(r.into());
            }
            cli_args.push("--dir".into());
            cli_args.push(cwd_str);
        }
    }

    let out = tokio::process::Command::new(&bin)
        .args(&cli_args)
        .current_dir(cwd)
        .output()
        .await
        .map_err(|e| AgentError::Invalid(format!("failed to invoke {}: {e}", bin.display())))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(AgentError::Invalid(format!(
            "workflow command failed ({}): {msg}",
            out.status
        )));
    }
    Ok(if stdout.is_empty() { stderr } else { stdout })
}
