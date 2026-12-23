//! `task`: starts a subagent with its own context window, runs it to the
//! end and returns its final report.
//!
//! The child gets a gate derived from the caller's (`subagent::child_policy`
//! decides mode and role and never widens them), the caller's tools minus
//! `task`, a fresh todo list and read-tracking, and the caller's abort
//! signal. Its permission requests go to the caller's approval channel, so
//! the user answers them in the same dialog; its tool calls stream into the
//! `task` card as progress lines. Its model usage is reported in the result
//! details and added to the caller's run usage.
//!
//! Calls whose subagent ends up in plan mode are read-only and run in
//! parallel with other read-only calls; a semaphore bounds how many
//! subagents run at once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use super::{
    CallScope, MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES, Progress, Tool, ToolContext, ToolKind,
    ToolOutput, arg_str, clip_line, truncate_head,
};
use crate::abort::AbortSignal;
use crate::agent::{Agent, AgentConfig, AgentEvent, ApprovalSender, Queues, RunHandles};
use crate::context::{ContextFile, PromptInputs, build_system_prompt};
use crate::error::Result;
use crate::model::{ModelInfo, ThinkingLevel};
use crate::permission::Mode;
use crate::provider::{BoxFuture, Provider};
use crate::resources::Skill;
use crate::subagent::{AgentDef, child_policy, child_tools};
use crate::types::{Content, Message};

/// Builds the model and provider for a definition's `model:` field.
pub type ModelResolver = Arc<dyn Fn(&str) -> Result<(ModelInfo, Arc<dyn Provider>)> + Send + Sync>;

/// What the `task` tool needs besides the calling agent.
#[derive(Clone)]
pub struct SubagentEnv {
    pub agents: Vec<AgentDef>,
    pub context_files: Vec<ContextFile>,
    pub skills: Vec<Skill>,
    pub folder_map: Option<String>,
    /// Turn budget per subagent (a definition's `max-turns` may lower or raise
    /// it, never above the caller's own budget).
    pub max_turns: u32,
    pub max_parallel: usize,
    /// `None`: definitions with `model:` use the caller's model (tests, or a
    /// provider override).
    pub resolve_model: Option<ModelResolver>,
}

impl SubagentEnv {
    pub fn new(agents: Vec<AgentDef>) -> Self {
        Self {
            agents,
            context_files: Vec::new(),
            skills: Vec::new(),
            folder_map: None,
            max_turns: 40,
            max_parallel: 4,
            resolve_model: None,
        }
    }
}

pub struct TaskTool {
    env: SubagentEnv,
    slots: Arc<Semaphore>,
}

impl TaskTool {
    pub fn new(env: SubagentEnv) -> Self {
        let n = env.max_parallel.clamp(1, 16);
        Self {
            env,
            slots: Arc::new(Semaphore::new(n)),
        }
    }

    pub fn agents(&self) -> &[AgentDef] {
        &self.env.agents
    }

    fn find(&self, name: &str) -> Option<&AgentDef> {
        self.env.agents.iter().find(|d| d.name == name)
    }

