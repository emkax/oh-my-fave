//! `edit`: exact string replacements in a file, applied all-or-nothing.
//! Each `oldText` must match exactly once unless `replaceAll` is set. If an
//! exact match fails, a match that ignores trailing whitespace and line
//! endings is tried, which fixes the most common model copy errors.

use serde_json::{Value, json};

use super::write::{atomic_write, check_fresh};
use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool, require_str};
use crate::abort::AbortSignal;
use crate::diff::unified;
use crate::provider::BoxFuture;

pub struct EditTool;

#[derive(Debug, Clone)]
struct Edit {
    old: String,
    new: String,
    all: bool,
}

fn parse_edits(args: &Value) -> Result<Vec<Edit>, String> {
    let one = |v: &Value| -> Result<Edit, String> {
        let old = v
            .get("oldText")
            .or(v.get("old_string"))
            .and_then(Value::as_str)
            .ok_or("each edit needs oldText")?;
        let new = v
            .get("newText")
            .or(v.get("new_string"))
            .and_then(Value::as_str)
            .ok_or("each edit needs newText")?;
        let all = v
            .get("replaceAll")
            .or(v.get("replace_all"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if old.is_empty() {
            return Err("oldText must not be empty; use write to create a file".into());
        }
        if old == new {
            return Err("oldText and newText are identical".into());
        }
        Ok(Edit {
            old: old.into(),
            new: new.into(),
            all,
        })
    };
    match args.get("edits").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => list.iter().map(one).collect(),
        _ => Ok(vec![one(args)?]),
    }
}

fn line_starts(s: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(s.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

fn line_of(starts: &[usize], byte: usize) -> usize {
    starts.partition_point(|&s| s <= byte)
}

/// Finds `needle` by comparing lines with trailing whitespace removed.
/// Returns byte ranges in `hay` covering whole lines.
fn fuzzy_find(hay: &str, needle: &str) -> Vec<(usize, usize)> {
    let norm = |s: &str| s.trim_end().to_string();
    let n_lines: Vec<String> = needle
        .trim_end_matches('\n')
        .split('\n')
        .map(norm)
        .collect();
    if n_lines.iter().all(String::is_empty) {
        return Vec::new();
    }
    let starts = line_starts(hay);
    let h_lines: Vec<&str> = hay.split('\n').collect();
    let mut found = Vec::new();
    if h_lines.len() < n_lines.len() {
        return found;
    }
    for i in 0..=h_lines.len() - n_lines.len() {
        if (0..n_lines.len()).all(|j| norm(h_lines[i + j]) == n_lines[j]) {
            let start = starts[i];
            let last = i + n_lines.len() - 1;
            let mut end = starts[last] + h_lines[last].len();
            if needle.ends_with('\n') && end < hay.len() {
                end += 1;
            }
            found.push((start, end));
        }
    }
    found
}

fn apply(content: &str, edits: &[Edit]) -> Result<(String, Vec<String>), String> {
    let mut text = content.to_string();
    let mut notes = Vec::new();
    for (n, e) in edits.iter().enumerate() {
        let label = if edits.len() > 1 {
            format!("edit {}: ", n + 1)
        } else {
            String::new()
        };
        let exact: Vec<usize> = text.match_indices(&e.old).map(|(i, _)| i).collect();
        let ranges: Vec<(usize, usize)> = if !exact.is_empty() {
            exact.iter().map(|&i| (i, i + e.old.len())).collect()
        } else {
            // Model may have sent LF where the file has CRLF, or different trailing spaces.
            let crlf = e.old.replace('\n', "\r\n");
            let crlf_hits: Vec<usize> = if text.contains('\r') {
                text.match_indices(&crlf).map(|(i, _)| i).collect()
            } else {
                Vec::new()
            };
            if !crlf_hits.is_empty() {
                crlf_hits.iter().map(|&i| (i, i + crlf.len())).collect()
            } else {
                let fuzzy = fuzzy_find(&text, &e.old);
                if !fuzzy.is_empty() {
                    notes.push(format!("{label}matched ignoring trailing whitespace"));
                }
                fuzzy
            }
        };
        if ranges.is_empty() {
            let hint = e
                .old
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(str::trim)
                .unwrap_or("");
            let near: Vec<usize> = if hint.is_empty() {
                Vec::new()
            } else {
                let starts = line_starts(&text);
                text.match_indices(hint)
                    .map(|(i, _)| line_of(&starts, i))
                    .take(3)
                    .collect()
            };
            let near = if near.is_empty() {
                String::new()
            } else {
                format!(
                    " The first line appears at line(s) {}; read the file again and copy the text exactly.",
                    near.iter()
                        .map(|l| l.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(format!("{label}oldText not found in file.{near}"));
        }
        if ranges.len() > 1 && !e.all {
            let starts = line_starts(&text);
            let lines: Vec<String> = ranges
                .iter()
                .take(5)
                .map(|(s, _)| line_of(&starts, *s).to_string())
                .collect();
            return Err(format!(
                "{label}oldText matches {} times (lines {}). Add surrounding lines to make it unique, or set replaceAll.",
                ranges.len(),
                lines.join(", ")
            ));
        }
        let new = if text.contains("\r\n") && !e.new.contains('\r') {
            e.new.replace('\n', "\r\n")
        } else {
            e.new.clone()
        };
        for &(s, end) in ranges.iter().rev() {
            text.replace_range(s..end, &new);
        }
        if ranges.len() > 1 {
            notes.push(format!("{label}replaced {} occurrences", ranges.len()));
        }
    }
    Ok((text, notes))
}

impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> String {
        "Edit a file by replacing exact text. Give oldText (copied exactly from the file, including indentation) and newText. \
         oldText must match exactly once unless replaceAll is true. For several changes in one file pass `edits`: a list of \
         {oldText, newText, replaceAll?} applied in order; all succeed or none are applied. Read the file before editing."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File to edit"},
                "oldText": {"type": "string", "description": "Exact text to replace"},
                "newText": {"type": "string", "description": "Replacement text"},
                "replaceAll": {"type": "boolean", "description": "Replace every occurrence"},
                "edits": {
                    "type": "array",
                    "description": "Several replacements applied in order (instead of oldText/newText)",
                    "items": {
                        "type": "object",
                        "properties": {"oldText": {"type": "string"}, "newText": {"type": "string"}, "replaceAll": {"type": "boolean"}},
                        "required": ["oldText", "newText"]
                    }
                }
            },
            "required": ["path"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn summary(&self, args: &Value) -> String {
        let n = args["edits"].as_array().map_or(1, Vec::len);
        let path = args["path"].as_str().unwrap_or("?");
        if n > 1 {
            format!("{path} ({n} edits)")
        } else {
            path.to_string()
        }
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let path = ctx.resolve(args.get("path")?.as_str()?);
        let edits = parse_edits(args).ok()?;
        let content = std::fs::read_to_string(&path).ok()?;
        let (updated, _) = apply(&content, &edits).ok()?;
        let (diff, _) = unified(&content, &updated, &ctx.display(&path), 3);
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
            let raw = match require_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolOutput::error(e),
            };
            let edits = match parse_edits(&args) {
                Ok(e) => e,
                Err(e) => return ToolOutput::error(e),
            };
            let _ = arg_bool(&args, "replaceAll");
            let path = ctx.resolve(raw);
            let shown = ctx.display(&path);
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return ToolOutput::error(format!(
                        "File not found: {shown}. Use write to create it."
                    ));
                }
                Err(e) => return ToolOutput::error(format!("Cannot read {shown}: {e}")),
            };
            if let Err(e) = check_fresh(ctx, &path, &shown) {
                return ToolOutput::error(e);
            }
            let (updated, notes) = match apply(&content, &edits) {
                Ok(r) => r,
                Err(e) => return ToolOutput::error(format!("No changes made to {shown}: {e}")),
            };
            if let Err(e) = atomic_write(&path, &updated) {
                return ToolOutput::error(format!("Cannot write {shown}: {e}"));
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                ctx.mark_read(&path, &meta);
            }
            let (diff, st) = unified(&content, &updated, &shown, 3);
            let mut msg = format!("Edited {shown}: +{} -{}", st.added, st.removed);
            if let Some(l) = st.first_changed_line {
                msg.push_str(&format!(" (first change at line {l})"));
            }
            msg.push('.');
            if !notes.is_empty() {
                msg.push_str(&format!(" Note: {}.", notes.join("; ")));
            }
            ToolOutput::text(msg).with_details(json!({
                "path": shown, "diff": ctx.redactor.redact(&diff), "added": st.added, "removed": st.removed,
                "firstChangedLine": st.first_changed_line, "edits": edits.len()
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::read::ReadTool;
    use crate::tools::testutil::{TempWs, run};

    async fn setup(content: &str) -> (TempWs, ToolContext) {
        let ws = TempWs::new("edit");
        ws.write("f.rs", content);
        let ctx = ws.ctx();
        run(&ReadTool, json!({"path": "f.rs"}), &ctx).await;
        (ws, ctx)
    }

    #[tokio::test]
    async fn single_and_multi_edits_with_uniqueness_rules() {
        let (ws, ctx) = setup("fn a() {\n    1\n}\nfn b() {\n    1\n}\n").await;
        let dup = run(
            &EditTool,
            json!({"path": "f.rs", "oldText": "    1\n", "newText": "    2\n"}),
            &ctx,
        )
        .await;
        assert!(dup.is_error);
        assert!(
            dup.text_content().contains("matches 2 times (lines 2, 5)"),
            "{}",
            dup.text_content()
        );

        let ok = run(
            &EditTool,
            json!({"path": "f.rs", "edits": [
                {"oldText": "fn a() {\n    1", "newText": "fn a() {\n    10"},
                {"oldText": "fn b() {\n    1", "newText": "fn b() {\n    20"}
            ]}),
            &ctx,
        )
        .await;
        assert!(!ok.is_error, "{}", ok.text_content());
        assert_eq!(
            std::fs::read_to_string(ws.root.join("f.rs")).unwrap(),
            "fn a() {\n    10\n}\nfn b() {\n    20\n}\n"
        );
        assert!(
            ok.details.unwrap()["diff"]
                .as_str()
                .unwrap()
                .contains("+    10")
        );

        let all = run(
            &EditTool,
            json!({"path": "f.rs", "oldText": "fn ", "newText": "pub fn ", "replaceAll": true}),
            &ctx,
        )
        .await;
        assert!(all.text_content().contains("replaced 2 occurrences"));
    }

    #[tokio::test]
    async fn failed_multi_edit_changes_nothing() {
        let (ws, ctx) = setup("alpha\nbeta\n").await;
        let out = run(
            &EditTool,
            json!({"path": "f.rs", "edits": [
                {"oldText": "alpha", "newText": "ALPHA"},
                {"oldText": "gamma", "newText": "GAMMA"}
            ]}),
            &ctx,
        )
        .await;
        assert!(out.is_error);
        assert!(out.text_content().contains("edit 2: oldText not found"));
        assert_eq!(
            std::fs::read_to_string(ws.root.join("f.rs")).unwrap(),
            "alpha\nbeta\n"
        );
    }

    #[tokio::test]
    async fn tolerates_trailing_whitespace_and_crlf() {
        let (ws, ctx) = setup("let x = 1;   \nlet y = 2;\n").await;
        let out = run(&EditTool, json!({"path": "f.rs", "oldText": "let x = 1;\nlet y = 2;\n", "newText": "let x = 3;\nlet y = 4;\n"}), &ctx).await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(out.text_content().contains("ignoring trailing whitespace"));
        assert_eq!(
            std::fs::read_to_string(ws.root.join("f.rs")).unwrap(),
            "let x = 3;\nlet y = 4;\n"
        );

        let (ws2, ctx2) = setup("one\r\ntwo\r\nthree\r\n").await;
        let out = run(
            &EditTool,
            json!({"path": "f.rs", "oldText": "one\ntwo", "newText": "uno\ndos"}),
            &ctx2,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        assert_eq!(
            std::fs::read_to_string(ws2.root.join("f.rs")).unwrap(),
            "uno\r\ndos\r\nthree\r\n"
        );
    }

    #[tokio::test]
    async fn requires_prior_read_and_reports_hints() {
        let ws = TempWs::new("edit-unread");
        ws.write("g.rs", "hello world\n");
        let ctx = ws.ctx();
        let out = run(
            &EditTool,
            json!({"path": "g.rs", "oldText": "hello", "newText": "bye"}),
            &ctx,
        )
        .await;
        assert!(out.text_content().contains("Read it first"));
        run(&ReadTool, json!({"path": "g.rs"}), &ctx).await;
        let miss = run(
            &EditTool,
            json!({"path": "g.rs", "oldText": "hello world!\nmore", "newText": "x"}),
            &ctx,
        )
        .await;
        assert!(miss.is_error);
        assert!(
            run(
                &EditTool,
                json!({"path": "g.rs", "oldText": "", "newText": "x"}),
                &ctx
            )
            .await
            .is_error
        );
        assert!(
            run(
                &EditTool,
                json!({"path": "missing.rs", "oldText": "a", "newText": "b"}),
                &ctx
            )
            .await
            .text_content()
            .contains("Use write")
        );
    }
}
