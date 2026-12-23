//! Structured task state that survives long runs and compaction.
//!
//! Two sources fill it:
//!
//! - the model, through the `plan` tool: objective, steps with status,
//!   acceptance criteria, decisions and open issues;
//! - the agent loop, from tool calls: files read and modified, checks and
//!   tests run with their result, and errors.
//!
//! It is persisted in the session as a Pi `custom` entry
//! (`customType: "ohmyfave.task_state"`), restored on resume, appended to
//! every compaction summary, and recited to the model every few turns, so
//! the plan and the evidence stay in view after old messages are gone.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CUSTOM_TYPE: &str = "ohmyfave.task_state";
const MAX_ERRORS: usize = 8;
const MAX_RUNS: usize = 12;
/// Longer plans are rejected: they are usually abstract and go stale.
pub const MAX_STEPS: usize = 12;
/// Steps longer than this are flagged as too broad.
const LONG_STEP_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Blocked,
    Skipped,
}

impl StepStatus {
    pub fn parse(s: &str) -> Option<Self> {
        Some(
            match s
                .trim()
                .to_ascii_lowercase()
                .replace(['-', ' '], "_")
                .as_str()
            {
                "pending" | "todo" => Self::Pending,
                "in_progress" | "active" | "doing" => Self::InProgress,
                "completed" | "done" | "complete" => Self::Completed,
                "blocked" => Self::Blocked,
                "skipped" | "cancelled" | "canceled" => Self::Skipped,
                _ => return None,
            },
        )
    }

    fn mark(self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[>]",
            Self::Completed => "[x]",
            Self::Blocked => "[!]",
            Self::Skipped => "[-]",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress | Self::Blocked)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub task: String,
    #[serde(default)]
    pub status: StepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriterionStatus {
    #[default]
    Unverified,
    Passed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Criterion {
    pub text: String,
    #[serde(default)]
    pub status: CriterionStatus,
    /// What showed it passed or failed (a command and its result).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub text: String,
    #[serde(default)]
    pub resolved: bool,
}

/// One check or test run the agent made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckRecord {
    /// diagnostics | test | verify
    pub kind: String,
    pub command: String,
    pub passed: bool,
    pub summary: String,
    pub turn: u32,
    /// Files modified count when this ran, to tell stale results from fresh.
    #[serde(default)]
    pub edits_at: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorRecord {
    pub tool: String,
    pub kind: String,
    pub message: String,
    pub turn: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskState {
    pub objective: String,
    pub steps: Vec<Step>,
    pub acceptance: Vec<Criterion>,
    pub decisions: Vec<String>,
    pub issues: Vec<Issue>,
    pub files_modified: BTreeSet<String>,
    pub files_read: BTreeSet<String>,
    pub checks: Vec<CheckRecord>,
    pub errors: Vec<ErrorRecord>,
    /// Number of successful file changes, in order (for "edits since last check").
    pub edit_count: usize,
    pub turn: u32,
    /// Tests that failed before any change (from runs before the first
    /// edit, or a baseline run on HEAD).
    pub baseline_failures: BTreeSet<String>,
    /// A baseline exists, so other failures are regressions.
    pub baseline_known: bool,
    /// Failing tests from the latest run.
    pub last_failures: Vec<String>,
    /// Bumped whenever the steps change (replaced, added, revised, status).
    pub plan_rev: u32,
    /// `edit_count` when the steps last changed.
    pub plan_edits_at: usize,
}

/// Something the plan no longer matches, found from the recorded evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    /// Same key, same situation: report it once.
    pub key: String,
    pub message: String,
}

/// Recognizes a test runner command.
pub fn is_test_command(cmd: &str) -> bool {
    let c = cmd.trim();
    let c = c
        .strip_prefix("timeout ")
        .map_or(c, |r| r.split_once(' ').map_or(r, |(_, x)| x));
    let pats = [
        "cargo test",
        "cargo nextest",
        "npm test",
        "npm run test",
        "pnpm test",
        "pnpm run test",
        "yarn test",
        "bun test",
        "node --test",
        "npx jest",
        "npx vitest",
        "jest",
        "vitest",
        "pytest",
        "python -m pytest",
        "python3 -m pytest",
        "python -m unittest",
        "python3 -m unittest",
        "go test",
        "mvn test",
        "gradle test",
        "./gradlew test",
        "make test",
        "ctest",
        "dotnet test",
        "rspec",
        "bundle exec rspec",
        "phpunit",
        "mix test",
        "deno test",
        "swift test",
    ];
    c.split("&&").chain(c.split(';')).any(|part| {
        let p = part.trim();
        let p = p
            .split_whitespace()
            .skip_while(|w| w.contains('=') && !w.starts_with('-'))
            .collect::<Vec<_>>()
            .join(" ");
        pats.iter()
            .any(|t| p == *t || p.starts_with(&format!("{t} ")))
    })
}

/// A one-line summary of test output: the runner's own summary line if
/// there is one, else the last non-empty line.
pub fn test_summary(output: &str) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let pick = lines.iter().rev().find(|l| {
        let low = l.to_ascii_lowercase();
        low.starts_with("test result:")
            || (low.contains("passed") || low.contains("failed") || low.contains("failing"))
                && (low.chars().any(|c| c.is_ascii_digit()))
            || low.starts_with("ok ") && low.contains("tests")
            || low.starts_with("tests ")
    });
    pick.or(lines.last())
        .map(|l| l.chars().take(160).collect())
        .unwrap_or_default()
}

fn clip(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(n).collect::<String>())
    }
}

