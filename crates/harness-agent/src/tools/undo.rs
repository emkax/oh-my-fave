//! `undo`: reverts the newest file change made by a tool (`edit`, `write`,
//! `apply_patch`, or an earlier `undo`'s target), from the patch journal.
//!
//! Changes made by shell commands are not journaled and cannot be undone
//! here. If a file changed after the journaled change (a command, the user,
//! another tool), undo leaves everything alone and names the file, unless
//! `force` is set. Subagents cannot undo: the journal is shared, and the
//! newest entry may belong to the parent.

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool};
use crate::abort::AbortSignal;
use crate::diff::unified;
use crate::provider::BoxFuture;

pub struct UndoTool;

/// Reverts the newest journal entry and describes it. Used by the tool
/// and by `/undo`. `Err` holds a message for the caller.
///
/// `mark_read`: treat the restored files as read. The model's own undo
/// restores content it has seen; after a user's `/undo` the model must
/// read the files again before editing them.
pub fn undo_last(
    ctx: &ToolContext,
    force: bool,
    mark_read: bool,
) -> Result<(String, Value), String> {
    let mut j = ctx.journal.lock().map_err(|_| "journal unavailable")?;
    let Some((id, tool, summary)) = j.last().map(|(i, t, s)| (i, t.to_string(), s.to_string()))
    else {
        return Err("Nothing to undo: no file changes from edit, write or apply_patch are journaled in this session. Changes made by shell commands cannot be undone here.".into());
    };
    let paths = j.paths_of_last(1);
    let before: Vec<(std::path::PathBuf, String)> = paths
        .iter()
        .map(|p| (p.clone(), std::fs::read_to_string(p).unwrap_or_default()))
        .collect();
    let r = j.undo(&ctx.cwd, force)?;
    if !r.conflicts.is_empty() && r.restored.is_empty() && r.deleted.is_empty() {
        return Err(format!(
            "Not undone: {} changed after change #{id} ({tool} {summary}), by a command, the user or another tool. Read the file and fix it with edit, or undo with force: true to overwrite those later changes.",
            r.conflicts.join(", ")
        ));
    }
    let mut diffs = String::new();
    for (p, old) in &before {
        let now = std::fs::read_to_string(p).unwrap_or_default();
        let (d, _) = unified(old, &now, &ctx.display(p), 3);
        diffs.push_str(&d);
        if mark_read && let Ok(meta) = std::fs::metadata(p) {
            ctx.mark_read(p, &meta);
        }
    }
    ctx.repo.mark_dirty(&paths);
    let mut msg = format!("Undid change #{id} ({tool} {summary}).");
    if !r.restored.is_empty() {
        msg.push_str(&format!(" Restored {}.", r.restored.join(", ")));
    }
    if !r.deleted.is_empty() {
        msg.push_str(&format!(
            " Deleted {} (created by that change).",
            r.deleted.join(", ")
        ));
    }
    if !r.conflicts.is_empty() {
        msg.push_str(&format!(
            " Overwrote later changes to {}.",
            r.conflicts.join(", ")
        ));
    }
    match j.last() {
        Some((next, t, s)) => msg.push_str(&format!(
            " {} earlier change(s) remain; the next undo reverts #{next} ({t} {s}).",
            j.len()
        )),
        None => msg.push_str(" No earlier changes remain."),
    }
    let details = json!({
        "change": id,
        "restored": r.restored,
        "deleted": r.deleted,
        "overwritten": r.conflicts,
        "diff": ctx.redactor.redact(&diffs),
    });
    Ok((msg, details))
}

/// The journal, newest first, for `/undo list`.
pub fn render_list(ctx: &ToolContext) -> String {
    let Ok(j) = ctx.journal.lock() else {
        return "journal unavailable".into();
    };
    if j.is_empty() {
        return "No journaled changes in this session.".into();
    }
    let mut s = String::from("Changes that can be undone (newest first):\n");
    for (id, tool, summary, files) in j.list(&ctx.cwd).into_iter().take(20) {
        s.push_str(&format!(
            "  #{id} {tool} {summary} — {}\n",
            files.join(", ")
        ));
    }
    s.trim_end().to_string()
}

impl Tool for UndoTool {
    fn name(&self) -> &'static str {
        "undo"
    }

    fn description(&self) -> String {
        "Revert the newest file change made by edit, write or apply_patch (call again to go further back). Refuses if a \
         file changed after that change; force: true overwrites. Shell command changes cannot be undone."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "force": {"type": "boolean", "description": "Also revert files that changed after the change"}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn summary(&self, args: &Value) -> String {
        if arg_bool(args, "force") == Some(true) {
            "last change (force)".into()
        } else {
            "last change".into()
        }
    }

    fn target_paths(&self, _args: &Value, ctx: &ToolContext) -> Option<Vec<std::path::PathBuf>> {
        Some(
            ctx.journal
                .lock()
                .map(|j| j.paths_of_last(1))
                .unwrap_or_default(),
        )
    }

    fn preview(&self, _args: &Value, ctx: &ToolContext) -> Option<String> {
        let j = ctx.journal.lock().ok()?;
        let (id, tool, summary) = j.last()?;
        Some(format!("Reverts change #{id}: {tool} {summary}"))
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            if ctx.depth > 0 {
                return ToolOutput::error(
                    "undo is not available to subagents; report the change to the caller instead",
                );
            }
            match undo_last(ctx, arg_bool(&args, "force") == Some(true), true) {
                Ok((msg, details)) => ToolOutput::text(msg).with_details(details),
                Err(e) => ToolOutput::error(e),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch_intel::snapshot;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn undo_reverts_newest_first_and_refuses_on_conflict() {
        let ws = TempWs::new("undo");
        let a = ws.write("a.txt", "one\n");
        let ctx = ws.ctx();
        assert!(
            run(&UndoTool, json!({}), &ctx)
                .await
                .text_content()
                .contains("Nothing to undo")
        );
        for (from, to) in [("one", "two"), ("two", "three")] {
            let snap = snapshot(std::slice::from_ref(&a));
            std::fs::write(&a, format!("{to}\n")).unwrap();
            assert_eq!(std::fs::read_to_string(&a).unwrap().trim(), to, "{from}");
            ctx.journal.lock().unwrap().record("edit", "a.txt", snap);
        }
        let out = run(&UndoTool, json!({}), &ctx).await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(
            out.text_content().contains("Undid change #2"),
            "{}",
            out.text_content()
        );
        assert!(out.text_content().contains("next undo reverts #1"));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "two\n");
        assert!(
            out.details.unwrap()["diff"]
                .as_str()
                .unwrap()
                .contains("+two")
        );

        std::fs::write(&a, "edited by someone else\n").unwrap();
        let out = run(&UndoTool, json!({}), &ctx).await;
        assert!(out.is_error && out.text_content().contains("changed after change #1"));
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "edited by someone else\n"
        );
        let out = run(&UndoTool, json!({"force": true}), &ctx).await;
        assert!(
            out.text_content()
                .contains("Overwrote later changes to a.txt")
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\n");
        assert!(render_list(&ctx).contains("No journaled changes"));

        let mut sub = ctx.clone();
        sub.depth = 1;
        assert!(
            run(&UndoTool, json!({}), &sub)
                .await
                .text_content()
                .contains("not available to subagents")
        );
    }
}
