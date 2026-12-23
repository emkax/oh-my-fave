//! `verify`: checks that the task's changes work. Runs patch validation,
//! diagnostics, targeted tests, the affected projects' full suites and
//! reports open acceptance criteria (see `crate::verify`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool, arg_str};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::types::Content;
use crate::verify::{self, FullSuite, Report, Scope, Verdict, VerifyPlan, VerifySettings};

pub struct VerifyTool;

/// Files to verify: the `paths` argument, else everything the task changed.
pub fn changed_files(args: &Value, ctx: &ToolContext) -> Vec<String> {
    let given: Vec<String> = match args.get("paths") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|p| ctx.display(&ctx.resolve(p)))
            .collect(),
        _ => Vec::new(),
    };
    if !given.is_empty() {
        return given;
    }
    ctx.task
        .lock()
        .map(|t| t.files_modified.iter().cloned().collect())
        .unwrap_or_default()
}

fn settings_for(args: &Value, ctx: &ToolContext) -> VerifySettings {
    let mut s = (*ctx.verify).clone();
    match arg_str(args, "scope") {
        Some("targeted") => s.full_suite = FullSuite::Never,
        Some("full") => s.full_suite = FullSuite::Always,
        _ => {}
    }
    s
}

pub fn plan_for(args: &Value, ctx: &ToolContext) -> VerifyPlan {
    let changed = changed_files(args, ctx);
    let idx = ctx.repo.get();
    let s = settings_for(args, ctx);
    let lint = arg_bool(args, "lint").unwrap_or(s.lint);
    verify::plan(&ctx.cwd, &idx, &changed, &s, lint)
}