    fn agent_name(args: &Value) -> &str {
        arg_str(args, "agent")
            .or_else(|| arg_str(args, "subagent_type"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("general")
    }
}

const SUBAGENT_FRAME: &str = "# Subagent\nAnother agent started you for one task. You cannot talk to the user: \
your final reply goes back to that agent as your report, so make it self-contained. Work autonomously; do not ask questions. \
You cannot start subagents.";

impl Tool for TaskTool {
    fn name(&self) -> &'static str {
        "task"
    }

    fn description(&self) -> String {
        let mut s = String::from(
            "Start a subagent: a separate agent with its own context window that works on one task and returns a report. \
             Use it to keep large searches or self-contained subtasks out of your context, and to run independent \
             investigations in parallel (several task calls with agent \"explore\" in one message run at the same time). \
             The subagent sees only your prompt, not this conversation, so include the goal, relevant paths and what to \
             report. Its permissions are never wider than yours. The report comes back to you, not to the user, so \
             summarize what matters. Agents:",
        );
        for d in &self.env.agents {
            s.push_str(&format!("\n- {}: {}", d.name, d.description));
        }
        s
    }

    fn parameters(&self) -> Value {
        let names: Vec<&str> = self.env.agents.iter().map(|d| d.name.as_str()).collect();
        json!({
            "type": "object",
            "properties": {
                "description": {"type": "string", "description": "Three to six words shown to the user, e.g. \"Find auth handlers\""},
                "prompt": {"type": "string", "description": "Complete instructions for the subagent: goal, context, paths, constraints and what to report back"},
                "agent": {"type": "string", "enum": names, "description": "Which subagent to start (default general)"}
            },
            "required": ["prompt"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Delegate
    }

    fn summary(&self, args: &Value) -> String {
        let what = arg_str(args, "description")
            .filter(|d| !d.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                let p = arg_str(args, "prompt").unwrap_or("");
                clip_line(p.lines().next().unwrap_or(""), 60)
            });
        format!("{}: {what}", Self::agent_name(args))
    }

    fn parallel_safe(&self, args: &Value, mode: Mode) -> bool {
        mode == Mode::Plan
            || self
                .find(Self::agent_name(args))
                .is_some_and(|d| d.mode == Some(Mode::Plan))
    }

    fn execute<'a>(
        &'a self,
        _args: Value,
        _ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async { ToolOutput::error("task can only run inside the agent loop") })
    }

    fn execute_scoped<'a>(
        &'a self,
        args: Value,
        scope: CallScope<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move { self.run(args, scope).await })
    }
}

