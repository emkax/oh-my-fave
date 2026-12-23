//! `edit`: exact string replacements in a file, applied all-or-nothing.
//! Each `oldText` must match exactly once unless `replaceAll` is set. If an
//! exact match fails, a match that ignores trailing whitespace and line
//! endings is tried, which fixes the most common model copy errors.
//!
//! With `symbol` (a function, method, type: `name` or `Type::method`), the
//! edit is scoped to that symbol's lines, found by parsing the current file
//! with the repository symbol extractor. `oldText` then only has to be
//! unique inside the symbol; without `oldText`, `newText` replaces the
//! whole definition (and the doc comments above it when `newText` starts
//! with one).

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

/// What one call changes.
enum Change {
    Edits(Vec<Edit>),
    /// Replace the whole symbol with this text.
    Whole(String),
}

fn parse_request(args: &Value) -> Result<(Option<String>, Change), String> {
    let symbol = args
        .get("symbol")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let has_old = args.get("oldText").or(args.get("old_string")).is_some();
    let has_edits = args
        .get("edits")
        .and_then(Value::as_array)
        .is_some_and(|l| !l.is_empty());
    if symbol.is_some() && !has_old && !has_edits {
        let new = args
            .get("newText")
            .or(args.get("new_string"))
            .and_then(Value::as_str)
            .ok_or("with symbol and no oldText, newText replaces the whole symbol, but newText is missing")?;
        return Ok((symbol, Change::Whole(new.into())));
    }
    Ok((symbol, Change::Edits(parse_edits(args)?)))
}

fn starts_with_doc(text: &str) -> bool {
    let t = text.trim_start();
    ["///", "//!", "/**", "#[", "#![", "@", "\"\"\"", "# "]
        .iter()
        .any(|p| t.starts_with(p))
}