/// Runs a whole verification. `progress` gets one line per stage.
pub async fn run_verification(
    args: &Value,
    ctx: &ToolContext,
    abort: &AbortSignal,
    progress: Progress<'_>,
) -> Report {
    let started = std::time::Instant::now();
    let changed = changed_files(args, ctx);
    let idx = ctx.repo.get_async().await;
    let s = settings_for(args, ctx);
    let lint = arg_bool(args, "lint").unwrap_or(s.lint);
    let plan = verify::plan(&ctx.cwd, &idx, &changed, &s, lint);
    let mut skipped = Vec::new();

    // 1. Patch validation.
    let numstat = numstat(ctx).await;
    let findings = verify::validate_patch(&ctx.cwd, &changed, &numstat);
    let patch_ok = !findings.iter().any(|f| f.severity == "error");

    // 2. Diagnostics. Errors in the changed files and in files that import
    //    them count; others are reported but may be pre-existing.
    let mut related: BTreeSet<String> = changed.iter().cloned().collect();
    for c in &changed {
        if let Some(fi) = idx.file_index(c) {
            related.extend(
                idx.graph.rdeps[fi]
                    .iter()
                    .map(|&d| idx.files[d].rel.clone()),
            );
        }
    }
    let mut check_runs = Vec::new();
    let mut diag_ok = true;
    for c in &plan.checks {
        if abort.is_aborted() {
            break;
        }
        progress(&format!("diagnostics: {}\n", c.command_line()));
        let r = crate::checks::run_check(&ctx.cwd, c, &ctx.secret_env, abort).await;
        let related_errors = r
            .diagnostics
            .iter()
            .filter(|d| d.severity == "error" && related.contains(&d.path))
            .count();
        let other_errors = r
            .diagnostics
            .iter()
            .filter(|d| d.severity == "error" && !related.contains(&d.path))
            .count();
        if related_errors > 0 || r.timed_out || (r.exit_code != Some(0) && r.diagnostics.is_empty())
        {
            diag_ok = false;
        }
        if other_errors > 0 && related_errors == 0 {
            skipped.push(format!(
                "{other_errors} error(s) from {} are in files this change does not touch or affect (possibly pre-existing)",
                c.label
            ));
        }
        check_runs.push(r);
    }

    // 3-4. Targeted tests, then full suites if they pass.
    let mut tests = Vec::new();
    if !patch_ok || !diag_ok {
        if !plan.targeted.is_empty() || !plan.full.is_empty() {
            skipped.push("tests: fix the errors above first".into());
        }
    } else {
        let mut targeted_ok = true;
        for t in &plan.targeted {
            if abort.is_aborted() {
                break;
            }
            progress(&format!("targeted tests: {}\n", t.command_line()));
            let r = verify::run_test(&ctx.cwd, t, &ctx.secret_env, abort).await;
            targeted_ok &= r.passed;
            tests.push(r);
        }
        let known_bad: BTreeSet<String> = ctx
            .task
            .lock()
            .map(|t| t.baseline_failures.clone())
            .unwrap_or_default();
        let only_preexisting = tests.iter().filter(|t| !t.passed).all(|t| {
            !t.build_failed
                && !t.failures.is_empty()
                && t.failures.iter().all(|f| known_bad.contains(f))
        });
        if targeted_ok || only_preexisting {
            for t in &plan.full {
                if abort.is_aborted() {
                    break;
                }
                progress(&format!("full suite: {}\n", t.command_line()));
                tests.push(verify::run_test(&ctx.cwd, t, &ctx.secret_env, abort).await);
            }
        } else if !plan.full.is_empty() {
            skipped.push("full suite: targeted tests failed".into());
        }
    }

    // Baseline on HEAD in a temporary worktree, when asked.
    if arg_bool(args, "baseline") == Some(true) && !abort.is_aborted() {
        match baseline(&plan, ctx, abort, progress).await {
            Ok(n) => skipped.push(format!("baseline: ran {n} test command(s) on HEAD")),
            Err(e) => skipped.push(format!("baseline: {e}")),
        }
    }

    // Regressions vs pre-existing failures.
    let failing: Vec<String> = tests
        .iter()
        .flat_map(|t| t.failures.iter().cloned())
        .collect();
    let (baseline_known, known_bad) = ctx
        .task
        .lock()
        .map(|t| (t.baseline_known, t.baseline_failures.clone()))
        .unwrap_or_default();
    let (preexisting, regressions): (Vec<String>, Vec<String>) = if baseline_known {
        failing.iter().cloned().partition(|f| known_bad.contains(f))
    } else {
        (Vec::new(), failing.clone())
    };
    if !baseline_known && !failing.is_empty() {
        skipped.push("no baseline: every failing test counts as caused by the change (verify with baseline=true to check HEAD)".into());
    }
    let tests_ok = tests.iter().all(|t| {
        t.passed
            || (!t.build_failed
                && !t.failures.is_empty()
                && t.failures.iter().all(|f| preexisting.contains(f)))
    });
    let acceptance_open: Vec<String> = ctx
        .task
        .lock()
        .map(|t| {
            t.acceptance
                .iter()
                .filter(|c| c.status != crate::state::CriterionStatus::Passed)
                .map(|c| c.text.clone())
                .collect()
        })
        .unwrap_or_default();
    let ran_something = !check_runs.is_empty() || !tests.is_empty();
    let verdict = if !patch_ok || !diag_ok || !tests_ok {
        Verdict::Fail
    } else if !ran_something {
        Verdict::Unverifiable
    } else {
        Verdict::Pass
    };
    let report = Report {
        verdict,
        changed,
        findings,
        checks: check_runs,
        tests,
        regressions,
        preexisting,
        uncovered: plan.uncovered.clone(),
        acceptance_open,
        skipped,
        duration_ms: started.elapsed().as_millis(),
    };
    record(ctx, &report);
    report
}

fn record(ctx: &ToolContext, r: &Report) {
    let Ok(mut st) = ctx.task.lock() else { return };
    for t in &r.tests {
        st.record_check("test", &t.cmd.command_line(), t.passed, &t.summary);
    }
    let failing = r.failing_tests();
    if !r.tests.is_empty() {
        st.record_failures(&failing, false);
    }
    let first = r.render().lines().next().unwrap_or("").to_string();
    st.record_check(
        "verify",
        &format!("verify {} file(s)", r.changed.len()),
        r.verdict == Verdict::Pass,
        &first,
    );
}

/// `git diff --numstat HEAD` for tracked changed files.
async fn numstat(ctx: &ToolContext) -> BTreeMap<String, (usize, usize)> {
    let mut cmd = super::git::safe_git(ctx);
    cmd.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--numstat",
        "HEAD",
        "--relative",
    ]);
    let Ok(Ok(o)) = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output()).await
    else {
        return BTreeMap::new();
    };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let mut p = l.split('\t');
            let a = p.next()?.parse().ok()?;
            let r = p.next()?.parse().ok()?;
            Some((p.next()?.to_string(), (a, r)))
        })
        .collect()
}

