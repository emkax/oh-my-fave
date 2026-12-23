//! `parallel`: runs several subagent tasks as a dependency graph (see
//! `crate::parallel` for scheduling, ownership, isolation and merging) and
//! returns one aggregated report with the measured speedup.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Value, json};

use super::task::{ChildOverrides, SubagentEnv, final_report, run_child};
use super::{
    CallScope, MAX_OUTPUT_BYTES, Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_u64,
    truncate_head,
};
use crate::abort::AbortSignal;
use crate::agent::{Agent, RunOutcome};
use crate::parallel::{
    Isolated, Isolation, MergeAction, ParallelSettings, Schedule, TaskSpec, merge_action, metrics,
    owns, parse_tasks, plan, write_bytes,
};
use crate::permission::{CallFacts, Decision, Mode, WriteScope};
use crate::provider::BoxFuture;
use crate::subagent::child_policy;
use crate::types::Usage;

pub struct ParallelTool {
    env: SubagentEnv,
    settings: ParallelSettings,
}

impl ParallelTool {
    pub fn new(env: SubagentEnv, settings: ParallelSettings) -> Self {
        Self { env, settings }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Pending,
    Running,
    Done,
    Failed(String),
    Skipped(String),
}

impl Status {
    fn label(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed(_) => "failed",
            Self::Skipped(_) => "skipped",
        }
    }
}

#[derive(Debug, Default, Clone, serde::Serialize)]
struct MergeReport {
    merged: Vec<String>,
    /// Merged with `git merge-file` (both sides changed).
    three_way: Vec<String>,
    /// (path, reason, the task's diff)
    conflicts: Vec<(String, String, String)>,
    /// (path, reason)
    rejected: Vec<(String, String)>,
    /// Changed by a worker that failed, left in its worktree.
    discarded: Vec<String>,
}

struct WorkerResult {
    i: usize,
    out: Option<RunOutcome>,
    tool_calls: usize,
    setup_error: Option<String>,
    timed_out: bool,
    iso: Option<Isolated>,
    /// Files a shared-workspace worker changed.
    shared_files: Vec<String>,
    model: String,
    mode: Mode,
    span: (u64, u64),
}

fn secs(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… [truncated]", &s[..end])
}

impl Tool for ParallelTool {
    fn name(&self) -> &'static str {
        "parallel"
    }

    fn description(&self) -> String {
        format!(
            "Run 2-{} subagent tasks as a dependency graph, up to {} at once, and get one combined report. Use only for \
             independent work (e.g. inspect backend, frontend and tests at the same time); for one task use task. Each \
             task: {{id, prompt, agent?, after?: [ids], writes?: [globs]}}. A task starts when the tasks in `after` are \
             done and receives their reports. A task that changes files must list the files it owns in `writes`; it \
             cannot write elsewhere, tasks whose files may overlap run one after another, and in git each writer works \
             in its own worktree whose changes are merged back (conflicts are reported). The report includes the \
             measured speedup over running the tasks in order.",
            self.settings.max_tasks, self.settings.max_workers
        )
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string"},
                            "prompt": {"type": "string", "description": "Complete instructions; the task sees nothing else"},
                            "agent": {"type": "string", "description": "Subagent (default general)"},
                            "after": {"type": "array", "items": {"type": "string"}},
                            "writes": {"type": "array", "items": {"type": "string"}, "description": "Globs this task owns"},
                            "description": {"type": "string"}
                        },
                        "required": ["prompt"]
                    }
                },
                "maxParallel": {"type": "integer", "minimum": 1}
            },
            "required": ["tasks"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Delegate
    }

    fn summary(&self, args: &Value) -> String {
        let ids: Vec<String> = args["tasks"]
            .as_array()
            .map(|a| {
                a.iter()
                    .enumerate()
                    .map(|(i, t)| {
                        t["id"]
                            .as_str()
                            .map_or_else(|| format!("t{}", i + 1), String::from)
                    })
                    .collect()
            })
            .unwrap_or_default();
        format!("{} tasks: {}", ids.len(), ids.join(", "))
    }

    fn execute<'a>(
        &'a self,
        _args: Value,
        _ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async { ToolOutput::error("parallel can only run inside the agent loop") })
    }

    fn execute_scoped<'a>(
        &'a self,
        args: Value,
        scope: CallScope<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move { self.run(args, scope).await })
    }
}