/// Applies a change to the whole file, or only inside `symbol`.
fn compute(
    content: &str,
    rel: &str,
    symbol: Option<&str>,
    change: &Change,
) -> Result<(String, Vec<String>), String> {
    let Some(sym) = symbol else {
        return match change {
            Change::Edits(e) => apply(content, e),
            Change::Whole(_) => Err("newText without oldText needs symbol".into()),
        };
    };
    let span = crate::patch_intel::symbol_lines(rel, content, sym)?;
    let where_ = format!("{} {sym} (lines {}-{})", span.kind, span.first, span.last);
    let (new_region, mut notes, first) = match change {
        Change::Edits(edits) => {
            let (s, e) = crate::patch_intel::line_span(content, span.first, span.last)
                .ok_or("the symbol's lines are outside the file")?;
            let (text, notes) = apply(&content[s..e], edits).map_err(|err| {
                format!(
                    "{err} (searched only {where_}; line numbers count from line {})",
                    span.first
                )
            })?;
            (text, notes, span.first)
        }
        Change::Whole(new) => {
            // Keep the doc comments above unless newText brings its own.
            let first = if starts_with_doc(new) {
                span.first
            } else {
                span.def
            };
            let (s, e) = crate::patch_intel::line_span(content, first, span.last)
                .ok_or("the symbol's lines are outside the file")?;
            let region = &content[s..e];
            let mut n = if content.contains("\r\n") && !new.contains('\r') {
                new.replace('\n', "\r\n")
            } else {
                new.clone()
            };
            if region.ends_with('\n') && !n.ends_with('\n') {
                n.push_str(if region.ends_with("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                });
            }
            if n == region {
                return Err(format!("newText is identical to the current {where_}"));
            }
            (n, Vec::new(), first)
        }
    };
    let (s, e) = crate::patch_intel::line_span(content, first, span.last)
        .ok_or("the symbol's lines are outside the file")?;
    notes.insert(0, format!("scoped to {where_}"));
    Ok((
        format!("{}{new_region}{}", &content[..s], &content[e..]),
        notes,
    ))
}

impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> String {
        "Edit a file by replacing exact text. Give oldText (copied exactly from the file, including indentation) and newText. \
         oldText must match exactly once unless replaceAll is true. For several changes in one file pass `edits`: a list of \
         {oldText, newText, replaceAll?} applied in order; all succeed or none are applied. symbol (function, method or \
         type, e.g. `Type::method`) limits matching to that definition; with symbol and no oldText, newText replaces the \
         whole definition. Read the file before editing."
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
                "symbol": {"type": "string", "description": "Only edit inside this definition (name or Type::method)"},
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
        let path = match args["symbol"].as_str() {
            Some(sym) if !sym.trim().is_empty() => format!("{path} {sym}"),
            _ => path.to_string(),
        };
        if n > 1 {
            format!("{path} ({n} edits)")
        } else {
            path
        }
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let path = ctx.resolve(args.get("path")?.as_str()?);
        let (symbol, change) = parse_request(args).ok()?;
        let content = std::fs::read_to_string(&path).ok()?;
        let (updated, _) =
            compute(&content, &ctx.display(&path), symbol.as_deref(), &change).ok()?;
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
            let (symbol, change) = match parse_request(&args) {
                Ok(r) => r,
                Err(e) => return ToolOutput::error(e),
            };
            let n_edits = match &change {
                Change::Edits(e) => e.len(),
                Change::Whole(_) => 1,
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
            let (updated, notes) = match compute(&content, &shown, symbol.as_deref(), &change) {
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
                "firstChangedLine": st.first_changed_line, "edits": n_edits, "symbol": symbol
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
    async fn symbol_scope_disambiguates_and_replaces_whole_definitions() {
        let src = "struct A;\nimpl A {\n    /// Adds one.\n    fn go(&self) -> u8 {\n        1\n    }\n}\nfn other() -> u8 {\n        1\n}\n";
        let (ws, ctx) = setup(src).await;
        let read = || std::fs::read_to_string(ws.root.join("f.rs")).unwrap();
        // Ambiguous in the file, unique inside A::go.
        let out = run(&EditTool, json!({"path": "f.rs", "symbol": "A::go", "oldText": "        1\n", "newText": "        2\n"}), &ctx).await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(
            out.text_content()
                .contains("scoped to method A::go (lines 3-6)"),
            "{}",
            out.text_content()
        );
        assert!(
            read().contains("fn go(&self) -> u8 {\n        2\n")
                && read().contains("fn other() -> u8 {\n        1\n")
        );
        // Not inside the symbol: the error says where it looked.
        let miss = run(
            &EditTool,
            json!({"path": "f.rs", "symbol": "other", "oldText": "Adds one", "newText": "x"}),
            &ctx,
        )
        .await;
        assert!(
            miss.is_error
                && miss
                    .text_content()
                    .contains("searched only function other (lines 8-10)"),
            "{}",
            miss.text_content()
        );
        // Whole replacement keeps the doc comment when newText has none.
        let out = run(&EditTool, json!({"path": "f.rs", "symbol": "go", "newText": "    fn go(&self) -> u8 {\n        3\n    }"}), &ctx).await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(
            read().contains("    /// Adds one.\n    fn go(&self) -> u8 {\n        3\n    }\n}\n"),
            "{}",
            read()
        );
        // ...and replaces it when newText starts with one.
        let out = run(&EditTool, json!({"path": "f.rs", "symbol": "go", "newText": "    /// Adds three.\n    fn go(&self) -> u8 { 3 }\n"}), &ctx).await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(
            read().contains("impl A {\n    /// Adds three.\n    fn go(&self) -> u8 { 3 }\n}\n")
                && !read().contains("Adds one"),
            "{}",
            read()
        );
        let unknown = run(
            &EditTool,
            json!({"path": "f.rs", "symbol": "nope", "newText": "x"}),
            &ctx,
        )
        .await;
        assert!(unknown.is_error && unknown.text_content().contains("no symbol 'nope'"));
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
