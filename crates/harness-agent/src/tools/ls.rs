//! `ls`: directory listing with types and sizes, directories first.

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool, arg_str, arg_u64};
use crate::abort::AbortSignal;
use crate::provider::BoxFuture;
use crate::walk::{WalkOptions, walk};

pub struct LsTool;

const MAX_ENTRIES: usize = 1000;

pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

impl Tool for LsTool {
    fn name(&self) -> &'static str {
        "ls"
    }

    fn description(&self) -> String {
        "List a folder: directories first (ending in /), then files with sizes. depth > 1 shows a tree (gitignore respected). \
         Hidden entries are included unless hidden=false."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Folder (default: working directory)"},
                "depth": {"type": "integer", "minimum": 1, "maximum": 5, "description": "Levels to show (default 1)"},
                "hidden": {"type": "boolean", "description": "Include dotfiles (default true)"},
                "summaries": {"type": "boolean", "description": "Annotate directories with a 1-line summary from their .md guide (default false)"}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        args["path"].as_str().unwrap_or(".").to_string()
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let dir = arg_str(&args, "path").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve(p));
            let shown = ctx.display(&dir);
            if !dir.exists() {
                return ToolOutput::error(format!("Not found: {shown}"));
            }
            if !dir.is_dir() {
                return ToolOutput::error(format!("{shown} is a file. Use read to view it."));
            }
            let hidden = arg_bool(&args, "hidden").unwrap_or(true);
            let summaries = arg_bool(&args, "summaries").unwrap_or(false);
            let depth = arg_u64(&args, "depth").unwrap_or(1).clamp(1, 5) as usize;
            let mut out = String::new();
            let mut count = 0usize;
            let mut truncated = false;
            if depth == 1 {
                let Ok(read) = std::fs::read_dir(&dir) else {
                    return ToolOutput::error(format!("Cannot list {shown}"));
                };
                let mut entries: Vec<(bool, String, u64, bool)> = read
                    .filter_map(|e| e.ok())
                    .map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        let ft = e.file_type().ok();
                        let link = ft.is_some_and(|t| t.is_symlink());
                        let meta = std::fs::metadata(e.path()).ok();
                        let is_dir = meta.as_ref().is_some_and(std::fs::Metadata::is_dir);
                        (is_dir, name, meta.map_or(0, |m| m.len()), link)
                    })
                    .filter(|(_, n, _, _)| hidden || !n.starts_with('.'))
                    .collect();
                entries.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
                });
                for (is_dir, name, size, link) in entries {
                    count += 1;
                    if count > MAX_ENTRIES {
                        truncated = true;
                        break;
                    }
                    let arrow = if link { " ->" } else { "" };
                    if is_dir {
                        let note = if summaries {
                            dir_note(&dir.join(&name))
                        } else {
                            String::new()
                        };
                        out.push_str(&format!("{name}/{arrow}{note}\n"));
                    } else {
                        out.push_str(&format!("{name}{arrow}  ({})\n", human_size(size)));
                    }
                }
            } else {
                let opts = WalkOptions {
                    max_depth: Some(depth - 1),
                    ..WalkOptions::default()
                };
                walk(&dir, &opts, |e| {
                    let name = e.rel.rsplit('/').next().unwrap_or(&e.rel);
                    if !hidden && name.starts_with('.') {
                        return true;
                    }
                    count += 1;
                    if count > MAX_ENTRIES {
                        truncated = true;
                        return false;
                    }
                    let indent = "  ".repeat(e.rel.matches('/').count());
                    if e.is_dir {
                        let note = if summaries {
                            dir_note(&e.abs)
                        } else {
                            String::new()
                        };
                        out.push_str(&format!("{indent}{name}/{note}\n"));
                    } else {
                        let size = std::fs::metadata(&e.abs).map_or(0, |m| m.len());
                        out.push_str(&format!("{indent}{name}  ({})\n", human_size(size)));
                    }
                    true
                });
            }
            if out.is_empty() {
                return ToolOutput::text(format!("{shown} is empty."));
            }
            if truncated {
                out.push_str(&format!("\n[Showing the first {MAX_ENTRIES} entries.]"));
            }
            ToolOutput::text(out).with_details(
                json!({"path": shown, "entries": count.min(MAX_ENTRIES), "truncated": truncated}),
            )
        })
    }
}

fn dir_note(path: &std::path::Path) -> String {
    match crate::nav::folder_summary(path) {
        Some((guide, Some(sum))) => format!("  — [{guide}] {sum}"),
        Some((guide, None)) => format!("  — [{guide}]"),
        None => "  — [missing .md]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn lists_dirs_first_with_sizes_and_tree_depth() {
        let ws = TempWs::new("ls");
        ws.write("b.txt", "12345");
        ws.write(".env", "x");
        ws.write("src/a.rs", "");
        ws.write("src/inner/z.rs", "");
        ws.write("A.md", "");
        let ctx = ws.ctx();
        assert_eq!(
            run(&LsTool, json!({}), &ctx).await.text_content(),
            "src/\n.env  (1 B)\nA.md  (0 B)\nb.txt  (5 B)\n"
        );
        assert!(
            !run(&LsTool, json!({"hidden": false}), &ctx)
                .await
                .text_content()
                .contains(".env")
        );
        let tree = run(&LsTool, json!({"path": "src", "depth": 2}), &ctx)
            .await
            .text_content();
        assert_eq!(tree, "a.rs  (0 B)\ninner/\n  z.rs  (0 B)\n");
        assert!(run(&LsTool, json!({"path": "b.txt"}), &ctx).await.is_error);
        assert_eq!(human_size(1536), "1.5 KB");

        ws.write("src/README.md", "# Source\nCore library code.\n");
        let with_sum = run(&LsTool, json!({"summaries": true}), &ctx)
            .await
            .text_content();
        assert!(with_sum.contains("src/  — [README.md] Core library code."));
    }
}
