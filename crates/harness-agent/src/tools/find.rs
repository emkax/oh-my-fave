//! `find`: list files matching a glob, respecting `.gitignore`.

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_str, arg_u64, require_str};
use crate::abort::AbortSignal;
use crate::glob::Glob;
use crate::provider::BoxFuture;
use crate::walk::{WalkOptions, walk};

pub struct FindTool;

const DEFAULT_LIMIT: usize = 500;

impl Tool for FindTool {
    fn name(&self) -> &'static str {
        "find"
    }

    fn description(&self) -> String {
        "Find files by glob pattern, respecting .gitignore. A pattern without '/' matches file names anywhere (\"*.rs\"); a pattern \
         with '/' matches paths relative to the search folder (\"src/**/*.test.ts\"). Results are sorted by path, or by most \
         recently modified first with sort=\"modified\". Default limit 500."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Glob pattern"},
                "path": {"type": "string", "description": "Folder to search (default: working directory)"},
                "type": {"type": "string", "enum": ["file", "dir", "any"], "description": "Default: file"},
                "sort": {"type": "string", "enum": ["path", "modified"]},
                "limit": {"type": "integer", "minimum": 1}
            },
            "required": ["pattern"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        let p = args["pattern"].as_str().unwrap_or("?");
        args["path"]
            .as_str()
            .map_or_else(|| p.to_string(), |d| format!("{p} in {d}"))
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let pattern = match require_str(&args, "pattern") {
                Ok(p) => p,
                Err(e) => return ToolOutput::error(e),
            };
            let glob = match Glob::new(pattern) {
                Ok(g) => g,
                Err(e) => return ToolOutput::error(e.to_string()),
            };
            let root = arg_str(&args, "path").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve(p));
            if !root.is_dir() {
                return ToolOutput::error(format!("Not a folder: {}", ctx.display(&root)));
            }
            let kind = arg_str(&args, "type").unwrap_or("file");
            let limit = arg_u64(&args, "limit")
                .map_or(DEFAULT_LIMIT, |l| l as usize)
                .clamp(1, 10_000);
            let by_mtime = arg_str(&args, "sort") == Some("modified");
            let mut hits: Vec<(String, std::path::PathBuf)> = Vec::new();
            let mut truncated = false;
            walk(&root, &WalkOptions::default(), |e| {
                let type_ok = match kind {
                    "dir" => e.is_dir,
                    "any" => true,
                    _ => !e.is_dir,
                };
                if type_ok && glob.matches_path(&e.rel) {
                    if !by_mtime && hits.len() >= limit {
                        truncated = true;
                        return false;
                    }
                    hits.push((e.rel.clone(), e.abs.clone()));
                }
                !abort.is_aborted()
            });
            if by_mtime {
                let mtime =
                    |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
                hits.sort_by_key(|(_, abs)| std::cmp::Reverse(mtime(abs)));
                if hits.len() > limit {
                    hits.truncate(limit);
                    truncated = true;
                }
            }
            if hits.is_empty() {
                return ToolOutput::text(format!("No files match {pattern}."))
                    .with_details(json!({"count": 0}));
            }
            let prefix = if root == ctx.cwd {
                String::new()
            } else {
                format!("{}/", ctx.display(&root))
            };
            let mut out: String = hits
                .iter()
                .map(|(rel, _)| format!("{prefix}{rel}\n"))
                .collect();
            if truncated {
                out.push_str(&format!(
                    "\n[Showing the first {limit} matches. Use a narrower pattern or path.]"
                ));
            }
            ToolOutput::text(out).with_details(json!({"count": hits.len(), "truncated": truncated}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn finds_by_name_and_path_globs() {
        let ws = TempWs::new("find");
        ws.write(".gitignore", "dist/\n");
        for f in [
            "src/a.rs",
            "src/deep/b.rs",
            "src/c.ts",
            "tests/a_test.rs",
            "dist/out.rs",
            "README.md",
        ] {
            ws.write(f, "x");
        }
        let ctx = ws.ctx();
        assert_eq!(
            run(&FindTool, json!({"pattern": "*.rs"}), &ctx)
                .await
                .text_content(),
            "src/a.rs\nsrc/deep/b.rs\ntests/a_test.rs\n"
        );
        assert_eq!(
            run(&FindTool, json!({"pattern": "src/**/*.rs"}), &ctx)
                .await
                .text_content(),
            "src/a.rs\nsrc/deep/b.rs\n"
        );
        assert_eq!(
            run(
                &FindTool,
                json!({"pattern": "*.rs", "path": "src/deep"}),
                &ctx
            )
            .await
            .text_content(),
            "src/deep/b.rs\n"
        );
        assert_eq!(
            run(&FindTool, json!({"pattern": "deep", "type": "dir"}), &ctx)
                .await
                .text_content(),
            "src/deep\n"
        );
        let lim = run(&FindTool, json!({"pattern": "*", "limit": 2}), &ctx).await;
        assert!(lim.text_content().contains("first 2 matches"));
        assert!(
            run(&FindTool, json!({"pattern": "*.zig"}), &ctx)
                .await
                .text_content()
                .starts_with("No files")
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        ws.write("src/newest.rs", "y");
        let recent = run(
            &FindTool,
            json!({"pattern": "*.rs", "sort": "modified", "limit": 1}),
            &ctx,
        )
        .await;
        assert!(recent.text_content().starts_with("src/newest.rs\n"));
    }
}
