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
use crate::provider::{Provider, create_provider_with_options};
use crate::redact::Redactor;
use crate::resources::{
    PromptTemplate, Skill, expand_template, load_skills, load_templates, resource_dirs,
};
use crate::session::{EntryData, Session, list_sessions, sessions_dir};
use crate::settings::{Settings, resolve_api_key, secret_env_names};
use crate::subagent::{AgentDef, load_agents};
use crate::tools::task::{ModelResolver, SubagentEnv, TaskTool};
use crate::tools::{Tool, ToolContext, ToolKind, builtin_tools};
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
    (
        "login",
        "Connect a provider (API key, OAuth, free tier, or import): /login [provider]",
    ),
    (
        "logout",
        "Disconnect a saved provider: /logout [provider|all]",
    ),
    (
        "providers",
        "List providers, test connections, or import CLI credentials",
    ),
    ("model", "Show or switch the model: /model provider/id"),
    ("models", "List available models"),
    (
        "map",
        "Workspace folder map, audit, or scaffold: /map [depth|audit|scaffold [--apply]]",
    ),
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
    (
        "agents",
        "List subagents the model can start with the task tool",
    ),
    (
        "jobs",
        "List background jobs, or /jobs kill <id> to stop one",
    ),
    (
        "verify",
        "Verify the task's changes now: /verify [targeted|full] [baseline]",
    ),
    (
        "state",
        "Show the task plan, acceptance criteria and evidence",
    ),
    (
        "undo",
        "Revert the agent's newest file change: /undo [list|force]",
    ),
    (
        "router",
        "Model routing, fallbacks and provider health: /router [on|off|classify <text>]",
    ),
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
    /// Subagent definitions the `task` tool offers (also listed by `/agents`).
    pub agents: Vec<AgentDef>,
    /// Agent definition files that were skipped, with the reason.
    pub agent_warnings: Vec<String>,
    pub system_prompt: String,
    folder_map: Option<String>,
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
        let secrets = secret_env_names(&registry);
        let mut ctx = ToolContext::new(&cwd);
        let mut redactor = Redactor::from_env(&secrets);
        if let Ok(store) = crate::auth::AuthStore::load(&agent_dir) {
            for s in store.stored_secrets() {
                redactor.add_secret(s);
            }
        }
        ctx.redactor = Arc::new(redactor);
        ctx.secret_env = Arc::new(secrets);
        if let Some(sh) = &settings.shell_path {
            ctx.shell = sh.clone();
        }
        ctx.lsp = crate::lsp::LspPool::new(&cwd, settings.lsp.clone(), ctx.secret_env.to_vec());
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
        let folder_map = if opts.no_context_files {
            None
        } else {
            let nav = crate::nav::build_workspace_map(&cwd, 3, 500);
            (!nav.compact_map.is_empty()).then_some(nav.compact_map)
        };
        ctx.guides_seen = Arc::new(Mutex::new(crate::repo::notes::GuideTracker::with_base(
            context_files.iter().map(|f| f.path.clone()),
        )));
        let (agents, agent_warnings) = load_agents(&agent_dir, &cwd, !opts.no_project_config);
        if settings.subagents.enabled {
            let resolve_model: Option<ModelResolver> = if provider_override {
                None
            } else {
                let dir = agent_dir.clone();
                Some(Arc::new(move |spec: &str| {
                    let reg = ModelRegistry::load(&dir)?;
                    let m = reg.find(spec)?;
                    let p = build_provider(&reg, &m, &dir)?;
                    Ok((m, p))
                }))
            };
            let env = SubagentEnv {
                agents: agents.clone(),
                context_files: context_files.clone(),
                skills: skills.clone(),
                folder_map: folder_map.clone(),
                max_turns: settings.subagents.max_turns,
                max_parallel: settings.subagents.max_parallel,
                resolve_model,
            };
            if settings.parallel.enabled {
                tools.push(crate::tools::parallel::tool(
                    env.clone(),
                    settings.parallel.clone(),
                ));
            }
            tools.push(Arc::new(TaskTool::new(env)));
        }
        if let Some(only) = &opts.tools {
            tools.retain(|t| only.iter().any(|n| n == t.name()));
        }
        // Dynamic loading: an explicit --tools list is sent as given.
        let loading = if opts.tools.is_some() {
            crate::tools::loading::LoadingSettings {
                dynamic: false,
                core: None,
            }
        } else {
            settings.tools.clone()
        };
        let tool_set = crate::tools::loading::ToolSet::new(&loading, &tools);
        if tool_set.is_dynamic() {
            let ts = crate::tools::loading::ToolSearchTool::new(tool_set.clone(), &tools);
            tools.push(Arc::new(ts));
        }
        ctx.tool_set = tool_set;
        ctx.engine = Arc::new(settings.engine.clone());
        ctx.context = Arc::new(settings.context.clone());
        ctx.verify = Arc::new(settings.verify.clone());
        ctx.stop = Arc::new(settings.stop.clone());
        ctx.router = Arc::new(build_router(
            &settings.router,
            &registry,
            &agent_dir,
            opts.provider_override.clone(),
        ));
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
            agents,
            agent_warnings,
            system_prompt: String::new(),
            folder_map,
            custom_prompt: opts.system_prompt,
            append_prompt: opts.append_system_prompt,
            usage: Usage::default(),
            auto_compaction: true,
            is_running: false,
            sessions_root: dir,
        };
        rt.auto_compaction = rt.settings.compaction.enabled;
        rt.restore_task_state();
        rt.rebuild_prompt();
        rt.usage = rt.session_usage();
        Ok(rt)
    }

    pub fn active_skills(&self) -> Vec<&Skill> {
        let active_role = self.gate.role.as_ref().map(|r| r.name.as_str());
        self.skills
            .iter()
            .filter(|s| s.is_compatible_with(active_role))
            .collect()
    }

    pub fn rebuild_prompt(&mut self) {
        let specs = crate::tools::loading::active_specs(&self.tools, &self.ctx.tool_set);
        let deferred = crate::tools::loading::deferred_index(&self.tools, &self.ctx.tool_set);
        let scoped_skills: Vec<_> = self.active_skills().into_iter().cloned().collect();
        self.system_prompt = build_system_prompt(&PromptInputs {
            cwd: &self.cwd,
            tools: &specs,
            context_files: &self.context_files,
            skills: &scoped_skills,
            mode: self.gate.mode,
            role: self.gate.role.as_ref(),
            custom: self.custom_prompt.as_deref(),
            append: self.append_prompt.as_deref(),
            folder_map: self.folder_map.as_deref(),
            model_name: &self.model.name,
            deferred: &deferred,
        });
    }

    fn session_usage(&self) -> Usage {
        let mut u = Usage::default();
        if let Ok(s) = self.session.lock() {
            for m in s.all_messages() {
                match m {
                    Message::Assistant(a) => u.add(&a.usage),
                    Message::ToolResult(r) => {
                        if let Some(sub) = crate::subagent::subagent_usage(r.details.as_ref()) {
                            u.add(&sub);
                        }
                    }
                    Message::User(_) => {}
                }
            }
        }
        u
    }

    /// Whether the `task` tool is available in this session.
    pub fn subagents_enabled(&self) -> bool {
        self.tools.iter().any(|t| t.kind() == ToolKind::Delegate)
    }

    fn agents_text(&self) -> String {
        let mut s = String::new();
        if !self.subagents_enabled() {
            s.push_str("The task tool is off (settings subagents.enabled is false, or --tools left it out).\n\n");
        }
        s.push_str("Subagents the model can start with the task tool:\n");
        for d in &self.agents {
            let mode = d.mode.map_or("inherit", |m| m.as_str());
            let role = d.role.as_deref().unwrap_or("inherit");
            let tools = d
                .tools
                .as_ref()
                .map_or_else(|| "all tools".to_string(), |t| t.join(", "));
            s.push_str(&format!(
                "  {:<16} {:<8} mode {:<9} role {:<16} {}\n      {}\n",
                d.name,
                d.source.as_str(),
                mode,
                role,
                tools,
                d.description
            ));
        }
        s.push_str(&format!(
            "\nAt most {} run at once, {} turns each. A subagent's mode is never looser than yours, and only god-mode or a session without a role can start another role.\nAdd agents in {} or .ohmyfave/agents/<name>.md.",
            self.settings.subagents.max_parallel.clamp(1, 16),
            self.settings.subagents.max_turns.min(self.settings.max_turns),
            self.agent_dir.join("agents").join("<name>.md").display()
        ));
        if !self.agent_warnings.is_empty() {
            s.push_str("\n\nSkipped agent files:\n");
            for w in &self.agent_warnings {
                s.push_str(&format!("  {w}\n"));
            }
        }
        s.trim_end().to_string()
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

    /// Reloads `models.json`, refreshes secret redaction from `auth.json`, and
    /// switches to `switch_to_provider` when currently on `scripted/scripted`
    /// or when the active model already belongs to that provider.
    pub fn refresh_auth_and_registry(
        &mut self,
        switch_to_provider: Option<&str>,
    ) -> Result<Option<String>> {
        self.registry = ModelRegistry::load(&self.agent_dir)?;
        let secrets = secret_env_names(&self.registry);
        let mut redactor = Redactor::from_env(&secrets);
        if let Ok(store) = crate::auth::AuthStore::load(&self.agent_dir) {
            for s in store.stored_secrets() {
                redactor.add_secret(s);
            }
        }
        self.ctx.redactor = Arc::new(redactor);
        self.ctx.secret_env = Arc::new(secrets);
        let override_provider = self.provider_override.then(|| self.provider.clone());
        self.ctx.router = Arc::new(
            build_router(
                &self.settings.router,
                &self.registry,
                &self.agent_dir,
                override_provider,
            )
            .with_state_of(&self.ctx.router),
        );

        let canonical = switch_to_provider
            .and_then(|p| self.registry.canonical_provider_name(p).map(str::to_string));

        if let Some(ref target) = canonical
            && (self.model.provider == "scripted" || self.model.provider == *target)
            && let Some(m) = self.registry.default_model_for_provider(target)
        {
            let spec = format!("{}/{}", m.provider, m.id);
            if self.model.provider == "scripted" {
                self.set_model(&spec)?;
                return Ok(Some(spec));
            }
        }
        if !self.provider_override {
            self.provider = build_provider(&self.registry, &self.model, &self.agent_dir)?;
        }
        Ok(None)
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
        let guides = self.ctx.guides_seen.clone();
        let task = self.ctx.task.clone();
        let observations = self.ctx.observations.clone();
        let router = self.ctx.router.clone();
        Some(Arc::new(
            move |messages: &[Message], model: &ModelInfo, abort: &AbortSignal| {
                let provider = provider.clone();
                let router = router.clone();
                let settings = settings.clone();
                let session = session.clone();
                let guides = guides.clone();
                let task = task.clone();
                let observations = observations.clone();
                let messages = messages.to_vec();
                let model = model.clone();
                let abort = abort.clone();
                Box::pin(async move {
                    if !should_compact(&messages, &model, &settings) {
                        return None;
                    }
                    let mut c = compact_routed(
                        &router,
                        &provider,
                        &model,
                        &messages,
                        settings.keep_recent_tokens,
                        None,
                        &abort,
                    )
                    .await
                    .ok()??;
                    append_task_state(&mut c.summary, &task);
                    record_compaction(&session, &messages, &c).ok()?;
                    if let Ok(mut o) = observations.lock() {
                        o.reset_visibility();
                    }
                    // Nested guides shown in tool results were summarized away.
                    if let Ok(mut g) = guides.lock() {
                        g.reset();
                    }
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
        name == "connect"
            || BUILTIN_COMMANDS.iter().any(|(n, _)| *n == name)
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
        out.extend(self.active_skills().into_iter().map(|s| CommandInfo {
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
        self.persist_task_state();
        out
    }

    /// Writes the task state to the session when it changed.
    pub fn persist_task_state(&self) {
        let Ok(st) = self.ctx.task.lock() else { return };
        if !st.has_progress() {
            return;
        }
        let Ok(data) = serde_json::to_value(&*st) else {
            return;
        };
        // The turn counter alone is not worth an entry.
        let without_turn = |v: &Value| {
            let mut v = v.clone();
            v["turn"] = Value::Null;
            v
        };
        if let Ok(mut s) = self.session.lock()
            && s.latest_custom(crate::state::CUSTOM_TYPE)
                .map(|v| without_turn(&v))
                != Some(without_turn(&data))
        {
            let _ = s.append(EntryData::Custom {
                custom_type: crate::state::CUSTOM_TYPE.into(),
                data,
            });
        }
    }

    /// Loads the task state saved on the active branch (or starts empty).
    fn restore_task_state(&self) {
        let saved = self
            .session
            .lock()
            .ok()
            .and_then(|s| s.latest_custom(crate::state::CUSTOM_TYPE))
            .and_then(|v| serde_json::from_value::<crate::state::TaskState>(v).ok())
            .unwrap_or_default();
        if let Ok(mut t) = self.ctx.todos.lock() {
            *t = saved.as_todos();
        }
        if let Ok(mut st) = self.ctx.task.lock() {
            *st = saved;
        }
        if let Ok(mut o) = self.ctx.observations.lock() {
            *o = crate::budget::ObservationStore::default();
        }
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
        let Some(mut c) = compact_routed(
            &self.ctx.router,
            &self.provider,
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
        append_task_state(&mut c.summary, &self.ctx.task);
        record_compaction(&self.session, &messages, &c)?;
        if let Ok(mut o) = self.ctx.observations.lock() {
            o.reset_visibility();
        }
        self.usage.add(&c.usage);
        self.reset_guides();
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
        // A new conversation does not know about the old one's background
        // jobs; dropping the table stops them.
        self.ctx.jobs = crate::tools::jobs::JobTable::new();
        self.reset_guides();
        self.restore_task_state();
        Ok(())
    }

    pub fn switch_session(&mut self, path: &Path) -> Result<()> {
        let s = Session::open(path)?;
        self.session = Arc::new(Mutex::new(s));
        self.usage = self.session_usage();
        self.reset_guides();
        self.restore_task_state();
        Ok(())
    }

    fn reset_guides(&self) {
        if let Ok(mut g) = self.ctx.guides_seen.lock() {
            g.reset();
        }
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
        self.restore_task_state();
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
            "contextUsage": {"tokens": ctx, "contextWindow": self.model.context_window, "percent": if self.model.context_window > 0 { (ctx * 100 / u64::from(self.model.context_window)).min(100) } else { 0 }},
            "contextBudget": self.ctx.observations.lock().map(|o| json!({"maskedObservations": o.masked_count(), "tokensSavedByMasking": o.saved_tokens})).unwrap_or(Value::Null),
            "taskState": self.ctx.task.lock().ok().filter(|t| !t.is_empty()).map(|t| t.digest())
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
            "agents" => info(self.agents_text()),
            "state" => info(
                self.ctx
                    .task
                    .lock()
                    .map(|t| t.render())
                    .ok()
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "No task state yet.".into()),
            ),
            "verify" => {
                let mut a = json!({});
                for w in args.split_whitespace() {
                    match w {
                        "targeted" | "full" => a["scope"] = json!(w),
                        "baseline" => a["baseline"] = json!(true),
                        "lint" => a["lint"] = json!(true),
                        _ => {}
                    }
                }
                if crate::tools::verify::changed_files(&a, &self.ctx).is_empty() {
                    return info("Nothing to verify: no files were changed in this task.".into());
                }
                let r = crate::tools::verify::run_verification(&a, &self.ctx, abort, &|_| {}).await;
                self.persist_task_state();
                info(r.render())
            }
            "router" => {
                let r = &self.ctx.router;
                match args
                    .split_once(char::is_whitespace)
                    .map_or((args, ""), |(a, b)| (a, b.trim()))
                {
                    ("", _) => info(r.render(&self.model)),
                    ("on", _) => {
                        r.set_enabled(true);
                        info("Model router on: requests are routed by task class.".into())
                    }
                    ("off", _) => {
                        r.set_enabled(false);
                        info(format!(
                            "Model router off: every request uses {}.",
                            crate::router::spec_of(&self.model)
                        ))
                    }
                    ("classify", text) if !text.is_empty() => {
                        let c = crate::router::classify(text);
                        let p = r.settings().profile_for(c.class);
                        info(format!(
                            "{} → {} profile ({}): {}",
                            c.class.as_str(),
                            p.as_str(),
                            r.chain(p, &self.model).0.join(" → "),
                            c.reasons.join("; ")
                        ))
                    }
                    _ => info("Usage: /router [on|off|classify <text>]".into()),
                }
            }
            "undo" => {
                if self.is_running {
                    return info("Wait for the current run to finish before /undo.".into());
                }
                if args == "list" {
                    return info(crate::tools::undo::render_list(&self.ctx));
                }
                if !args.is_empty() && args != "force" {
                    return info("Usage: /undo [list|force]".into());
                }
                match crate::tools::undo::undo_last(&self.ctx, args == "force", false) {
                    Ok((msg, details)) => {
                        let files: Vec<String> = ["restored", "deleted", "overwritten"]
                            .iter()
                            .flat_map(|k| details[*k].as_array().cloned().unwrap_or_default())
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect();
                        if let Ok(mut st) = self.ctx.task.lock() {
                            st.record_edit(&files);
                            st.decisions.push(format!(
                                "the user reverted change #{} with /undo ({})",
                                details["change"],
                                files.join(", ")
                            ));
                        }
                        self.persist_task_state();
                        info(format!(
                            "{msg}\nThe agent must read these files again before editing them."
                        ))
                    }
                    Err(e) => info(e),
                }
            }
            "jobs" => {
                let mut parts = args.split_whitespace();
                match (
                    parts.next(),
                    parts.next().and_then(|n| n.parse::<u32>().ok()),
                ) {
                    (Some("kill"), Some(id)) => self
                        .ctx
                        .jobs
                        .kill(id)
                        .map_or_else(|e| Err(AgentError::Invalid(e)), info),
                    (Some("kill"), None) => info("Usage: /jobs kill <id>".into()),
                    _ => {
                        let list = self.ctx.jobs.list();
                        if list.is_empty() {
                            return info("No background jobs.".into());
                        }
                        let mut s = String::from("Background jobs:\n");
                        for j in list {
                            s.push_str(&format!(
                                "  {:>3}  {:<22} {:>5}s  {}\n",
                                j.id, j.state, j.seconds, j.command
                            ));
                        }
                        info(s.trim_end().to_string())
                    }
                }
            }
            "models" => {
                let mut s = String::from("Models (use /model provider/id):\n");
                for m in self.registry.models() {
                    let key = m.provider == "scripted"
                        || resolve_api_key(&self.registry, &m.provider, &self.agent_dir).is_some()
                        || crate::model::is_local_url(&m.base_url);
                    s.push_str(&format!(
                        "  {} {}/{}  {}  {}k ctx\n",
                        if key { "●" } else { "○" },
                        m.provider,
                        m.id,
                        m.name,
                        m.context_window / 1000
                    ));
                }
                s.push_str("● key available or local  ○ needs /login <provider>");
                info(s)
            }
            "map" => {
                let mut parts = args.split_whitespace();
                match parts.next().unwrap_or("") {
                    "audit" => {
                        let depth = parts
                            .next()
                            .and_then(|d| d.parse::<usize>().ok())
                            .unwrap_or(4)
                            .clamp(1, 8);
                        let audit = crate::nav::audit_workspace_structure(&self.cwd, depth);
                        let verdict = if audit.passed() { "PASS" } else { "FAIL" };
                        let mut s = format!(
                            "Folder Structure Audit: {verdict} (depth {depth}, {}/{} folders documented, {} issue(s))\n",
                            audit.documented_folders,
                            audit.total_folders,
                            audit.issues.len()
                        );
                        for issue in audit.issues.iter().take(30) {
                            let kind = match issue.kind {
                                crate::nav::StructureIssueKind::MissingGuide => "missing",
                                crate::nav::StructureIssueKind::EmptyGuide => "empty",
                                crate::nav::StructureIssueKind::OversizedGuide => "oversized",
                                crate::nav::StructureIssueKind::BrokenLink => "broken-link",
                            };
                            let loc = match &issue.file {
                                Some(f) if issue.folder == "." => f.clone(),
                                Some(f) => format!("{}/{f}", issue.folder),
                                None => format!("{}/", issue.folder),
                            };
                            s.push_str(&format!("  [{kind}] {loc} — {}\n", issue.detail));
                        }
                        if audit.issues.len() > 30 {
                            s.push_str(&format!(
                                "  … (+{} more issues)\n",
                                audit.issues.len() - 30
                            ));
                        }
                        info(s.trim_end().to_string())
                    }
                    "scaffold" => {
                        let apply = parts.any(|p| p == "--apply");
                        let plans = crate::nav::scaffold_missing_guides(&self.cwd, 4, apply)?;
                        if plans.is_empty() {
                            return info(
                                "All scanned folders already have a .md guide; nothing to scaffold."
                                    .into(),
                            );
                        }
                        if apply {
                            let nav = crate::nav::build_workspace_map(&self.cwd, 3, 500);
                            self.folder_map =
                                (!nav.compact_map.is_empty()).then_some(nav.compact_map);
                            self.rebuild_prompt();
                            let mut s = format!("Created {} README.md guide(s):\n", plans.len());
                            for p in &plans {
                                s.push_str(&format!("  + {}\n", p.target_rel));
                            }
                            s.push_str("Workspace navigation map refreshed in system prompt.");
                            info(s)
                        } else {
                            let mut s = format!(
                                "Dry-run: would create {} README.md guide(s):\n",
                                plans.len()
                            );
                            for p in &plans {
                                s.push_str(&format!("  • {}\n", p.target_rel));
                            }
                            s.push_str("Run /map scaffold --apply to create these files.");
                            info(s)
                        }
                    }
                    first => {
                        let depth = first.parse::<usize>().unwrap_or(4).clamp(1, 8);
                        let nav = crate::nav::build_workspace_map(&self.cwd, depth, 1200);
                        let mut s = format!(
                            "Workspace Map (depth {depth}, {}/{} folders documented, ~{} est tokens):\n{}\n",
                            nav.documented_folders,
                            nav.total_folders,
                            nav.estimated_tokens,
                            nav.compact_map
                        );
                        if nav.missing_folders.is_empty() {
                            s.push_str("All scanned folders have a .md guide.");
                        } else {
                            s.push_str(&format!(
                                "Missing .md guides ({}): {}",
                                nav.missing_folders.len(),
                                nav.missing_folders
                                    .iter()
                                    .take(20)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                            if nav.missing_folders.len() > 20 {
                                s.push_str(&format!(
                                    " … (+{} more)",
                                    nav.missing_folders.len() - 20
                                ));
                            }
                            s.push_str("\nTip: /map audit · /map scaffold [--apply]");
                        }
                        info(s)
                    }
                }
            }
            "providers" => {
                let mut parts = args.split_whitespace();
                match parts.next().unwrap_or("") {
                    "" | "list" | "status" => {
                        let statuses =
                            crate::auth::provider_statuses(&self.registry, &self.agent_dir);
                        info(crate::auth::format_provider_status_table(&statuses))
                    }
                    "import" => {
                        let filter = parts.next();
                        let home = crate::settings::home_dir();
                        let report = crate::auth::import_external_credentials(
                            &home,
                            &self.agent_dir,
                            &self.registry,
                            filter,
                        )?;
                        let first = report.imported.first().map(|c| c.provider.clone());
                        let switched = self.refresh_auth_and_registry(first.as_deref())?;
                        if report.imported.is_empty() {
                            return info(
                                "No external CLI credentials found to import (checked Pi, OpenCode, Command Code, Codex, GitHub Copilot)."
                                    .into(),
                            );
                        }
                        let mut msg = format!("Imported {} provider(s):\n", report.imported.len());
                        for c in &report.imported {
                            msg.push_str(&format!(
                                "  ● {} ({}, {}) from {}\n",
                                c.provider,
                                if c.is_oauth { "oauth" } else { "api_key" },
                                c.masked_key,
                                c.source_name
                            ));
                        }
                        if let Some(m) = switched {
                            msg.push_str(&format!("Active model switched to {m}."));
                        }
                        info(msg.trim_end().to_string())
                    }
                    "test" => {
                        let client = crate::provider::http_client()?;
                        let targets: Vec<String> = match parts.next() {
                            Some(p) => {
                                let canon =
                                    self.registry.canonical_provider_name(p).ok_or_else(|| {
                                        AgentError::Invalid(format!("unknown provider '{p}'"))
                                    })?;
                                vec![canon.to_string()]
                            }
                            None => crate::auth::connected_remote_providers(
                                &self.registry,
                                &self.agent_dir,
                            )
                            .into_iter()
                            .map(|s| s.provider)
                            .collect(),
                        };
                        if targets.is_empty() {
                            return info(
                                "No remote providers connected to test. Run /login <provider> first."
                                    .into(),
                            );
                        }
                        let mut out = String::from("Connection test results:\n");
                        for target in targets {
                            let res = crate::auth::test_provider_connection(
                                &client,
                                &self.registry,
                                &target,
                                &self.agent_dir,
                            )
                            .await?;
                            out.push_str(&format!(
                                "  {} {:<18} {}\n",
                                if res.ok { "●" } else { "✗" },
                                res.provider,
                                res.message
                            ));
                        }
                        info(out.trim_end().to_string())
                    }
                    other => Err(AgentError::Invalid(format!(
                        "unknown /providers subcommand '{other}' (use list, test [provider], or import)"
                    ))),
                }
            }
            "login" | "connect" => {
                if args.is_empty() {
                    let statuses = crate::auth::provider_statuses(&self.registry, &self.agent_dir);
                    let mut out = crate::auth::format_provider_status_table(&statuses);
                    out.push_str(
                        "\n\nUsage:\n  /login <provider> <api_key>   Save API key\n  /login opencode public        Enable OpenCode free tier\n  /login import                 Import from Pi/OpenCode/CommandCode/Codex/Copilot",
                    );
                    return info(out);
                }
                let mut parts = args.splitn(2, char::is_whitespace);
                let target = parts.next().unwrap_or("").trim();
                let secret = parts.next().map(str::trim).unwrap_or("");
                if target.eq_ignore_ascii_case("import") {
                    let home = crate::settings::home_dir();
                    let filter = (!secret.is_empty()).then_some(secret);
                    let report = crate::auth::import_external_credentials(
                        &home,
                        &self.agent_dir,
                        &self.registry,
                        filter,
                    )?;
                    let first = report.imported.first().map(|c| c.provider.clone());
                    let switched = self.refresh_auth_and_registry(first.as_deref())?;
                    if report.imported.is_empty() {
                        return info(
                            "No external CLI credentials found (checked Pi, OpenCode, Command Code, Codex, GitHub Copilot)."
                                .into(),
                        );
                    }
                    let mut msg = format!("Imported {} provider(s):\n", report.imported.len());
                    for c in &report.imported {
                        msg.push_str(&format!(
                            "  ● {} ({}) from {}\n",
                            c.provider, c.masked_key, c.source_name
                        ));
                    }
                    if let Some(m) = switched {
                        msg.push_str(&format!("Active model switched to {m}."));
                    }
                    return info(msg.trim_end().to_string());
                }
                let p_info = self
                    .registry
                    .provider(target)
                    .ok_or_else(|| {
                        AgentError::Invalid(format!(
                            "unknown provider '{target}'. Run /providers to see available providers."
                        ))
                    })?
                    .clone();
                if secret.is_empty() {
                    let methods: Vec<&str> =
                        p_info.login_methods.iter().map(|m| m.label()).collect();
                    let mut msg = format!(
                        "{} ({})\n  Base URL: {}\n  Methods: {}\n",
                        p_info.display(),
                        p_info.name,
                        p_info.base_url,
                        methods.join(", ")
                    );
                    if let Some(env) = &p_info.api_key_env {
                        msg.push_str(&format!("  Env var: {env}\n"));
                    }
                    if let Some(url) = &p_info.key_url {
                        msg.push_str(&format!("  Get key: {url}\n"));
                    }
                    msg.push_str(&format!("  Connect: /login {} <api_key>", p_info.name));
                    if p_info.name == "opencode" {
                        msg.push_str("   (or: /login opencode public)");
                    }
                    return info(msg);
                }
                let mut store = crate::auth::AuthStore::load(&self.agent_dir)?;
                let label = if secret.eq_ignore_ascii_case("public") {
                    Some("public free tier".into())
                } else {
                    None
                };
                store.set_api_key(&p_info.name, secret, label);
                store.save(&self.agent_dir)?;
                let masked = crate::auth::mask_secret(secret);
                let switched = self.refresh_auth_and_registry(Some(&p_info.name))?;
                let mut msg = format!(
                    "Connected {} ({}) — key saved to auth.json ({masked}).",
                    p_info.display(),
                    p_info.name
                );
                if let Some(m) = switched {
                    msg.push_str(&format!(" Active model switched to {m}."));
                }
                info(msg)
            }
            "logout" => {
                if args.is_empty() {
                    let store = crate::auth::AuthStore::load(&self.agent_dir)?;
                    if store.entries.is_empty() {
                        return info("No saved provider logins in auth.json.".into());
                    }
                    let names: Vec<String> = store.entries.keys().cloned().collect();
                    return info(format!(
                        "Saved logins: {}\nUsage: /logout <provider>  or  /logout all",
                        names.join(", ")
                    ));
                }
                let mut store = crate::auth::AuthStore::load(&self.agent_dir)?;
                if args.eq_ignore_ascii_case("all") {
                    let n = store.clear_all();
                    store.save(&self.agent_dir)?;
                    self.refresh_auth_and_registry(None)?;
                    return info(format!("Removed {n} saved credential(s) from auth.json."));
                }
                let canonical = self
                    .registry
                    .canonical_provider_name(args)
                    .unwrap_or(args)
                    .to_string();
                let removed = store.remove(&canonical) || store.remove(args);
                if removed {
                    store.save(&self.agent_dir)?;
                    self.refresh_auth_and_registry(None)?;
                    info(format!("Logged out of {canonical}."))
                } else {
                    info(format!("No saved login found for '{canonical}'."))
                }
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
                self.restore_task_state();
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
                let active = self.active_skills();
                match self.gate.role.as_ref() {
                    Some(r) => s.push_str(&format!(
                        "Skills ({} active for {} / {} discovered):\n",
                        active.len(),
                        r.name,
                        self.skills.len()
                    )),
                    None => s.push_str(&format!("Skills ({}):\n", active.len())),
                }
                for k in active {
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

/// Appends the structured task state to a compaction summary, so the
/// plan, criteria, decisions, files and checks survive it verbatim.
fn append_task_state(summary: &mut String, task: &Mutex<crate::state::TaskState>) {
    if let Ok(st) = task.lock()
        && !st.is_empty()
    {
        summary.push_str(&format!(
            "\n\n<task-state>\nStructured state kept by the harness (authoritative):\n{}\n</task-state>",
            st.render()
        ));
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

/// Compaction through the router (`summarize` class: a small model when
/// one is configured or derived), falling back along the chain and
/// finally to the selected model.
async fn compact_routed(
    router: &Arc<crate::router::Router>,
    provider: &Arc<dyn Provider>,
    model: &ModelInfo,
    messages: &[Message],
    keep_recent_tokens: u32,
    instructions: Option<&str>,
    abort: &AbortSignal,
) -> Result<Option<compaction::Compacted>> {
    let scope = crate::router::RouteScope {
        class: Some(crate::router::TaskClass::Summarize),
        ..Default::default()
    };
    let route = router.route(&crate::router::RouteQuery {
        class: crate::router::TaskClass::Summarize,
        current: model,
        current_provider: provider,
        input_tokens: context_tokens(messages),
        run_spent_usd: 0.0,
        run_budget_usd: None,
        escalate: 0,
        scope: &scope,
    })?;
    let n = route.candidates.len();
    for (i, c) in route.candidates.iter().enumerate() {
        let started = std::time::Instant::now();
        match compaction::compact(
            c.provider.as_ref(),
            &c.model,
            messages,
            keep_recent_tokens,
            instructions,
            abort,
        )
        .await
        {
            Ok(out) => {
                let usage = out.as_ref().map(|o| o.usage).unwrap_or_default();
                router.record_success(&c.model, started.elapsed(), &usage);
                return Ok(out);
            }
            Err(e) => {
                router.record_failure(&c.model, &e);
                if i + 1 == n || abort.is_aborted() || !crate::router::fallback_worthy(&e) {
                    return Err(e);
                }
            }
        }
    }
    Ok(None)
}

fn build_provider(
    registry: &ModelRegistry,
    model: &ModelInfo,
    agent_dir: &Path,
) -> Result<Arc<dyn Provider>> {
    let auth = crate::auth::resolve_auth(registry, &model.provider, agent_dir);
    let info = registry.provider(&model.provider);
    let env = info.and_then(|p| p.api_key_env.clone());
    let auth_header = info.map(|p| p.auth_header).unwrap_or_default();
    let extra_headers = info.map(|p| p.extra_headers.clone()).unwrap_or_default();
    create_provider_with_options(
        model,
        auth.secret,
        env,
        auth_header,
        auth.is_oauth,
        extra_headers,
    )
}

/// Models tried first, best first: the default model and the pool an
/// independent review model is picked from.
const PREFERRED_MODELS: &[&str] = &[
    "anthropic/claude-sonnet-4-5",
    "openai/gpt-5",
    "openai-codex/gpt-5-codex",
    "google/gemini-2.5-pro",
    "opencode/claude-sonnet-4-5",
    "commandcode/claude-sonnet-4-5",
    "github-copilot/gpt-4.1",
    "openrouter/anthropic/claude-sonnet-4.5",
    "xai/grok-4",
    "deepseek/deepseek-chat",
    "groq/moonshotai/kimi-k2-instruct",
    "mistral/codestral-latest",
    "cerebras/qwen-3-coder-480b",
];

/// The model router for this session: models from connected providers
/// only, built on demand. With a provider override (tests) every model
/// is served by that provider.
fn build_router(
    settings: &crate::router::RouterSettings,
    registry: &ModelRegistry,
    agent_dir: &Path,
    override_provider: Option<Arc<dyn Provider>>,
) -> crate::router::Router {
    use std::collections::HashMap;
    let mut connected: HashMap<String, bool> = HashMap::new();
    let mut is_connected = |m: &ModelInfo| -> bool {
        *connected.entry(m.provider.clone()).or_insert_with(|| {
            m.api == crate::model::Api::Scripted
                || crate::auth::resolve_auth(registry, &m.provider, agent_dir)
                    .source
                    .is_connected()
        })
    };
    let catalog: Vec<ModelInfo> = registry
        .models()
        .iter()
        .filter(|m| is_connected(m))
        .cloned()
        .collect();
    let review_pool: Vec<String> = PREFERRED_MODELS
        .iter()
        .filter_map(|s| registry.find(s).ok())
        .filter(|m| is_connected(m))
        .map(|m| crate::router::spec_of(&m))
        .collect();
    let ok: std::collections::HashSet<String> = connected
        .into_iter()
        .filter_map(|(p, c)| c.then_some(p))
        .collect();
    let reg = registry.clone();
    let dir = agent_dir.to_path_buf();
    let factory: crate::router::ModelFactory = Arc::new(move |spec: &str| {
        let m = reg.find(spec)?;
        if let Some(p) = &override_provider {
            return Ok((m, p.clone()));
        }
        let connected = ok.contains(&m.provider)
            || crate::auth::resolve_auth(&reg, &m.provider, &dir)
                .source
                .is_connected();
        if !connected {
            return Err(AgentError::Config(format!(
                "no credentials for provider {} (/login {})",
                m.provider, m.provider
            )));
        }
        let p = build_provider(&reg, &m, &dir)?;
        Ok((m, p))
    });
    crate::router::Router::new(settings.clone(), Some(factory), catalog, review_pool)
}

/// First model with an available key/OAuth token, else the offline scripted model.
fn default_model(registry: &ModelRegistry, agent_dir: &Path) -> ModelInfo {
    for spec in PREFERRED_MODELS.iter().copied() {
        if let Ok(m) = registry.find(spec)
            && resolve_api_key(registry, &m.provider, agent_dir).is_some()
        {
            return m;
        }
    }
    if let Some(connected) = crate::auth::connected_remote_providers(registry, agent_dir).first()
        && let Some(m) = registry.default_model_for_provider(&connected.provider)
    {
        return m;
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