/// Openings of steps that describe activity rather than a change or check.
const VAGUE_STARTS: &[&str] = &[
    "understand",
    "analyze",
    "analyse",
    "explore",
    "investigate",
    "research",
    "study",
    "look into",
    "look at",
    "think about",
    "consider",
    "figure out",
    "familiarize",
    "get familiar",
    "review the code",
    "review code",
    "go through",
    "make sure everything",
    "ensure everything",
    "improve",
    "clean up",
    "handle",
    "finalize",
    "wrap up",
];

/// A step names something concrete: a path, a symbol, a command or a test.
fn is_anchored(task: &str) -> bool {
    static ANCHOR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = ANCHOR.get_or_init(|| {
        regex::Regex::new(
            r"`[^`]+`|[\w\-]+/[\w.\-/]+|\b\w+\.[A-Za-z]{1,5}\b|\w+::\w+|\b[a-z]+[A-Z]\w*|\b[A-Z][a-z0-9]+[A-Z]\w*|\b[a-z0-9]+_[a-z0-9_]+\b|\w+\(\)",
        )
        .expect("anchor pattern")
    });
    re.is_match(task)
}

impl TaskState {
    /// Notes about steps that are too broad or abstract to act on.
    pub fn plan_lint(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for (i, st) in self.steps.iter().enumerate() {
            let low = st.task.trim().to_ascii_lowercase();
            if let Some(j) = seen.iter().position(|p| *p == low) {
                notes.push(format!("step {} repeats step {}", i + 1, j + 1));
            }
            seen.push(low.clone());
            if st.status.is_open()
                && VAGUE_STARTS.iter().any(|v| low.starts_with(v))
                && !is_anchored(&st.task)
            {
                notes.push(format!(
                    "step {} (\"{}\") names no file, symbol, command or test; say what will change or be checked",
                    i + 1,
                    clip(&st.task, 60)
                ));
            } else if st.task.chars().count() > LONG_STEP_CHARS {
                notes.push(format!(
                    "step {} is long; split it or move the detail into a note",
                    i + 1
                ));
            }
        }
        notes
    }

    /// Where the recorded evidence says the plan is out of date.
    pub fn drift(&self) -> Option<Drift> {
        if self.steps.is_empty() {
            return None;
        }
        let open = self.remaining();
        let latest = self.last_check(None);
        // 1. Every step is closed, but the current code fails a check.
        if open.is_empty()
            && let Some(c) = latest
            && !c.passed
            && c.edits_at == self.edit_count
        {
            return Some(Drift {
                key: format!(
                    "closed-failing:{}:{}:{}",
                    self.plan_rev, self.edit_count, c.turn
                ),
                message: format!(
                    "Every plan step is closed, but the latest {} failed ({}). Add a step for the failure or reopen the step it belongs to.",
                    c.kind, c.summary
                ),
            });
        }
        // 2. The same kind of check failed twice in a row with a change in
        //    between: the approach is not working.
        let mut recent = self.checks.iter().rev();
        if let (Some(a), Some(b)) = (recent.next(), recent.next())
            && a.kind == b.kind
            && !a.passed
            && !b.passed
            && a.edits_at > b.edits_at
        {
            return Some(Drift {
                key: format!("refail:{}:{}:{}", a.kind, a.edits_at, a.turn),
                message: format!(
                    "The last two {} runs failed with a change in between. Before another attempt, record what you learned (plan issue or decision) and revise the current step.",
                    a.kind
                ),
            });
        }
        // 3. Files keep changing while no step is in progress.
        if !open.is_empty()
            && !open.iter().any(|s| s.status == StepStatus::InProgress)
            && self.edit_count >= self.plan_edits_at + 2
        {
            return Some(Drift {
                key: format!("idle:{}", self.plan_rev),
                message: "Files changed but no plan step is in progress. Mark the step you are working on (plan step {index, status: in_progress}), or add one if this work is not in the plan.".into(),
            });
        }
        None
    }