impl TaskTool {
    async fn run(&self, args: Value, scope: CallScope<'_>) -> ToolOutput {
        let parent = scope.agent;
        if parent.ctx.depth > 0 {
            return ToolOutput::error(
                "Subagents cannot start subagents. Do this part of the task yourself.",
            );
        }
        let prompt = match arg_str(&args, "prompt").map(str::trim) {
            Some(p) if !p.is_empty() => p.to_string(),
            _ => return ToolOutput::error("missing required string argument 'prompt'"),
        };
        let name = Self::agent_name(&args).to_string();
        let Some(def) = self.find(&name) else {
            let names: Vec<&str> = self.env.agents.iter().map(|d| d.name.as_str()).collect();
            return ToolOutput::error(format!(
                "Unknown subagent '{name}'. Available: {}.",
                names.join(", ")
            ));
        };
        let policy = match child_policy(
            parent.gate.mode,
            parent.gate.role.as_ref(),
            def,
            &parent.ctx.cwd,
        ) {
            Ok(p) => p,
            Err(e) => {
                return ToolOutput::error(format!(
                    "Permission denied: {e}. Do not retry; use another agent or do it yourself."
                ));
            }
        };
        let (model, provider) = match (&def.model, &self.env.resolve_model) {
            (Some(spec), Some(resolve)) => match resolve(spec) {
                Ok(pair) => pair,
                Err(e) => {
                    return ToolOutput::error(format!(
                        "Subagent '{name}' wants model '{spec}', which is not available: {e}"
                    ));
                }
            },
            _ => (parent.config.model.clone(), parent.provider.clone()),
        };
        let mut tools = child_tools(&parent.tools, def, policy.mode);
        let mut ctx = parent.ctx.clone();
        ctx.depth = parent.ctx.depth + 1;
        ctx.read_files = Arc::new(Mutex::new(HashMap::new()));
        ctx.todos = Arc::new(Mutex::new(Vec::new()));
        // Own task state and outputs: the subagent's objective is its prompt.
        ctx.task = Arc::new(Mutex::new(crate::state::TaskState::default()));
        ctx.observations = crate::budget::ObservationStore::new();
        // Routing: explore is cheap retrieval, the reviewer avoids the
        // author's model, a model named in the agent file is used as is.
        ctx.route = crate::router::RouteScope {
            class: match name.as_str() {
                "explore" => Some(crate::router::TaskClass::Explore),
                "reviewer" => Some(crate::router::TaskClass::Review),
                _ => None,
            },
            pinned: def.model.is_some(),
            author: Some(crate::router::spec_of(&parent.config.model)),
        };
        // A fresh context window has seen only the system prompt's guides.
        ctx.guides_seen = Arc::new(Mutex::new(crate::repo::notes::GuideTracker::with_base(
            self.env.context_files.iter().map(|f| f.path.clone()),
        )));
        let role_name = policy.role.as_ref().map(|r| r.name.clone());
        let skills: Vec<Skill> = self
            .env
            .skills
            .iter()
            .filter(|s| s.is_compatible_with(role_name.as_deref()))
            .cloned()
            .collect();
        // The subagent loads tools on its own: same core set as its parent,
        // fresh activations.
        if parent.ctx.tool_set.is_dynamic() {
            let set = crate::tools::loading::ToolSet::new(
                &crate::tools::loading::LoadingSettings::default(),
                &tools,
            );
            tools.retain(|t| t.name() != "tool_search");
            tools.push(Arc::new(crate::tools::loading::ToolSearchTool::new(
                set.clone(),
                &tools,
            )));
            ctx.tool_set = set;
        } else {
            ctx.tool_set = crate::tools::loading::ToolSet::all();
        }
        let specs = crate::tools::loading::active_specs(&tools, &ctx.tool_set);
        let deferred = crate::tools::loading::deferred_index(&tools, &ctx.tool_set);
        let append = if def.instructions.trim().is_empty() {
            SUBAGENT_FRAME.to_string()
        } else {
            format!("{SUBAGENT_FRAME}\n\n{}", def.instructions.trim())
        };
        let system_prompt = build_system_prompt(&PromptInputs {
            cwd: &ctx.cwd,
            tools: &specs,
            context_files: &self.env.context_files,
            skills: &skills,
            mode: policy.mode,
            role: policy.role.as_ref(),
            custom: None,
            append: Some(&append),
            folder_map: self.env.folder_map.as_deref(),
            model_name: &model.name,
            deferred: &deferred,
        });
        let thinking = if model.reasoning {
            parent.config.thinking
        } else {
            ThinkingLevel::Off
        };
        let max_turns = def
            .max_turns
            .unwrap_or(self.env.max_turns)
            .min(parent.config.max_turns)
            .max(1);
        let model_id = format!("{}/{}", model.provider, model.id);
        let child = Agent {
            config: AgentConfig {
                model,
                thinking,
                system_prompt,
                max_turns,
                retry: parent.config.retry.clone(),
                steering_mode: parent.config.steering_mode,
                follow_up_mode: parent.config.follow_up_mode,
            },
            provider,
            tools,
            ctx,
            gate: Arc::new(parent.gate.derive(policy.mode, policy.role.clone())),
            queues: Arc::new(Queues::default()),
            before_request: None,
            on_message: None,
        };

        let permit = if let Ok(p) = self.slots.clone().try_acquire_owned() {
            p
        } else {
            (scope.progress)("waiting for a free subagent slot…\n");
            tokio::select! {
                p = self.slots.clone().acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => return ToolOutput::error("subagent slots are closed"),
                },
                () = scope.abort.cancelled() => {
                    return ToolOutput::error("Aborted before the subagent started.");
                }
            }
        };
        let role_label = role_name
            .as_deref()
            .map(|r| format!(", role {r}"))
            .unwrap_or_default();
        (scope.progress)(&format!(
            "{name} subagent started ({} mode{role_label}, {model_id})\n",
            policy.mode.as_str()
        ));

