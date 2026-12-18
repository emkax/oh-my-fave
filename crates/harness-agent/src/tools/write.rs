//! `write`: create or overwrite a file. Overwriting needs a prior `read`
//! of the same version, so the agent cannot clobber changes it never saw.

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, require_str, stamp};
use crate::abort::AbortSignal;
use crate::diff::unified;
use crate::provider::BoxFuture;

pub struct WriteTool;

pub const MAX_WRITE_BYTES: usize = 10 * 1024 * 1024;

/// Fails when `path` exists and was not read, or changed since it was read.
pub fn check_fresh(ctx: &ToolContext, path: &std::path::Path, shown: &str) -> Result<(), String> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(());
    };
    match ctx.last_read(path) {
        None => Err(format!(
            "{shown} already exists. Read it first, then write or edit it."
        )),
        Some(seen) if seen != stamp(&meta) => Err(format!(
            "{shown} changed on disk after you read it (someone else edited it). Read it again before changing it."
        )),
        Some(_) => Ok(()),
    }
}

/// Writes via a temp file and rename so readers never see half a file.
pub fn atomic_write(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.ohmyfave-{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    std::fs::write(&tmp, content)?;
    if let Some(p) = perms {
        let _ = std::fs::set_permissions(&tmp, p);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

impl Tool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }

    fn description(&self) -> String {
        "Create a new file or replace an existing file's entire content. Parent folders are created. To change part of a file use \
         edit instead. Existing files must be read first."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path, relative to the working directory or absolute"},
                "content": {"type": "string", "description": "Complete file content"}
            },
            "required": ["path", "content"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn summary(&self, args: &Value) -> String {
        let lines = args["content"].as_str().map_or(0, |c| c.lines().count());
        format!("{} ({lines} lines)", args["path"].as_str().unwrap_or("?"))
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let path = ctx.resolve(args.get("path")?.as_str()?);
        let content = args.get("content")?.as_str()?;
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let (diff, _) = unified(&old, content, &ctx.display(&path), 3);
        Some(ctx.redactor.redact(&diff))
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let (raw, content) = match (require_str(&args, "path"), require_str(&args, "content")) {
                (Ok(p), Ok(c)) => (p, c),
                (Err(e), _) | (_, Err(e)) => return ToolOutput::error(e),
            };
            if content.len() > MAX_WRITE_BYTES {
                return ToolOutput::error("content exceeds 10 MB");
            }
            let path = ctx.resolve(raw);
            let shown = ctx.display(&path);
            if path.is_dir() {
                return ToolOutput::error(format!("{shown} is a directory"));
            }
            if let Err(e) = check_fresh(ctx, &path, &shown) {
                return ToolOutput::error(e);
            }
            let old = std::fs::read_to_string(&path).ok();
            let created = old.is_none();
            if let Err(e) = atomic_write(&path, content) {
                return ToolOutput::error(format!("Cannot write {shown}: {e}"));
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                ctx.mark_read(&path, &meta);
            }
            let (diff, st) = unified(old.as_deref().unwrap_or(""), content, &shown, 3);
            let lines = content.lines().count();
            let msg = if created {
                format!("Created {shown} ({lines} lines, {} bytes).", content.len())
            } else if diff.is_empty() {
                format!("{shown} unchanged (content identical).")
            } else {
                format!(
                    "Wrote {shown} ({lines} lines): +{} -{}.",
                    st.added, st.removed
                )
            };
            ToolOutput::text(msg).with_details(json!({
                "path": shown, "created": created, "diff": ctx.redactor.redact(&diff),
                "added": st.added, "removed": st.removed, "firstChangedLine": st.first_changed_line
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::read::ReadTool;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn creates_files_and_requires_read_before_overwrite() {
        let ws = TempWs::new("write");
        let ctx = ws.ctx();
        let out = run(
            &WriteTool,
            json!({"path": "deep/new/file.txt", "content": "a\nb\n"}),
            &ctx,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(out.text_content().starts_with("Created deep/new/file.txt"));
        assert_eq!(
            std::fs::read_to_string(ws.root.join("deep/new/file.txt")).unwrap(),
            "a\nb\n"
        );

        ws.write("existing.txt", "old\n");
        let blocked = run(
            &WriteTool,
            json!({"path": "existing.txt", "content": "new\n"}),
            &ctx,
        )
        .await;
        assert!(blocked.is_error);
        assert!(blocked.text_content().contains("Read it first"));

        run(&ReadTool, json!({"path": "existing.txt"}), &ctx).await;
        let ok = run(
            &WriteTool,
            json!({"path": "existing.txt", "content": "new\n"}),
            &ctx,
        )
        .await;
        assert!(!ok.is_error);
        assert_eq!(ok.details.as_ref().unwrap()["added"], 1);
        assert!(
            ok.details.as_ref().unwrap()["diff"]
                .as_str()
                .unwrap()
                .contains("-old\n+new")
        );

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            ws.root.join("existing.txt"),
            "changed by someone else, longer\n",
        )
        .unwrap();
        let stale = run(
            &WriteTool,
            json!({"path": "existing.txt", "content": "mine\n"}),
            &ctx,
        )
        .await;
        assert!(stale.text_content().contains("changed on disk"));
    }
}
