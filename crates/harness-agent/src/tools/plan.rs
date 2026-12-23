//! `plan`: the model's structured task plan.
//!
//! One call can set the objective, replace the steps, update or add one
//! step, set acceptance criteria, mark one criterion passed or failed (with
//! evidence), record a decision, open an issue and resolve one. The result
//! is the whole task state, including what the agent loop recorded on its
//! own (files modified, checks and tests run, errors).
//!
//! The plan is checked against the repository:
//!
//! - an objective set without steps gets the files the repository index
//!   ranks highest for it, so the steps start from real code;
//! - paths named in steps that do not exist are reported, with existing
//!   files of the same name;
//! - steps that are vague ("understand the codebase"), long or repeated
//!   are flagged, and plans over `state::MAX_STEPS` steps are rejected.

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput};
use crate::abort::AbortSignal;
use crate::provider::BoxFuture;

pub struct PlanTool;

/// File paths named in a plan step (`src/auth/token.rs`, `lib.rs`).
fn path_mentions(text: &str) -> Vec<String> {
    static PATH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = PATH.get_or_init(|| {
        regex::Regex::new(r"(?:[\w.\-]+/)+[\w\-]+\.[A-Za-z0-9]{1,6}\b|\b[\w\-]+\.(?:rs|ts|tsx|js|jsx|mjs|py|go|java|kt|rb|php|cs|cpp|cc|c|h|hpp|swift|toml|json|ya?ml)\b")
            .expect("path pattern")
    });
    re.find_iter(text)
        .map(|m| m.as_str().trim_start_matches("./").to_string())
        .filter(|p| !p.starts_with("http") && !p.contains("://"))
        .collect()
}

fn dedup(mut v: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
    v
}

/// Indexed files with the same file name as `path`, or whose path contains
/// its stem (at most 3).
fn similar_files(idx: &crate::repo::RepoIndex, path: &str) -> Vec<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    let mut same: Vec<String> = idx
        .files
        .iter()
        .filter(|f| f.rel.rsplit('/').next() == Some(name))
        .map(|f| f.rel.clone())
        .collect();
    if same.is_empty() && stem.len() >= 4 {
        let ext = name.rsplit_once('.').map(|(_, e)| e);
        same = idx
            .files
            .iter()
            .filter(|f| f.rel.to_ascii_lowercase().contains(&stem))
            .filter(|f| ext.is_none_or(|e| f.rel.ends_with(&format!(".{e}"))))
            .map(|f| f.rel.clone())
            .collect();
    }
    same.truncate(3);
    same
}

/// The files the index ranks highest for the objective, to plan from.
fn grounding(idx: &crate::repo::RepoIndex, objective: &str) -> String {
    let opt = crate::repo::locate::Options {
        max_files: 5,
        max_tests: 2,
        budget_tokens: 2000,
        under: None,
    };
    let found = crate::repo::locate::locate(idx, objective, &opt);
    if found.files.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\nLikely relevant code (repository index); read it, then plan steps on it:\n",
    );
    for f in &found.files {
        let syms: Vec<&str> = f.symbols.iter().take(3).map(|x| x.name.as_str()).collect();
        s.push_str(&format!(
            "  - {} ({}){}\n",
            f.path,
            f.role.as_str(),
            if syms.is_empty() {
                String::new()
            } else {
                format!(": {}", syms.join(", "))
            }
        ));
    }
    if !found.tests.is_empty() {
        let t: Vec<&str> = found.tests.iter().map(|t| t.path.as_str()).collect();
        s.push_str(&format!("  Tests: {}\n", t.join(", ")));
    }
    s.trim_end().to_string()
}