impl ParallelTool {
    async fn run(&self, args: Value, scope: CallScope<'_>) -> ToolOutput {
        let parent = scope.agent;
        if parent.ctx.depth > 0 {
            return ToolOutput::error("Subagents cannot start parallel tasks.");
        }
        let specs = match parse_tasks(&args, self.settings.max_tasks.max(2)) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("No tasks started: {e}.")),
        };
        // Which tasks can change files, from the mode and role they would get.
        let mut writer = Vec::with_capacity(specs.len());
        for t in &specs {
            let Some(def) = self.env.agents.iter().find(|d| d.name == t.agent) else {
                let names: Vec<&str> = self.env.agents.iter().map(|d| d.name.as_str()).collect();
                return ToolOutput::error(format!(
                    "No tasks started: task {} uses unknown agent '{}' (available: {}).",
                    t.id,
                    t.agent,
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
                    return ToolOutput::error(format!("No tasks started: task {}: {e}.", t.id));
                }
            };
            let w = policy.mode != Mode::Plan
                && policy
                    .role
                    .as_ref()
                    .is_none_or(|r| !r.write_globs.is_empty());
            if !w && !t.writes.is_empty() {
                return ToolOutput::error(format!(
                    "No tasks started: task {} lists writes, but agent {} is read-only here ({} mode). Remove writes or use a writing agent.",
                    t.id,
                    t.agent,
                    policy.mode.as_str()
                ));
            }
            writer.push(w);
        }
        let sched = match plan(&specs, &writer) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("No tasks started: {e}.")),
        };
        let any_writer = writer.iter().any(|w| *w);
        let in_git = crate::worktree::is_repo(&parent.ctx.cwd);
        let isolation = match self.settings.isolation {
            Isolation::Worktree if any_writer && !in_git => {
                return ToolOutput::error(
                    "No tasks started: parallel.isolation is worktree, but the workspace is not in a git repository.",
                );
            }
            Isolation::Auto | Isolation::Worktree if any_writer && in_git => Isolation::Worktree,
            _ => Isolation::Shared,
        };
        let workers = arg_u64(&args, "maxParallel")
            .map_or(self.settings.max_workers, |n| n as usize)
            .min(self.settings.max_workers)
            .clamp(1, 16);
        for e in &sched.implicit {
            (scope.progress)(&format!(
                "order: {} before {} ({})\n",
                e.before, e.after, e.reason
            ));
        }

        let started = Instant::now();
        let n = specs.len();
        let mut status = vec![Status::Pending; n];
        let mut done: Vec<Option<WorkerResult>> = (0..n).map(|_| None).collect();
        let mut merges: Vec<MergeReport> = vec![MergeReport::default(); n];
        let mut usage = Usage::default();
        let mut running = FuturesUnordered::new();
        loop {
            // Dependents of tasks that did not finish are skipped.
            let mut changed = true;
            while changed {
                changed = false;
                for &i in &sched.order {
                    if status[i] != Status::Pending {
                        continue;
                    }
                    if let Some(&d) = sched.deps[i]
                        .iter()
                        .find(|&&d| matches!(status[d], Status::Failed(_) | Status::Skipped(_)))
                    {
                        status[i] = Status::Skipped(format!("{} did not finish", specs[d].id));
                        changed = true;
                    }
                }
            }
            for &i in &sched.order {
                if running.len() >= workers {
                    break;
                }
                if status[i] != Status::Pending
                    || !sched.deps[i].iter().all(|&d| status[d] == Status::Done)
                {
                    continue;
                }
                if let Some(max) = self.settings.batch_max_tokens
                    && usage.total_tokens >= max
                {
                    status[i] = Status::Skipped(format!(
                        "batch token budget used up ({} of {max})",
                        usage.total_tokens
                    ));
                    continue;
                }
                let prompt = with_reports(&specs, &sched, &done, &merges, i);
                status[i] = Status::Running;
                running
                    .push(self.worker(i, &specs[i], prompt, writer[i], isolation, &scope, started));
            }
            let Some(r) = running.next().await else {
                break;
            };
            let i = r.i;
            if let Some(o) = &r.out {
                usage.add(&o.usage);
            }
            let failure = r.setup_error.clone().or_else(|| {
                let o = r.out.as_ref()?;
                if r.timed_out {
                    Some("stopped: time limit".into())
                } else if o.aborted {
                    Some("aborted".into())
                } else {
                    o.error.clone()
                }
            });
            match &failure {
                Some(e) => {
                    status[i] = Status::Failed(e.clone());
                    if let Some(iso) = &r.iso {
                        merges[i].discarded = iso.changes().0.into_iter().map(|c| c.rel).collect();
                    }
                }
                None => {
                    status[i] = Status::Done;
                    if let Some(iso) = &r.iso {
                        merges[i] = self.merge(parent, &specs[i], iso);
                    }
                }
            }
            (scope.progress)(&format!(
                "[{}] {} after {}{}\n",
                specs[i].id,
                status[i].label(),
                secs(r.span.1.saturating_sub(r.span.0)),
                failure
                    .map(|e| format!(": {}", clip(&e, 160)))
                    .unwrap_or_default()
            ));
            // The worktree is removed here, after the merge.
            done[i] = Some(WorkerResult { iso: None, ..r });
            if scope.abort.is_aborted() {
                for s in status.iter_mut().filter(|s| **s == Status::Pending) {
                    *s = Status::Skipped("aborted".into());
                }
            }
        }
        let wall_ms = started.elapsed().as_millis() as u64;
        let spans: Vec<Option<(u64, u64)>> =
            done.iter().map(|d| d.as_ref().map(|r| r.span)).collect();
        let m = metrics(
            &spans,
            &sched.deps,
            &sched.order,
            wall_ms,
            sched.width,
            workers,
        );
        self.render(
            &specs, &sched, &status, &done, &merges, &m, isolation, &usage,
        )
    }

    /// Runs one task to the end in its own worktree (writers in git) or the workspace.
    #[allow(clippy::too_many_arguments)]
    async fn worker<'s>(
        &'s self,
        i: usize,
        spec: &'s TaskSpec,
        prompt: String,
        writer: bool,
        isolation: Isolation,
        scope: &'s CallScope<'s>,
        started: Instant,
    ) -> WorkerResult {
        let parent = scope.agent;
        let t0 = started.elapsed().as_millis() as u64;
        let mut res = WorkerResult {
            i,
            out: None,
            tool_calls: 0,
            setup_error: None,
            timed_out: false,
            iso: None,
            shared_files: Vec::new(),
            model: String::new(),
            mode: parent.gate.mode,
            span: (t0, t0),
        };
        let end = |r: &mut WorkerResult| r.span.1 = started.elapsed().as_millis() as u64;
        if writer && isolation == Isolation::Worktree {
            match Isolated::create(&parent.ctx.cwd).await {
                Ok(iso) => res.iso = Some(iso),
                Err(e) => {
                    res.setup_error = Some(format!("cannot create a worktree: {e}"));
                    end(&mut res);
                    return res;
                }
            }
        }
        let mut stop = parent.ctx.stop.as_ref().clone();
        let lower = |cur: Option<u64>, cap: Option<u64>| match (cur, cap) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        stop.max_tokens = lower(stop.max_tokens, self.settings.worker_max_tokens);
        stop.max_wall_secs = lower(stop.max_wall_secs, self.settings.worker_max_wall_secs);
        stop.max_cost_usd = match (stop.max_cost_usd, self.settings.worker_max_cost_usd) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mut extra_env = Vec::new();
        if let Some(iso) = &res.iso
            && std::env::var_os("CARGO_TARGET_DIR").is_none()
            && !parent
                .ctx
                .extra_env
                .iter()
                .any(|(k, _)| k == "CARGO_TARGET_DIR")
            && iso.top.join("target").is_dir()
        {
            // Reuse compiled dependencies instead of building them again.
            extra_env.push((
                "CARGO_TARGET_DIR".to_string(),
                iso.top.join("target").to_string_lossy().into_owned(),
            ));
        }
        let ov = ChildOverrides {
            cwd: res.iso.as_ref().map(|x| x.cwd.clone()),
            write_scope: (writer && !spec.writes.is_empty()).then(|| WriteScope {
                owner: spec.id.clone(),
                globs: spec.writes.clone(),
            }),
            stop: Some(stop.clone()),
            max_turns: self.settings.worker_max_turns,
            extra_env,
        };
        let prepared = match self.env.prepare(parent, &spec.agent, &ov) {
            Ok(p) => p,
            Err(e) => {
                res.setup_error = Some(e);
                end(&mut res);
                return res;
            }
        };
        res.model = prepared.model_id.clone();
        res.mode = prepared.mode;
        let task_state = prepared.child.ctx.task.clone();
        let id = spec.id.clone();
        let progress = move |s: &str| {
            for l in s.lines() {
                (scope.progress)(&format!("[{id}] {l}\n"));
            }
        };
        let wabort = AbortSignal::new();
        let wscope = CallScope {
            agent: parent,
            call_id: scope.call_id,
            events: scope.events,
            approvals: scope.approvals,
            abort: &wabort,
            progress: &progress,
        };
        (wscope.progress)(&format!(
            "started: {} ({} mode, {}{})",
            spec.agent,
            prepared.mode.as_str(),
            prepared.model_id,
            if res.iso.is_some() {
                ", own worktree"
            } else {
                ""
            }
        ));
        let label = format!("{} {}", spec.id, spec.agent);
        // Hard stop shortly after the time quota (the stop controller
        // checks it only between turns).
        let hard = stop
            .max_wall_secs
            .map(|s| Duration::from_secs(s) + Duration::from_secs(if s < 60 { 2 } else { 30 }));
        let run = run_child(prepared.child, prompt, &wscope, &label, &wabort);
        tokio::pin!(run);
        let parent_abort = scope.abort;
        let limit = async {
            match hard {
                Some(d) => tokio::select! {
                    () = parent_abort.cancelled() => false,
                    () = tokio::time::sleep(d) => true,
                },
                None => {
                    parent_abort.cancelled().await;
                    false
                }
            }
        };
        let (out, transcript) = tokio::select! {
            r = &mut run => r,
            timed_out = limit => {
                res.timed_out = timed_out;
                wabort.abort();
                run.await
            }
        };
        res.tool_calls = transcript.len();
        if res.iso.is_none() && writer {
            res.shared_files = task_state
                .lock()
                .map(|t| t.files_modified.iter().cloned().collect())
                .unwrap_or_default();
            if !res.shared_files.is_empty()
                && let Ok(mut st) = parent.ctx.task.lock()
            {
                st.record_edit(&res.shared_files);
            }
        }
        res.out = Some(out);
        end(&mut res);
        res
    }

    /// Merges a finished writer's changes into the workspace.
    fn merge(&self, parent: &Agent, spec: &TaskSpec, iso: &Isolated) -> MergeReport {
        let mut rep = MergeReport::default();
        let (changes, outside) = iso.changes();
        for p in outside {
            rep.rejected
                .push((p, "outside the workspace folder".into()));
        }
        let mut actions: Vec<(String, std::path::PathBuf, MergeAction)> = Vec::new();
        for c in changes {
            if !owns(&spec.writes, &c.rel) {
                rep.rejected.push((
                    c.rel,
                    format!("not in the task's files ({})", spec.writes.join(", ")),
                ));
                continue;
            }
            let abs = parent.ctx.cwd.join(&c.rel);
            let facts = CallFacts {
                tool: "parallel".into(),
                kind: ToolKind::Edit,
                paths: vec![abs.clone()],
                command: None,
                risk: None,
                risk_reasons: Vec::new(),
                url: None,
                url_has_secret: false,
            };
            if let Decision::Deny { reason } = parent.gate.check(&facts) {
                rep.rejected.push((c.rel, reason));
                continue;
            }
            let ours = std::fs::read(&abs).ok();
            let action = merge_action(c.base.as_deref(), ours.as_deref(), c.theirs.as_deref());
            if let MergeAction::Conflict(why) = &action {
                let old =
                    String::from_utf8_lossy(c.base.as_deref().unwrap_or_default()).into_owned();
                let new =
                    String::from_utf8_lossy(c.theirs.as_deref().unwrap_or_default()).into_owned();
                let (diff, _) = crate::diff::unified(&old, &new, &c.rel, 3);
                rep.conflicts
                    .push((c.rel.clone(), why.clone(), clip(&diff, 3000)));
                continue;
            }
            actions.push((c.rel, abs, action));
        }
        let paths: Vec<std::path::PathBuf> = actions
            .iter()
            .filter(|a| a.2 != MergeAction::Nothing)
            .map(|a| a.1.clone())
            .collect();
        if paths.is_empty() {
            return rep;
        }
        let snap = crate::patch_intel::snapshot(&paths);
        for (rel, abs, action) in actions {
            let r = match &action {
                MergeAction::Write(b) | MergeAction::Merged(b) => write_bytes(&abs, b),
                MergeAction::Delete => std::fs::remove_file(&abs),
                MergeAction::Nothing | MergeAction::Conflict(_) => continue,
            };
            match r {
                Ok(()) => {
                    if matches!(action, MergeAction::Merged(_)) {
                        rep.three_way.push(rel.clone());
                    }
                    rep.merged.push(rel);
                }
                Err(e) => rep.rejected.push((rel, format!("cannot write: {e}"))),
            }
        }
        if let Ok(mut j) = parent.ctx.journal.lock() {
            j.record("parallel", &format!("task {} merge", spec.id), snap);
        }
        parent.ctx.repo.mark_dirty(&paths);
        if let Ok(mut st) = parent.ctx.task.lock() {
            st.record_edit(&rep.merged);
        }
        rep
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &self,
        specs: &[TaskSpec],
        sched: &Schedule,
        status: &[Status],
        done: &[Option<WorkerResult>],
        merges: &[MergeReport],
        m: &crate::parallel::Metrics,
        isolation: Isolation,
        usage: &Usage,
    ) -> ToolOutput {
        let count = |l: &str| status.iter().filter(|s| s.label() == l).count();
        let (ok, failed, skipped) = (count("done"), count("failed"), count("skipped"));
        let mut text = format!(
            "Parallel batch: {ok}/{} done{}{}. Wall {} vs {} if run one after another: {:.2}x speedup, {} saved (peak {} at once, critical path {}, {} isolation).",
            specs.len(),
            if failed > 0 {
                format!(", {failed} failed")
            } else {
                String::new()
            },
            if skipped > 0 {
                format!(", {skipped} skipped")
            } else {
                String::new()
            },
            secs(m.wall_ms),
            secs(m.sequential_ms),
            m.speedup,
            secs(m.saved_ms),
            m.peak_concurrency,
            secs(m.critical_path_ms),
            match isolation {
                Isolation::Worktree => "worktree",
                _ => "shared",
            }
        );
        if sched.width <= 1 {
            text.push_str("\nNote: dependencies and shared files allowed only one task at a time, so this ran in order; separate task calls would have been as fast.");
        }
        for e in &sched.implicit {
            text.push_str(&format!(
                "\nOrdered {} before {}: {}.",
                e.before, e.after, e.reason
            ));
        }
        let per_task = (MAX_OUTPUT_BYTES * 3 / 4 / specs.len().max(1)).min(8000);
        let mut tasks_json = Vec::new();
        for (i, t) in specs.iter().enumerate() {
            let r = done[i].as_ref();
            let out = r.and_then(|r| r.out.as_ref());
            let dur = r.map_or(0, |r| r.span.1.saturating_sub(r.span.0));
            text.push_str(&format!(
                "\n\n## {} ({}, {}",
                t.id,
                t.agent,
                status[i].label()
            ));
            if let Some(o) = out {
                text.push_str(&format!(
                    ", {}, {} turns, {} tokens",
                    secs(dur),
                    o.turns,
                    o.usage.total_tokens
                ));
            }
            text.push(')');
            match &status[i] {
                Status::Failed(e) | Status::Skipped(e) => {
                    text.push_str(&format!("\n{}", clip(e, 300)))
                }
                _ => {}
            }
            let report = out.map(final_report).unwrap_or_default();
            if !report.trim().is_empty() {
                let (body, cut) = truncate_head(report.trim(), 400, per_task);
                text.push_str(&format!("\n{}", body.trim_end()));
                if cut {
                    text.push_str("\n[report truncated]");
                }
            }
            let mg = &merges[i];
            let shared: &[String] = r.map_or(&[], |r| &r.shared_files);
            if !mg.merged.is_empty() {
                text.push_str(&format!(
                    "\nMerged into the workspace: {}",
                    mg.merged.join(", ")
                ));
                if !mg.three_way.is_empty() {
                    text.push_str(&format!(" (three-way: {})", mg.three_way.join(", ")));
                }
            }
            if !shared.is_empty() {
                text.push_str(&format!(
                    "\nChanged in the workspace: {}",
                    shared.join(", ")
                ));
            }
            for (p, why, diff) in &mg.conflicts {
                text.push_str(&format!(
                    "\nCONFLICT {p}: {why}. Not merged; the workspace version is unchanged. The task's change:\n{diff}"
                ));
            }
            if !mg.rejected.is_empty() {
                let list: Vec<String> = mg
                    .rejected
                    .iter()
                    .map(|(p, w)| format!("{p} ({w})"))
                    .collect();
                text.push_str(&format!("\nNot merged: {}", list.join("; ")));
            }
            if !mg.discarded.is_empty() {
                text.push_str(&format!(
                    "\nDiscarded because the task failed: {}",
                    mg.discarded.join(", ")
                ));
            }
            tasks_json.push(json!({
                "id": t.id, "agent": t.agent, "status": status[i].label(),
                "error": match &status[i] { Status::Failed(e) | Status::Skipped(e) => Some(e.clone()), _ => None },
                "after": sched.deps[i].iter().map(|&d| specs[d].id.clone()).collect::<Vec<_>>(),
                "writes": t.writes, "ms": dur, "span": r.map(|r| [r.span.0, r.span.1]),
                "model": r.map(|r| r.model.clone()), "mode": r.map(|r| r.mode.as_str()),
                "turns": out.map(|o| o.turns), "toolCalls": r.map(|r| r.tool_calls),
                "usage": out.map(|o| o.usage), "timedOut": r.is_some_and(|r| r.timed_out),
                "merge": mg, "sharedFiles": shared,
            }));
        }
        let all_merged: BTreeSet<&String> = merges.iter().flat_map(|m| &m.merged).collect();
        let conflicts: usize = merges.iter().map(|m| m.conflicts.len()).sum();
        if !all_merged.is_empty() {
            text.push_str(&format!(
                "\n\n{} file(s) merged; undo reverts the last merge. Verify the combined result.",
                all_merged.len()
            ));
        }
        if conflicts > 0 {
            text.push_str(&format!("\n{conflicts} conflict(s): apply the task's change by hand with edit, or rerun that task."));
        }
        let details = json!({"parallel": {
            "tasks": tasks_json,
            "metrics": m,
            "implicit": sched.implicit,
            "isolation": match isolation { Isolation::Worktree => "worktree", _ => "shared" },
            "usage": usage,
        }});
        let out = if ok == 0 {
            ToolOutput::error(text)
        } else {
            ToolOutput::text(text)
        };
        out.with_details(details)
    }
}