    fn touch_plan(&mut self) {
        self.plan_rev += 1;
        self.plan_edits_at = self.edit_count;
    }

    pub fn is_empty(&self) -> bool {
        self.objective.is_empty()
            && self.steps.is_empty()
            && self.acceptance.is_empty()
            && self.files_modified.is_empty()
            && self.checks.is_empty()
    }

    /// Anything besides the auto-seeded objective and the turn counter.
    pub fn has_progress(&self) -> bool {
        !(self.steps.is_empty()
            && self.acceptance.is_empty()
            && self.decisions.is_empty()
            && self.issues.is_empty()
            && self.files_modified.is_empty()
            && self.files_read.is_empty()
            && self.checks.is_empty()
            && self.errors.is_empty())
    }

    /// Sets the objective from the first request if none was set.
    pub fn seed_objective(&mut self, prompt: &str) {
        if self.objective.is_empty() {
            let first = prompt.split("\n\n").next().unwrap_or(prompt);
            self.objective = clip(first, 400);
        }
    }

    pub fn record_edit(&mut self, paths: &[String]) {
        for p in paths {
            self.files_modified.insert(p.clone());
            self.files_read.remove(p);
        }
        if !paths.is_empty() {
            self.edit_count += 1;
        }
    }

    pub fn record_read(&mut self, paths: &[String]) {
        for p in paths {
            if !self.files_modified.contains(p) {
                self.files_read.insert(p.clone());
            }
        }
    }

    pub fn record_check(&mut self, kind: &str, command: &str, passed: bool, summary: &str) {
        self.checks.push(CheckRecord {
            kind: kind.into(),
            command: clip(command, 200),
            passed,
            summary: clip(summary, 200),
            turn: self.turn,
            edits_at: self.edit_count,
        });
        if self.checks.len() > MAX_RUNS {
            let cut = self.checks.len() - MAX_RUNS;
            self.checks.drain(..cut);
        }
    }

    pub fn record_error(&mut self, tool: &str, kind: &str, message: &str) {
        self.errors.push(ErrorRecord {
            tool: tool.into(),
            kind: kind.into(),
            message: clip(message, 200),
            turn: self.turn,
        });
        if self.errors.len() > MAX_ERRORS {
            let cut = self.errors.len() - MAX_ERRORS;
            self.errors.drain(..cut);
        }
    }

    /// Records failing test names from a run. Before the first edit they
    /// form the baseline.
    pub fn record_failures(&mut self, failures: &[String], baseline: bool) {
        if baseline || self.edit_count == 0 {
            self.baseline_known = true;
            self.baseline_failures.extend(failures.iter().cloned());
        }
        if !baseline {
            self.last_failures = failures.to_vec();
        }
    }

    /// The latest check of `kind` (`None` for any kind).
    pub fn last_check(&self, kind: Option<&str>) -> Option<&CheckRecord> {
        self.checks
            .iter()
            .rev()
            .find(|c| kind.is_none_or(|k| c.kind == k))
    }

    /// Whether files changed after the latest passing check of `kind`.
    pub fn edits_since_check(&self, kind: Option<&str>) -> bool {
        match self
            .checks
            .iter()
            .rev()
            .find(|c| kind.is_none_or(|k| c.kind == k) && c.passed)
        {
            Some(c) => c.edits_at < self.edit_count,
            None => self.edit_count > 0,
        }
    }

    pub fn remaining(&self) -> Vec<&Step> {
        self.steps.iter().filter(|s| s.status.is_open()).collect()
    }

