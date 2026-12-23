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

impl TaskState {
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
            self.steps = out;
            changed.push("steps".into());
        }
        if let Some(u) = args.get("step") {
            let idx = match (
                u.get("index").and_then(Value::as_u64),
                u.get("task").and_then(Value::as_str),
            ) {
                (Some(i), _) => (i as usize)
                    .checked_sub(1)
                    .filter(|i| *i < self.steps.len()),
                (None, Some(t)) => self
                    .steps
                    .iter()
                    .position(|s| s.task.eq_ignore_ascii_case(t.trim())),
                _ => None,
            };
            let status = u
                .get("status")
                .and_then(Value::as_str)
                .map(|x| StepStatus::parse(x).ok_or_else(|| format!("unknown step status '{x}'")))
                .transpose()?;
            match idx {
                Some(i) => {
                    if let Some(st) = status {
                        if st == StepStatus::InProgress {
                            for s in &mut self.steps {
                                if s.status == StepStatus::InProgress {
                                    s.status = StepStatus::Pending;
                                }
                            }
                        }
                        self.steps[i].status = st;
                    }
                    if let Some(n) = u.get("note").and_then(Value::as_str) {
                        self.steps[i].note = Some(clip(n, 300));
                    }
                    changed.push(format!("step {}", i + 1));
                }
                // Adding a step is how plans adapt to new facts.
                None => match u.get("task").and_then(Value::as_str) {
                    Some(t) if u.get("index").is_none() => {
                        self.steps.push(Step {
                            task: clip(t, 300),
                            status: status.unwrap_or_default(),
                            note: None,
                        });
                        changed.push(format!("added step {}", self.steps.len()));
                    }
                    _ => {
                        return Err(format!(
                            "no step {} (plan has {})",
                            u.get("index")
                                .map_or_else(|| "with that task".to_string(), |v| v.to_string()),
                            self.steps.len()
                        ));
                    }
                },
            }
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