/// The task's prompt with the reports of the tasks it runs after.
fn with_reports(
    specs: &[TaskSpec],
    sched: &Schedule,
    done: &[Option<WorkerResult>],
    merges: &[MergeReport],
    i: usize,
) -> String {
    let deps: Vec<usize> = specs[i]
        .after
        .iter()
        .filter_map(|a| specs.iter().position(|s| &s.id == a))
        .chain(sched.deps[i].iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if deps.is_empty() {
        return specs[i].prompt.clone();
    }
    let mut s = format!("{}\n\n<earlier-results>", specs[i].prompt);
    for d in deps {
        let report = done[d]
            .as_ref()
            .and_then(|r| r.out.as_ref())
            .map(final_report)
            .unwrap_or_default();
        s.push_str(&format!(
            "\nTask {} ({}) finished:\n{}",
            specs[d].id,
            specs[d].agent,
            clip(report.trim(), 4000)
        ));
        let files: Vec<&String> = merges[d]
            .merged
            .iter()
            .chain(done[d].as_ref().map_or(&[][..], |r| &r.shared_files[..]))
            .collect();
        if !files.is_empty() {
            s.push_str(&format!(
                "\nFiles it changed (already in your copy): {}",
                files
                    .iter()
                    .map(|f| f.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    s.push_str("\n</earlier-results>");
    s
}

/// Shared with the runtime so `task` and `parallel` offer the same agents.
pub fn tool(env: SubagentEnv, settings: ParallelSettings) -> Arc<dyn Tool> {
    Arc::new(ParallelTool::new(env, settings))
}
