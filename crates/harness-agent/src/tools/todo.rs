//! `todo`: the agent's own task list for multi-step work. The model sends
//! the full list each time; the UI shows it as a checklist.

use serde_json::{Value, json};

use super::{Progress, TodoItem, Tool, ToolContext, ToolKind, ToolOutput};
use crate::abort::AbortSignal;
use crate::provider::BoxFuture;

pub struct TodoTool;

const STATUSES: [&str; 3] = ["pending", "in_progress", "completed"];

pub fn render(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "Todo list is empty.".into();
    }
    let done = items.iter().filter(|t| t.status == "completed").count();
    let mut out = format!("Todo list ({done}/{} done):\n", items.len());
    for t in items {
        let mark = match t.status.as_str() {
            "completed" => "[x]",
            "in_progress" => "[>]",
            _ => "[ ]",
        };
        out.push_str(&format!("{mark} {}\n", t.content));
    }
    out
}

impl Tool for TodoTool {
    fn name(&self) -> &'static str {
        "todo"
    }

    fn description(&self) -> String {
        "Track a task list for work with three or more steps. Send the complete list every time (it replaces the previous one). \
         Each item has content and status (pending, in_progress, completed). Keep exactly one item in_progress while working, \
         and mark items completed as soon as they are done. Omit todos to read the current list."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {"content": {"type": "string"}, "status": {"type": "string", "enum": STATUSES}},
                        "required": ["content", "status"]
                    }
                }
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Internal
    }

    fn summary(&self, args: &Value) -> String {
        match args["todos"].as_array() {
            Some(list) => {
                let done = list.iter().filter(|t| t["status"] == "completed").count();
                format!("{done}/{} done", list.len())
            }
            None => "read".into(),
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
            let Ok(mut todos) = ctx.todos.lock() else {
                return ToolOutput::error("todo list unavailable");
            };
            if let Some(list) = args.get("todos") {
                let parsed: Vec<TodoItem> = match serde_json::from_value(list.clone()) {
                    Ok(v) => v,
                    Err(e) => {
                        return ToolOutput::error(format!(
                            "todos must be a list of {{content, status}}: {e}"
                        ));
                    }
                };
                if let Some(bad) = parsed
                    .iter()
                    .find(|t| !STATUSES.contains(&t.status.as_str()))
                {
                    return ToolOutput::error(format!(
                        "invalid status '{}' (pending, in_progress, completed)",
                        bad.status
                    ));
                }
                if parsed.iter().any(|t| t.content.trim().is_empty()) {
                    return ToolOutput::error("todo content must not be empty");
                }
                *todos = parsed;
            }
            let mut text = render(&todos);
            if todos.iter().filter(|t| t.status == "in_progress").count() > 1 {
                text.push_str("\nNote: more than one item is in_progress; keep one at a time.");
            }
            ToolOutput::text(text).with_details(json!({"todos": *todos}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn replaces_and_renders_the_list() {
        let ws = TempWs::new("todo");
        let ctx = ws.ctx();
        let out = run(&TodoTool, json!({"todos": [{"content": "write tests", "status": "completed"}, {"content": "fix bug", "status": "in_progress"}, {"content": "ship", "status": "pending"}]}), &ctx).await;
        assert_eq!(
            out.text_content(),
            "Todo list (1/3 done):\n[x] write tests\n[>] fix bug\n[ ] ship\n"
        );
        assert_eq!(ctx.todos.lock().unwrap().len(), 3);
        assert!(
            run(
                &TodoTool,
                json!({"todos": [{"content": "x", "status": "doing"}]}),
                &ctx
            )
            .await
            .is_error
        );
        assert_eq!(
            run(&TodoTool, json!({}), &ctx)
                .await
                .text_content()
                .lines()
                .count(),
            4
        );
    }
}
