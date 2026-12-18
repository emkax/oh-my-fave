//! `grep`: search file contents with a regular expression, respecting
//! `.gitignore`. Output modes: matching lines with line numbers (default),
//! file names only, or counts per file.

use regex::RegexBuilder;
use serde_json::{Value, json};

use super::{
    MAX_LINE_CHARS, MAX_OUTPUT_BYTES, Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool,
    arg_str, arg_u64, clip_line, require_str,
};
use crate::abort::AbortSignal;
use crate::glob::Glob;
use crate::provider::BoxFuture;
use crate::walk::{WalkOptions, walk};

pub struct GrepTool;

const DEFAULT_LIMIT: usize = 200;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8192)].contains(&0)
}

impl Tool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> String {
        "Search file contents with a regular expression (Rust regex syntax). Respects .gitignore and skips binary files. Use glob \
         to filter files (for example \"*.rs\" or \"src/**/*.ts\"), ignoreCase, literal for plain text, and context for lines \
         around each match. outputMode: \"content\" (default, file:line:text), \"files\" (paths only) or \"count\"."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regular expression (or plain text with literal=true)"},
                "path": {"type": "string", "description": "File or folder to search (default: working directory)"},
                "glob": {"type": "string", "description": "Only search files matching this glob"},
                "ignoreCase": {"type": "boolean"},
                "literal": {"type": "boolean", "description": "Treat pattern as plain text"},
                "context": {"type": "integer", "description": "Lines of context before and after each match", "minimum": 0},
                "outputMode": {"type": "string", "enum": ["content", "files", "count"]},
                "limit": {"type": "integer", "description": "Maximum matches (content) or files (files/count); default 200", "minimum": 1}
            },
            "required": ["pattern"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        let mut s = format!("/{}/", args["pattern"].as_str().unwrap_or("?"));
        if let Some(p) = args["path"].as_str() {
            s.push_str(&format!(" in {p}"));
        }
        if let Some(g) = args["glob"].as_str() {
            s.push_str(&format!(" ({g})"));
        }
        s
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
                Ok(p) if !p.is_empty() => p,
                _ => return ToolOutput::error("pattern is required"),
            };
            let literal = arg_bool(&args, "literal").unwrap_or(false);
            let src = if literal {
                regex::escape(pattern)
            } else {
                pattern.to_string()
            };
            let re = match RegexBuilder::new(&src)
                .case_insensitive(arg_bool(&args, "ignoreCase").unwrap_or(false))
                .size_limit(10 << 20)
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    return ToolOutput::error(format!(
                        "Invalid regex: {e}. Set literal=true to search for plain text."
                    ));
                }
            };
            let glob = match arg_str(&args, "glob").map(Glob::new).transpose() {
                Ok(g) => g,
                Err(e) => return ToolOutput::error(e.to_string()),
            };
            let mode = arg_str(&args, "outputMode").unwrap_or("content");
            if !matches!(mode, "content" | "files" | "count") {
                return ToolOutput::error("outputMode must be content, files or count");
            }
            let context = arg_u64(&args, "context").unwrap_or(0).min(10) as usize;
            let limit = arg_u64(&args, "limit")
                .map_or(DEFAULT_LIMIT, |l| l as usize)
                .clamp(1, 5000);
            let root = arg_str(&args, "path").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve(p));
            if !root.exists() {
                return ToolOutput::error(format!("Path not found: {}", ctx.display(&root)));
            }

            let mut files: Vec<std::path::PathBuf> = Vec::new();
            if root.is_file() {
                files.push(root.clone());
            } else {
                walk(&root, &WalkOptions::default(), |e| {
                    if !e.is_dir
                        && !e.is_symlink
                        && glob.as_ref().is_none_or(|g| g.matches_path(&e.rel))
                    {
                        files.push(e.abs.clone());
                    }
                    !abort.is_aborted()
                });
            }

            let mut out = String::new();
            let (mut matches, mut files_hit, mut truncated) = (0usize, 0usize, false);
            for f in &files {
                if abort.is_aborted() {
                    return ToolOutput::error("grep aborted");
                }
                if std::fs::metadata(f)
                    .map(|m| m.len() > MAX_FILE_BYTES)
                    .unwrap_or(true)
                {
                    continue;
                }
                let Ok(bytes) = std::fs::read(f) else {
                    continue;
                };
                if is_binary(&bytes) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text.split_terminator('\n').collect();
                let hits: Vec<usize> = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| re.is_match(l))
                    .map(|(i, _)| i)
                    .collect();
                if hits.is_empty() {
                    continue;
                }
                files_hit += 1;
                let shown = ctx.display(f);
                match mode {
                    "files" => out.push_str(&format!("{shown}\n")),
                    "count" => out.push_str(&format!("{shown}:{}\n", hits.len())),
                    _ => {
                        let mut printed_to: Option<usize> = None;
                        for &h in &hits {
                            if matches >= limit {
                                truncated = true;
                                break;
                            }
                            matches += 1;
                            let from = h.saturating_sub(context);
                            let to = (h + context).min(lines.len() - 1);
                            if context > 0 && printed_to.is_some_and(|p| from > p + 1) {
                                out.push_str("--\n");
                            }
                            for (i, line) in lines
                                .iter()
                                .enumerate()
                                .take(to + 1)
                                .skip(printed_to.map_or(from, |p| from.max(p + 1)))
                            {
                                let sep = if i == h { ':' } else { '-' };
                                out.push_str(&format!(
                                    "{shown}{sep}{}{sep}{}\n",
                                    i + 1,
                                    clip_line(line.trim_end_matches('\r'), MAX_LINE_CHARS.min(500))
                                ));
                            }
                            printed_to = Some(to);
                        }
                    }
                }
                if mode != "content" && files_hit >= limit {
                    truncated = true;
                }
                if truncated || out.len() > MAX_OUTPUT_BYTES {
                    truncated = true;
                    break;
                }
            }
            if files_hit == 0 {
                return ToolOutput::text(format!(
                    "No matches for /{pattern}/ in {} files.",
                    files.len()
                ))
                .with_details(json!({"matches": 0, "files": 0}));
            }
            let (mut body, cut) = super::truncate_head(&out, usize::MAX, MAX_OUTPUT_BYTES);
            if truncated || cut {
                body.push_str(&format!(
                    "\n[Results limited to {limit}. Narrow the pattern, path or glob to see more.]"
                ));
            }
            ToolOutput::text(ctx.redactor.redact(&body)).with_details(json!({"matches": matches, "files": files_hit, "searched": files.len(), "truncated": truncated}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn searches_with_modes_context_globs_and_gitignore() {
        let ws = TempWs::new("grep");
        ws.write(".gitignore", "target/\n");
        ws.write(
            "src/main.rs",
            "fn main() {\n    let total = add(1, 2);\n    println!(\"{total}\");\n}\n",
        );
        ws.write(
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n// TODO: tests\n",
        );
        ws.write("notes.md", "add more docs\nTODO: later\n");
        ws.write("target/debug/build.rs", "fn add() {}\n");
        ws.write("blob.bin", "add\0add");
        let ctx = ws.ctx();

        let out = run(&GrepTool, json!({"pattern": r"\badd\("}), &ctx).await;
        let t = out.text_content();
        assert!(
            t.contains("src/main.rs:2:    let total = add(1, 2);"),
            "{t}"
        );
        assert!(!t.contains("target/"), "gitignored folders are skipped");
        assert!(!t.contains("blob.bin"));

        let files = run(
            &GrepTool,
            json!({"pattern": "todo", "ignoreCase": true, "outputMode": "files"}),
            &ctx,
        )
        .await;
        assert_eq!(files.text_content(), "notes.md\nsrc/lib.rs\n");
        let count = run(
            &GrepTool,
            json!({"pattern": "add", "glob": "*.rs", "outputMode": "count"}),
            &ctx,
        )
        .await;
        assert_eq!(count.text_content(), "src/lib.rs:1\nsrc/main.rs:1\n");

        let ctxout = run(&GrepTool, json!({"pattern": "println", "context": 1}), &ctx).await;
        assert_eq!(
            ctxout.text_content(),
            "src/main.rs-2-    let total = add(1, 2);\nsrc/main.rs:3:    println!(\"{total}\");\nsrc/main.rs-4-}\n"
        );

        let lit = run(
            &GrepTool,
            json!({"pattern": "add(1,", "literal": true}),
            &ctx,
        )
        .await;
        assert!(lit.text_content().contains("main.rs:2"));
        assert!(
            run(&GrepTool, json!({"pattern": "add("}), &ctx)
                .await
                .text_content()
                .contains("Invalid regex")
        );
        assert!(
            run(&GrepTool, json!({"pattern": "zzz_nothing"}), &ctx)
                .await
                .text_content()
                .starts_with("No matches")
        );
        let limited = run(&GrepTool, json!({"pattern": "a", "limit": 1}), &ctx).await;
        assert!(limited.text_content().contains("[Results limited to 1."));
        let single = run(
            &GrepTool,
            json!({"pattern": "TODO", "path": "notes.md"}),
            &ctx,
        )
        .await;
        assert_eq!(single.text_content(), "notes.md:2:TODO: later\n");
    }
}
