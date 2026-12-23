//! `plan`: the model's structured task plan.
//!
//! One call can set the objective, replace the steps, update or add one
//! step, set acceptance criteria, mark one criterion passed or failed (with
//! evidence), record a decision, open an issue and resolve one. The result
//! is the whole task state, including what the agent loop recorded on its
//! own (files modified, checks and tests run, errors).

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput};
use crate::abort::AbortSignal;
use crate::provider::BoxFuture;

pub struct PlanTool;

impl Tool for PlanTool {
    fn name(&self) -> &'static str {
        "plan"
    }

    fn description(&self) -> String {
        "Keep a short, concrete task plan and see the task state. For work with 3+ steps, set objective, steps (each a \
         concrete action) and acceptance (observable checks). As you work: step {index, status: in_progress|completed|blocked|\
         skipped, note} (one in progress at a time; add a step with {task} when you learn something new), criterion \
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
                "step": {"type": "object", "description": "{index, status?, note?} to update, or {task, status?} to add"},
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
            let Ok(mut st) = ctx.task.lock() else {
                return ToolOutput::error("task state unavailable");
            };
            let changed = match st.apply_plan(&args) {
                Ok(c) => c,
                Err(e) => return ToolOutput::error(format!("Plan not changed: {e}.")),
            };
            let todos = st.as_todos();
            if let Ok(mut t) = ctx.todos.lock() {
                *t = todos.clone();
            }
            let head = if changed.is_empty() {
                "Task state:".to_string()
            } else {
                format!("Updated {}.", changed.join(", "))
            };
            let body = st.render();
            ToolOutput::text(format!(
                "{head}\n{}",
                if body.is_empty() {
                    "(empty: set objective, steps and acceptance)"
                } else {
                    &body
                }
            ))
            .with_details(json!({"todos": todos, "state": *st, "changed": changed}))
        })
    }
}