    /// Full state, for compaction summaries and the `plan` tool.
    pub fn render(&self) -> String {
        let mut s = String::new();
        if !self.objective.is_empty() {
            s.push_str(&format!("Objective: {}\n", self.objective));
        }
        if !self.steps.is_empty() {
            s.push_str("Plan:\n");
            for (i, st) in self.steps.iter().enumerate() {
                let note = st
                    .note
                    .as_ref()
                    .map(|n| format!(" — {n}"))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "  {} {}. {}{note}\n",
                    st.status.mark(),
                    i + 1,
                    st.task
                ));
            }
        }
        if !self.acceptance.is_empty() {
            s.push_str("Acceptance criteria:\n");
            for (i, c) in self.acceptance.iter().enumerate() {
                let mark = match c.status {
                    CriterionStatus::Unverified => "[?]",
                    CriterionStatus::Passed => "[✓]",
                    CriterionStatus::Failed => "[✗]",
                };
                let ev = c
                    .evidence
                    .as_ref()
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                s.push_str(&format!("  {mark} {}. {}{ev}\n", i + 1, c.text));
            }
        }
        if !self.decisions.is_empty() {
            s.push_str("Decisions:\n");
            for d in &self.decisions {
                s.push_str(&format!("  - {d}\n"));
            }
        }
        let open: Vec<(usize, &Issue)> = self
            .issues
            .iter()
            .enumerate()
            .filter(|(_, i)| !i.resolved)
            .collect();
        if !open.is_empty() {
            s.push_str("Open issues:\n");
            for (i, it) in open {
                s.push_str(&format!("  - #{} {}\n", i + 1, it.text));
            }
        }
        if !self.files_modified.is_empty() {
            s.push_str(&format!(
                "Files modified ({}): {}\n",
                self.files_modified.len(),
                self.files_modified
                    .iter()
                    .take(30)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !self.checks.is_empty() {
            s.push_str("Checks and tests:\n");
            for c in self
                .checks
                .iter()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                let stale = if c.edits_at < self.edit_count {
                    ", files changed since"
                } else {
                    ""
                };
                s.push_str(&format!(
                    "  - {} `{}`: {} — {} (turn {}{stale})\n",
                    c.kind,
                    c.command,
                    if c.passed { "PASS" } else { "FAIL" },
                    c.summary,
                    c.turn
                ));
            }
        }
        if !self.errors.is_empty() {
            s.push_str("Recent errors:\n");
            for e in self
                .errors
                .iter()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                s.push_str(&format!(
                    "  - {} [{}]: {} (turn {})\n",
                    e.tool, e.kind, e.message, e.turn
                ));
            }
        }
        let rem = self.remaining();
        if !rem.is_empty() {
            s.push_str(&format!(
                "Remaining: {}\n",
                rem.iter()
                    .map(|r| r.task.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        s.trim_end().to_string()
    }

    /// Short reminder for the end of the context (objective, open steps,
    /// unverified criteria, last check).
    pub fn digest(&self) -> String {
        let mut parts = Vec::new();
        if !self.objective.is_empty() {
            parts.push(format!("Objective: {}", clip(&self.objective, 160)));
        }
        let rem = self.remaining();
        if !self.steps.is_empty() {
            let done = self.steps.len() - rem.len();
            parts.push(format!(
                "Plan {done}/{} done{}",
                self.steps.len(),
                rem.first()
                    .map(|r| format!("; next: {}", clip(&r.task, 100)))
                    .unwrap_or_default()
            ));
        }
        let unverified = self
            .acceptance
            .iter()
            .filter(|c| c.status != CriterionStatus::Passed)
            .count();
        if !self.acceptance.is_empty() {
            parts.push(format!(
                "Acceptance {}/{} verified",
                self.acceptance.len() - unverified,
                self.acceptance.len()
            ));
        }
        if let Some(c) = self.last_check(None) {
            parts.push(format!(
                "Last check: {} {}{}",
                c.kind,
                if c.passed { "PASS" } else { "FAIL" },
                if c.edits_at < self.edit_count {
                    " (files changed since)"
                } else {
                    ""
                }
            ));
        } else if !self.files_modified.is_empty() {
            parts.push(format!(
                "{} file(s) modified, not checked yet",
                self.files_modified.len()
            ));
        }
        let open = self.issues.iter().filter(|i| !i.resolved).count();
        if open > 0 {
            parts.push(format!("{open} open issue(s)"));
        }
        format!("<task-state>{}</task-state>", parts.join(" · "))
    }

    /// One `step` operation: update `{index, status?, note?, task?}`,
    /// remove `{index, remove: true}`, insert `{after, task}` or append
    /// `{task}`. Revising, inserting and removing are how the plan adapts
    /// to what the agent finds.
    fn apply_step(&mut self, u: &Value, changed: &mut Vec<String>) -> Result<(), String> {
        let status = u
            .get("status")
            .and_then(Value::as_str)
            .map(|x| StepStatus::parse(x).ok_or_else(|| format!("unknown step status '{x}'")))
            .transpose()?;
        let task = u
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let n = self.steps.len();
        let pick = |v: &Value| v.as_u64().and_then(|i| (i as usize).checked_sub(1));
        let idx = match (u.get("index"), task) {
            (Some(v), _) => Some(
                pick(v)
                    .filter(|i| *i < n)
                    .ok_or_else(|| format!("no step {v} (plan has {n})"))?,
            ),
            (None, Some(t)) if u.get("after").is_none() => self
                .steps
                .iter()
                .position(|s| s.task.eq_ignore_ascii_case(t)),
            _ => None,
        };
        let add = |me: &mut Self, at: usize, t: &str, changed: &mut Vec<String>| {
            if me.steps.len() >= MAX_STEPS {
                return Err(format!(
                    "the plan already has {MAX_STEPS} steps; complete, merge or remove steps before adding more"
                ));
            }
            if status == Some(StepStatus::InProgress) {
                me.clear_in_progress();
            }
            me.steps.insert(
                at,
                Step {
                    task: clip(t, 300),
                    status: status.unwrap_or_default(),
                    note: None,
                },
            );
            changed.push(format!("added step {}", at + 1));
            Ok(())
        };
        match idx {
            Some(i) if u.get("remove").and_then(Value::as_bool) == Some(true) => {
                let removed = self.steps.remove(i);
                changed.push(format!(
                    "removed step {} ({})",
                    i + 1,
                    clip(&removed.task, 60)
                ));
            }
            Some(i) => {
                if let Some(st) = status {
                    if st == StepStatus::InProgress {
                        self.clear_in_progress();
                    }
                    self.steps[i].status = st;
                }
                if let Some(t) = task.filter(|t| {
                    u.get("index").is_some() && !self.steps[i].task.eq_ignore_ascii_case(t)
                }) {
                    self.steps[i].task = clip(t, 300);
                    changed.push(format!("revised step {}", i + 1));
                }
                if let Some(nt) = u.get("note").and_then(Value::as_str) {
                    self.steps[i].note = Some(clip(nt, 300));
                }
                changed.push(format!("step {}", i + 1));
            }
            None => match (task, u.get("after")) {
                (Some(t), Some(after)) => {
                    let at = after
                        .as_u64()
                        .map(|a| a as usize)
                        .filter(|a| *a <= n)
                        .ok_or_else(|| format!("after must be a step number from 0 to {n}"))?;
                    add(self, at, t, changed)?;
                }
                (Some(t), None) => add(self, n, t, changed)?,
                _ => return Err("step needs an index or a task".into()),
            },
        }
        self.touch_plan();
        Ok(())
    }

    fn clear_in_progress(&mut self) {
        for s in &mut self.steps {
            if s.status == StepStatus::InProgress {
                s.status = StepStatus::Pending;
            }
        }
    }

    /// Applies a `plan` tool call. Returns what changed, or an error.
    pub fn apply_plan(&mut self, args: &Value) -> Result<Vec<String>, String> {
        let mut changed = Vec::new();
        if let Some(o) = args
            .get("objective")
            .and_then(Value::as_str)
            .filter(|o| !o.trim().is_empty())
        {
            self.objective = clip(o, 600);
            changed.push("objective".into());
        }
        if let Some(steps) = args.get("steps").and_then(Value::as_array) {
            let mut out = Vec::new();
            for s in steps {
                let (task, status, note) = match s {
                    Value::String(t) => (t.clone(), StepStatus::Pending, None),
                    Value::Object(o) => (
                        o.get("task")
                            .or(o.get("content"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        o.get("status")
                            .and_then(Value::as_str)
                            .map(|x| {
                                StepStatus::parse(x)
                                    .ok_or_else(|| format!("unknown step status '{x}'"))
                            })
                            .transpose()?
                            .unwrap_or_default(),
                        o.get("note").and_then(Value::as_str).map(String::from),
                    ),
                    _ => return Err("each step is a string or {task, status?, note?}".into()),
                };
                if task.trim().is_empty() {
                    return Err("a step needs a task".into());
                }
                out.push(Step {
                    task: clip(&task, 300),
                    status,
                    note,
                });
            }
            if out
                .iter()
                .filter(|s| s.status == StepStatus::InProgress)
                .count()
                > 1
            {
                return Err("at most one step can be in_progress".into());
            }
            if out.len() > MAX_STEPS {
                return Err(format!(
                    "{} steps is too many; keep at most {MAX_STEPS} concrete steps and group related work",
                    out.len()
                ));
            }
            self.steps = out;
            self.touch_plan();
            changed.push("steps".into());
        }
        if let Some(u) = args.get("step") {
            self.apply_step(u, &mut changed)?;
        }
        if let Some(list) = args.get("acceptance").and_then(Value::as_array) {
            self.acceptance = list
                .iter()
                .filter_map(Value::as_str)
                .filter(|t| !t.trim().is_empty())
                .map(|t| Criterion {
                    text: clip(t, 300),
                    status: CriterionStatus::Unverified,
                    evidence: None,
                })
                .collect();
            changed.push("acceptance".into());
        }
        if let Some(c) = args.get("criterion") {
            let i = c
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|i| (i as usize).checked_sub(1))
                .filter(|i| *i < self.acceptance.len())
                .ok_or_else(|| {
                    format!(
                        "criterion needs an index from 1 to {}",
                        self.acceptance.len()
                    )
                })?;
            let status = match c.get("status").and_then(Value::as_str) {
                Some("passed") => CriterionStatus::Passed,
                Some("failed") => CriterionStatus::Failed,
                Some("unverified") | None => CriterionStatus::Unverified,
                Some(x) => {
                    return Err(format!(
                        "criterion status must be passed, failed or unverified, not '{x}'"
                    ));
                }
            };
            let evidence = c
                .get("evidence")
                .and_then(Value::as_str)
                .map(|e| clip(e, 300));
            if status == CriterionStatus::Passed
                && evidence.as_deref().is_none_or(|e| e.trim().is_empty())
            {
                return Err("marking a criterion passed needs evidence: the command you ran and what it showed".into());
            }
            self.acceptance[i].status = status;
            self.acceptance[i].evidence = evidence;
            changed.push(format!("criterion {}", i + 1));
        }
        if let Some(d) = args
            .get("decision")
            .and_then(Value::as_str)
            .filter(|d| !d.trim().is_empty())
        {
            self.decisions.push(clip(d, 300));
            changed.push("decision".into());
        }
        if let Some(t) = args
            .get("issue")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
        {
            self.issues.push(Issue {
                text: clip(t, 300),
                resolved: false,
            });
            changed.push(format!("issue #{}", self.issues.len()));
        }
        if let Some(n) = args.get("resolve").and_then(Value::as_u64) {
            let i = (n as usize)
                .checked_sub(1)
                .filter(|i| *i < self.issues.len())
                .ok_or_else(|| format!("no issue #{n}"))?;
            self.issues[i].resolved = true;
            changed.push(format!("resolved #{n}"));
        }
        Ok(changed)
    }

    /// Steps as todo items, for UIs that show the todo list.
    pub fn as_todos(&self) -> Vec<crate::tools::TodoItem> {
        self.steps
            .iter()
            .map(|s| crate::tools::TodoItem {
                content: s.task.clone(),
                status: match s.status {
                    StepStatus::InProgress => "in_progress",
                    StepStatus::Completed | StepStatus::Skipped => "completed",
                    _ => "pending",
                }
                .into(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plan_updates_steps_criteria_decisions_and_issues() {
        let mut s = TaskState::default();
        s.seed_objective("Fix the token refresh bug.\n\nDetails follow.");
        assert_eq!(s.objective, "Fix the token refresh bug.");
        s.seed_objective("ignored");
        s.apply_plan(&json!({
            "steps": ["Locate refresh flow", {"task": "Implement fix", "status": "in_progress"}, "Add regression test"],
            "acceptance": ["refresh token accepted until expiry", "existing tests pass"]
        }))
        .unwrap();
        s.apply_plan(&json!({"step": {"index": 1, "status": "done"}}))
            .unwrap();
        s.apply_plan(&json!({"step": {"task": "Update docs"}}))
            .unwrap();
        s.apply_plan(&json!({"step": {"index": 3, "status": "in_progress"}}))
            .unwrap();
        assert_eq!(
            s.steps[1].status,
            StepStatus::Pending,
            "one step in progress at a time"
        );
        assert_eq!(s.steps.len(), 4);
        assert!(
            s.apply_plan(&json!({"criterion": {"index": 2, "status": "passed"}}))
                .unwrap_err()
                .contains("needs evidence")
        );
        s.apply_plan(&json!({"criterion": {"index": 2, "status": "passed", "evidence": "cargo test: 42 passed"}})).unwrap();
        s.apply_plan(
            &json!({"decision": "rotate refresh tokens on use", "issue": "clock skew in tests"}),
        )
        .unwrap();
        s.apply_plan(&json!({"resolve": 1})).unwrap();
        assert!(s.apply_plan(&json!({"resolve": 9})).is_err());
        assert!(
            s.apply_plan(&json!({"steps": [{"task": "a", "status": "wat"}]}))
                .is_err()
        );
        assert!(s.apply_plan(&json!({"steps": [{"task": "a", "status": "in_progress"}, {"task": "b", "status": "doing"}]})).is_err());
        let r = s.render();
        assert!(r.contains("[x] 1. Locate refresh flow"), "{r}");
        assert!(r.contains("[>] 3. Add regression test"), "{r}");
        assert!(
            r.contains("[✓] 2. existing tests pass (cargo test: 42 passed)"),
            "{r}"
        );
        assert!(r.contains("[?] 1. refresh token accepted"), "{r}");
        assert!(
            r.contains("Decisions:\n  - rotate refresh tokens on use"),
            "{r}"
        );
        assert!(
            !r.contains("Open issues"),
            "resolved issues are not listed: {r}"
        );
        assert!(
            r.contains("Remaining: Implement fix; Add regression test; Update docs"),
            "{r}"
        );
        assert_eq!(s.as_todos()[0].status, "completed");
    }

    #[test]
    fn plan_adapts_with_insert_revise_remove_and_a_size_cap() {
        let mut s = TaskState::default();
        s.apply_plan(&json!({"steps": ["Locate the refresh flow in `auth::refresh`", "Fix it", "Add a regression test"]}))
            .unwrap();
        let c = s.apply_plan(&json!({"step": {"after": 1, "task": "Check the clock-skew handling in src/auth/token.rs", "status": "in_progress"}})).unwrap();
        assert_eq!(c, ["added step 2"]);
        assert_eq!(s.steps[1].status, StepStatus::InProgress);
        let c = s
            .apply_plan(
                &json!({"step": {"index": 3, "task": "Fix expiry comparison in verify_token"}}),
            )
            .unwrap();
        assert!(c.contains(&"revised step 3".to_string()), "{c:?}");
        assert_eq!(s.steps[2].task, "Fix expiry comparison in verify_token");
        let c = s
            .apply_plan(&json!({"step": {"index": 4, "remove": true}}))
            .unwrap();
        assert!(c[0].starts_with("removed step 4"), "{c:?}");
        assert_eq!(s.steps.len(), 3);
        assert!(
            s.apply_plan(&json!({"step": {"index": 9, "status": "done"}}))
                .unwrap_err()
                .contains("no step 9")
        );
        assert!(
            s.apply_plan(&json!({"step": {"after": 7, "task": "x"}}))
                .unwrap_err()
                .contains("from 0 to 3")
        );
        let many: Vec<String> = (0..13).map(|i| format!("step {i}")).collect();
        assert!(
            s.apply_plan(&json!({"steps": many}))
                .unwrap_err()
                .contains("at most 12")
        );
        let twelve: Vec<String> = (0..12).map(|i| format!("edit file_{i}.rs")).collect();
        s.apply_plan(&json!({"steps": twelve})).unwrap();
        assert!(
            s.apply_plan(&json!({"step": {"task": "one more"}}))
                .unwrap_err()
                .contains("already has 12")
        );
    }

    #[test]
    fn plan_lint_flags_vague_long_and_repeated_steps() {
        let mut s = TaskState::default();
        s.apply_plan(&json!({"steps": [
            "Understand the codebase",
            "Investigate `verify_token` expiry handling",
            "Fix the bug",
            "fix the bug",
            "Explore src/auth/middleware.ts",
            "x".repeat(250)
        ]}))
        .unwrap();
        let notes = s.plan_lint();
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("step 1 (\"Understand the codebase\") names no file")),
            "{notes:?}"
        );
        assert!(
            !notes
                .iter()
                .any(|n| n.starts_with("step 2 ") || n.starts_with("step 5 ")),
            "anchored steps are fine: {notes:?}"
        );
        assert!(
            notes.contains(&"step 4 repeats step 3".to_string()),
            "{notes:?}"
        );
        assert!(
            notes.contains(&"step 6 is long; split it or move the detail into a note".to_string()),
            "{notes:?}"
        );
    }

    #[test]
    fn drift_is_detected_from_evidence() {
        let mut s = TaskState::default();
        s.apply_plan(&json!({"steps": ["Fix `parse` in src/lib.rs", "Run cargo test"]}))
            .unwrap();
        assert_eq!(s.drift(), None);
        // Two edits with no step in progress.
        s.record_edit(&["src/lib.rs".into()]);
        s.record_edit(&["src/lib.rs".into()]);
        let d = s.drift().unwrap();
        assert!(
            d.key.starts_with("idle:") && d.message.contains("no plan step is in progress"),
            "{d:?}"
        );
        s.apply_plan(&json!({"step": {"index": 1, "status": "in_progress"}}))
            .unwrap();
        assert_eq!(s.drift(), None, "marking a step clears it");
        // Repeated failure after a repair attempt.
        s.record_check("test", "cargo test", false, "1 failed");
        s.record_edit(&["src/lib.rs".into()]);
        s.record_check("test", "cargo test", false, "1 failed");
        assert!(
            s.drift()
                .unwrap()
                .message
                .contains("last two test runs failed")
        );
        // All steps closed while the latest check fails.
        s.apply_plan(&json!({"step": {"index": 1, "status": "done"}}))
            .unwrap();
        s.apply_plan(&json!({"step": {"index": 2, "status": "done"}}))
            .unwrap();
        s.record_check("diagnostics", "cargo check", false, "error[E0308]");
        let d = s.drift().unwrap();
        assert!(
            d.message.starts_with(
                "Every plan step is closed, but the latest diagnostics failed (error[E0308])"
            ),
            "{d:?}"
        );
    }

    #[test]
    fn records_edits_checks_errors_and_staleness() {
        let mut s = TaskState {
            turn: 3,
            ..Default::default()
        };
        s.record_read(&["src/a.rs".into()]);
        s.record_edit(&["src/a.rs".into()]);
        assert!(s.files_read.is_empty() && s.files_modified.contains("src/a.rs"));
        assert!(s.edits_since_check(None));
        s.record_check("test", "cargo test", true, "test result: ok. 3 passed");
        assert!(!s.edits_since_check(Some("test")));
        s.record_edit(&["src/b.rs".into()]);
        assert!(
            s.edits_since_check(Some("test")),
            "a later edit makes the pass stale"
        );
        for i in 0..20 {
            s.record_error("edit", "not_found", &format!("oldText not found {i}"));
        }
        assert_eq!(s.errors.len(), MAX_ERRORS);
        let d = s.digest();
        assert!(
            d.contains("Last check: test PASS (files changed since)"),
            "{d}"
        );
        assert!(s.render().contains("files changed since"));
    }

    #[test]
    fn recognizes_test_commands_and_summaries() {
        for c in [
            "cargo test -p x",
            "npm test",
            "RUST_LOG=1 cargo test",
            "cd a && pytest -q",
            "timeout 60 go test ./...",
            "node --test tests",
        ] {
            assert!(is_test_command(c), "{c}");
        }
        for c in [
            "cargo build",
            "npm run build",
            "echo test",
            "git log --grep test",
        ] {
            assert!(!is_test_command(c), "{c}");
        }
        assert_eq!(
            test_summary("running 3 tests\ntest a ... ok\n\ntest result: ok. 3 passed; 0 failed\n"),
            "test result: ok. 3 passed; 0 failed"
        );
        assert_eq!(
            test_summary("===== 2 failed, 10 passed in 0.3s =====\n"),
            "===== 2 failed, 10 passed in 0.3s ====="
        );
        assert_eq!(test_summary("weird\nlast line\n"), "last line");
    }
}