        let (etx, erx) = mpsc::unbounded_channel::<AgentEvent>();
        let (atx, arx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
        let abort = scope.abort;
        let run = async move {
            let out = child
                .run(
                    &[],
                    vec![Content::text(prompt)],
                    RunHandles {
                        events: &etx,
                        approvals: &atx,
                        abort,
                    },
                )
                .await;
            drop(etx);
            drop(atx);
            out
        };
        let relay = relay(erx, arx, &scope, &name);
        let (out, transcript) = tokio::join!(run, relay);
        drop(permit);

        let report = out
            .new_messages
            .iter()
            .rev()
            .find_map(|m| match m {
                Message::Assistant(a) if !a.text().trim().is_empty() => Some(a.text()),
                _ => None,
            })
            .unwrap_or_default();
        let (mut body, cut) = truncate_head(report.trim(), MAX_OUTPUT_LINES, MAX_OUTPUT_BYTES);
        if cut {
            body.push_str("\n[report truncated]");
        }
        let failed = out.aborted || out.error.is_some();
        let mut text = if out.aborted {
            format!("Subagent stopped by the user before it finished.\n\n{body}")
        } else if let Some(e) = &out.error {
            format!("Subagent failed: {e}\n\n{body}")
        } else if body.is_empty() {
            "(The subagent finished without a report.)".into()
        } else {
            body
        };
        text = parent.ctx.redactor.redact(text.trim_end());
        text.push_str(&format!(
            "\n\n[{name} subagent: {} mode{role_label}, {} turns, {} tool calls, {} tokens]",
            policy.mode.as_str(),
            out.turns,
            transcript.len(),
            out.usage.total_tokens
        ));
        let mut result = if failed {
            ToolOutput::error(text)
        } else {
            ToolOutput::text(text)
        };
        result = result.with_details(json!({"subagent": {
            "agent": name,
            "description": arg_str(&args, "description"),
            "mode": policy.mode.as_str(),
            "role": role_name,
            "model": model_id,
            "turns": out.turns,
            "toolCalls": transcript.len(),
            "usage": out.usage,
            "aborted": out.aborted,
            "error": out.error,
            "transcript": transcript,
        }}));
        result
    }
}

/// Relays a subagent's events until its channels close: permission
/// requests and resolutions go to the caller unchanged (labelled with the
/// agent name), tool calls and intermediate text become progress lines.
/// Approval senders are forwarded after their request event because the
/// event channel is polled first and the child always sends the event
/// before the sender.
async fn relay(
    mut erx: mpsc::UnboundedReceiver<AgentEvent>,
    mut arx: mpsc::UnboundedReceiver<(String, ApprovalSender)>,
    scope: &CallScope<'_>,
    name: &str,
) -> Vec<Value> {
    let mut transcript = Vec::new();
    let mut summaries: HashMap<String, String> = HashMap::new();
    let (mut events_open, mut approvals_open) = (true, true);
    while events_open || approvals_open {
        tokio::select! {
            biased;
            e = erx.recv(), if events_open => match e {
                None => events_open = false,
                Some(e) => relay_event(e, scope, name, &mut summaries, &mut transcript),
            },
            a = arx.recv(), if approvals_open => match a {
                None => approvals_open = false,
                // If the caller has no approval channel, dropping the sender denies.
                Some(pair) => { let _ = scope.approvals.send(pair); }
            },
        }
    }
    transcript
}

fn relay_event(
    e: AgentEvent,
    scope: &CallScope<'_>,
    name: &str,
    summaries: &mut HashMap<String, String>,
    transcript: &mut Vec<Value>,
) {
    let progress = scope.progress;
    match e {
        AgentEvent::PermissionRequest {
            id,
            call,
            summary,
            reason,
            preview,
            suggested_rule,
        } => {
            let _ = scope.events.send(AgentEvent::PermissionRequest {
                id,
                call,
                summary: format!("{name} subagent: {summary}"),
                reason,
                preview,
                suggested_rule,
            });
        }
        e @ AgentEvent::PermissionResolved { .. } => {
            let _ = scope.events.send(e);
        }
        AgentEvent::ToolExecutionStart { call, summary } => {
            progress(&format!("→ {} {}\n", call.name, clip_line(&summary, 160)));
            summaries.insert(call.id, summary);
        }
        AgentEvent::ToolExecutionEnd { call, result } => {
            let summary = summaries.remove(&call.id).unwrap_or_default();
            if result.is_error {
                let first = result.text();
                let first = first.lines().next().unwrap_or("");
                progress(&format!("  ✗ {}\n", clip_line(first, 200)));
            }
            transcript
                .push(json!({"tool": call.name, "summary": summary, "isError": result.is_error}));
        }
        AgentEvent::MessageEnd {
            message: Message::Assistant(a),
        } if !a.tool_calls().is_empty() => {
            let text = a.text();
            if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
                progress(&format!("  {}\n", clip_line(line, 160)));
            }
        }
        AgentEvent::Notice { message, .. } => progress(&format!("  ! {message}\n")),
        AgentEvent::AutoRetryStart {
            attempt,
            max_attempts,
            error,
            ..
        } => progress(&format!("  retry {attempt}/{max_attempts}: {error}\n")),
        _ => {}
    }
}