impl Tool for PlanTool {
    fn name(&self) -> &'static str {
        "plan"
    }

    fn description(&self) -> String {
        "Keep a short, concrete task plan and see the task state. For work with 3+ steps, set objective, steps (each a \
         concrete action on named code, at most 12) and acceptance (observable checks). As you work: step {index, status: \
         in_progress|completed|blocked|skipped, note, task?} (one in progress at a time; task revises the text). Adapt the \
         plan when you learn something: {task} appends, {after: n, task} inserts, {index, remove: true} drops. criterion \
         {index, status: passed|failed, evidence} (evidence = the command you ran and its result), decision (a choice and \
         why), issue (an open problem), resolve (issue number). Call with no arguments to see the state. Files modified, \
         checks, tests and errors are recorded for you."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "objective": {"type": "string"},
                "steps": {"type": "array", "items": {"type": "string"}, "description": "Replaces the plan"},
                "step": {"type": "object", "description": "{index, status?, note?, task?} update, {index, remove: true}, {after?, task, status?} add"},
                "acceptance": {"type": "array", "items": {"type": "string"}},
                "criterion": {"type": "object", "description": "{index, status, evidence}"},
                "decision": {"type": "string"},
                "issue": {"type": "string"},
                "resolve": {"type": "integer", "minimum": 1}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Internal
    }

    fn summary(&self, args: &Value) -> String {
        let keys: Vec<&str> = args
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        if keys.is_empty() {
            "show".into()
        } else {
            keys.join(", ")
        }
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            // The lock is released before the repository is consulted.
            let (changed, todos, body, state, lint, texts, ground) = {
                let Ok(mut st) = ctx.task.lock() else {
                    return ToolOutput::error("task state unavailable");
                };
                let changed = match st.apply_plan(&args) {
                    Ok(c) => c,
                    Err(e) => return ToolOutput::error(format!("Plan not changed: {e}.")),
                };
                let steps_changed = changed.iter().any(|c| {
                    c == "steps" || c.starts_with("added step") || c.starts_with("revised step")
                });
                let lint = if steps_changed {
                    st.plan_lint()
                } else {
                    Vec::new()
                };
                let texts: Vec<String> = if steps_changed {
                    st.steps
                        .iter()
                        .filter(|s| s.status.is_open())
                        .map(|s| s.task.clone())
                        .collect()
                } else {
                    Vec::new()
                };
                let ground = (changed.iter().any(|c| c == "objective") && st.steps.is_empty())
                    .then(|| st.objective.clone());
                (
                    changed,
                    st.as_todos(),
                    st.render(),
                    serde_json::to_value(&*st).unwrap_or_default(),
                    lint,
                    texts,
                    ground,
                )
            };
            if let Ok(mut t) = ctx.todos.lock() {
                *t = todos.clone();
            }
            let head = if changed.is_empty() {
                "Task state:".to_string()
            } else {
                format!("Updated {}.", changed.join(", "))
            };
            let mut text = format!(
                "{head}\n{}",
                if body.is_empty() {
                    "(empty: set objective, steps and acceptance)"
                } else {
                    &body
                }
            );
            let mut notes = lint;
            let mentioned: Vec<String> = texts.iter().flat_map(|t| path_mentions(t)).collect();
            let missing: Vec<String> = mentioned
                .into_iter()
                .filter(|p| p.contains('/') && !ctx.cwd.join(p).exists())
                .collect();
            if !missing.is_empty() || ground.is_some() {
                let idx = ctx.repo.get_async().await;
                for m in dedup(missing) {
                    let alts = similar_files(&idx, &m);
                    notes.push(if alts.is_empty() {
                        format!("{m} does not exist (a new file?)")
                    } else {
                        format!("{m} does not exist; existing: {}", alts.join(", "))
                    });
                }
                if let Some(obj) = ground.as_deref() {
                    text.push_str(&grounding(&idx, obj));
                }
            }
            if !notes.is_empty() {
                text.push_str(&format!("\nPlan check: {}.", notes.join("; ")));
            }
            ToolOutput::text(text).with_details(
                json!({"todos": todos, "state": state, "changed": changed, "planCheck": notes}),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn plan_is_grounded_in_the_repository() {
        let ws = TempWs::new("plan");
        ws.write("src/middleware/auth.rs", "pub fn require_auth(token: &str) -> bool { verify_token(token) }\npub fn verify_token(t: &str) -> bool { !t.is_empty() }\n");
        ws.write("src/models/user.rs", "pub struct User { pub id: u64 }\n");
        ws.write("tests/auth_test.rs", "use app::middleware::auth::require_auth;\n#[test] fn rejects_empty() { assert!(!require_auth(\"\")); }\n");
        let ctx = ws.ctx();
        let out = run(
            &PlanTool,
            json!({"objective": "Fix verify_token rejecting valid auth tokens"}),
            &ctx,
        )
        .await;
        let text = out.text_content();
        assert!(text.contains("Likely relevant code"), "{text}");
        assert!(
            text.contains("src/middleware/auth.rs (middleware)"),
            "{text}"
        );

        let out = run(&PlanTool, json!({"steps": ["Understand the codebase", "Fix expiry in src/auth/auth.rs", "Add a test in tests/token_test.rs"]}), &ctx).await;
        let text = out.text_content();
        assert!(!out.is_error, "{text}");
        assert!(
            text.contains("src/auth/auth.rs does not exist; existing: src/middleware/auth.rs"),
            "{text}"
        );
        assert!(
            text.contains("tests/token_test.rs does not exist (a new file?)"),
            "{text}"
        );
        assert!(
            text.contains("step 1 (\"Understand the codebase\") names no file"),
            "{text}"
        );
        assert!(
            !text.contains("Likely relevant code"),
            "grounding only when the objective is set without steps"
        );
        assert_eq!(
            out.details.unwrap()["planCheck"].as_array().unwrap().len(),
            3
        );
    }
}