async fn baseline(
    plan: &VerifyPlan,
    ctx: &ToolContext,
    abort: &AbortSignal,
    progress: Progress<'_>,
) -> Result<usize, String> {
    let top = crate::worktree::toplevel(&ctx.cwd).ok_or("not a git repository")?;
    let sub = ctx
        .cwd
        .strip_prefix(&top)
        .map(PathBuf::from)
        .unwrap_or_default();
    let wt = crate::worktree::Worktree::create(&top, None, &std::env::temp_dir())?;
    let root = wt.path.join(sub);
    let mut n = 0;
    let mut failures = Vec::new();
    for t in plan.targeted.iter().chain(plan.full.iter()) {
        if abort.is_aborted() {
            break;
        }
        progress(&format!("baseline on HEAD: {}\n", t.command_line()));
        let r = verify::run_test(&root, t, &ctx.secret_env, abort).await;
        failures.extend(r.failures.iter().cloned());
        n += 1;
    }
    if let Ok(mut st) = ctx.task.lock() {
        st.record_failures(&failures, true);
    }
    Ok(n)
}

impl Tool for VerifyTool {
    fn name(&self) -> &'static str {
        "verify"
    }

    fn description(&self) -> String {
        "Check that your changes work before saying you are done. Runs, for the files you changed (or paths): patch checks \
         (conflict markers, invalid JSON, line endings, large rewrites), the compiler or type checker, the tests that cover \
         the changed code (selected from imports and test names), then the affected projects' full test suites, and lists \
         acceptance criteria not verified yet. scope: targeted (skip full suites) or full. baseline=true also runs the tests \
         on HEAD in a temporary worktree to tell regressions from failures that existed before. Returns PASS, FAIL or \
         UNVERIFIABLE with file:line errors and failing tests."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Default: files this task changed"},
                "scope": {"type": "string", "enum": ["auto", "targeted", "full"]},
                "baseline": {"type": "boolean"},
                "lint": {"type": "boolean"}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Execute
    }

    fn summary(&self, args: &Value) -> String {
        let n = changed_files_hint(args);
        let scope = arg_str(args, "scope").unwrap_or("auto");
        format!(
            "{n} ({scope}{})",
            if arg_bool(args, "baseline") == Some(true) {
                ", baseline"
            } else {
                ""
            }
        )
    }

    fn command_for_gate(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let p = plan_for(args, ctx);
        let lines = p.command_lines();
        Some(if lines.is_empty() {
            "true".into()
        } else {
            lines.join(" && ")
        })
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        false
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            if changed_files(&args, ctx).is_empty() {
                return ToolOutput::text(
                    "Nothing to verify: no files were changed in this task. Pass paths to verify specific files.",
                )
                .with_details(json!({"verdict": "none"}));
            }
            let r = run_verification(&args, ctx, abort, progress).await;
            let text = ctx.redactor.redact(&r.render());
            ToolOutput {
                content: vec![Content::text(text)],
                is_error: r.verdict == Verdict::Fail,
                details: None,
            }
            .with_details(json!({
                "verdict": r.verdict,
                "changed": r.changed,
                "findings": r.findings,
                "checks": r.checks.iter().map(|c| json!({"label": c.check.label, "passed": c.passed(), "errors": c.diagnostics.iter().filter(|d| d.severity == "error").count()})).collect::<Vec<_>>(),
                "tests": r.tests.iter().map(|t| json!({"command": t.cmd.command_line(), "scope": t.cmd.scope, "passed": t.passed, "failures": t.failures, "summary": t.summary, "durationMs": t.duration_ms as u64})).collect::<Vec<_>>(),
                "regressions": r.regressions,
                "preexisting": r.preexisting,
                "uncovered": r.uncovered,
                "acceptanceOpen": r.acceptance_open,
                "targetedRuns": r.tests.iter().filter(|t| t.cmd.scope == Scope::Targeted).count(),
            }))
        })
    }
}

fn changed_files_hint(args: &Value) -> String {
    match args.get("paths").and_then(Value::as_array) {
        Some(a) if !a.is_empty() => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        _ => "changed files".into(),
    }
}
