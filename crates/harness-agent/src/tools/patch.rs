//! `apply_patch`: add, update, move and delete several files in one call,
//! using the patch format Codex-style models are trained on:
//!
//! ```text
//! *** Begin Patch
//! *** Add File: src/new.rs
//! +fn new() {}
//! *** Update File: src/lib.rs
//! *** Move to: src/core.rs
//! @@ fn add(a: i32, b: i32) -> i32 {
//! -    a - b
//! +    a + b
//! *** Delete File: src/old.rs
//! *** End Patch
//! ```
//!
//! In an update, each `@@` hunk lists context lines (leading space),
//! removed lines (`-`) and added lines (`+`). Text after `@@` names a line
//! to find first, which narrows the search. Hunks apply in order, each
//! matching at the first place after the previous hunk; a match that
//! ignores trailing whitespace, then surrounding whitespace, is tried when
//! an exact match fails. `*** End of File` after a hunk anchors it to the
//! end of the file.
//!
//! The patch is all or nothing: every file is checked and every new
//! content computed before anything is written, and files already written
//! are restored if a later write fails. Updated and deleted files must have
//! been read first and be unchanged since (same rule as `edit`). Every path
//! the patch touches, including move targets, is reported to the
//! permission gate through `target_paths`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::write::{MAX_WRITE_BYTES, atomic_write, check_fresh};
use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, require_str};
use crate::abort::AbortSignal;
use crate::diff::unified;
use crate::provider::BoxFuture;

pub struct ApplyPatchTool;

#[derive(Debug, Clone, PartialEq)]
struct Hunk {
    header: Option<String>,
    old: Vec<String>,
    new: Vec<String>,
    eof: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum FileOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
}

impl FileOp {
    fn paths(&self) -> Vec<&str> {
        match self {
            Self::Add { path, .. } | Self::Delete { path } => vec![path],
            Self::Update { path, move_to, .. } => {
                let mut v = vec![path.as_str()];
                v.extend(move_to.as_deref());
                v
            }
        }
    }
}

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const ADD: &str = "*** Add File: ";
const DELETE: &str = "*** Delete File: ";
const UPDATE: &str = "*** Update File: ";
const MOVE: &str = "*** Move to: ";
const EOF_MARK: &str = "*** End of File";

fn parse(text: &str) -> Result<Vec<FileOp>, String> {
    let lines: Vec<&str> = text
        .trim()
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if lines.first().map(|l| l.trim()) != Some(BEGIN) {
        return Err(format!("the patch must start with '{BEGIN}'"));
    }
    if lines.last().map(|l| l.trim()) != Some(END) {
        return Err(format!("the patch must end with '{END}'"));
    }
    let body = &lines[1..lines.len() - 1];
    let mut ops = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let line = body[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some(p) = line.strip_prefix(ADD) {
            i += 1;
            let mut content = String::new();
            while i < body.len() && !body[i].starts_with("*** ") {
                let Some(added) = body[i].strip_prefix('+') else {
                    return Err(format!(
                        "line {}: every line of an added file must start with '+'",
                        i + 2
                    ));
                };
                content.push_str(added);
                content.push('\n');
                i += 1;
            }
            ops.push(FileOp::Add {
                path: clean_path(p)?,
                content,
            });
        } else if let Some(p) = line.strip_prefix(DELETE) {
            ops.push(FileOp::Delete {
                path: clean_path(p)?,
            });
            i += 1;
        } else if let Some(p) = line.strip_prefix(UPDATE) {
            let path = clean_path(p)?;
            i += 1;
            let mut move_to = None;
            if let Some(m) = body.get(i).and_then(|l| l.strip_prefix(MOVE)) {
                move_to = Some(clean_path(m)?);
                i += 1;
            }
            let mut hunks: Vec<Hunk> = Vec::new();
            while i < body.len() && !is_file_header(body[i]) {
                let l = body[i];
                if l == EOF_MARK {
                    match hunks.last_mut() {
                        Some(h) => h.eof = true,
                        None => {
                            return Err(format!("line {}: '{EOF_MARK}' before any hunk", i + 2));
                        }
                    }
                    i += 1;
                    continue;
                }
                if let Some(h) = l.strip_prefix("@@") {
                    let h = h.trim();
                    hunks.push(Hunk {
                        header: (!h.is_empty()).then(|| h.to_string()),
                        old: Vec::new(),
                        new: Vec::new(),
                        eof: false,
                    });
                    i += 1;
                    continue;
                }
                if hunks.is_empty() {
                    // Codex allows the first hunk without an `@@` line.
                    hunks.push(Hunk {
                        header: None,
                        old: Vec::new(),
                        new: Vec::new(),
                        eof: false,
                    });
                }
                let h = hunks.last_mut().expect("a hunk was just pushed");
                match l.chars().next() {
                    Some(' ') => {
                        h.old.push(l[1..].to_string());
                        h.new.push(l[1..].to_string());
                    }
                    Some('-') => h.old.push(l[1..].to_string()),
                    Some('+') => h.new.push(l[1..].to_string()),
                    // A blank line inside a hunk is an empty context line.
                    None => {
                        h.old.push(String::new());
                        h.new.push(String::new());
                    }
                    Some(_) => {
                        return Err(format!(
                            "line {}: hunk lines must start with ' ', '-' or '+' (got {:?})",
                            i + 2,
                            l.chars().take(40).collect::<String>()
                        ));
                    }
                }
                i += 1;
            }
            hunks.retain(|h| !(h.old.is_empty() && h.new.is_empty()));
            if hunks.is_empty() && move_to.is_none() {
                return Err(format!("'{UPDATE}{path}' has no changes"));
            }
            ops.push(FileOp::Update {
                path,
                move_to,
                hunks,
            });
        } else {
            return Err(format!(
                "line {}: expected '{ADD}', '{UPDATE}' or '{DELETE}', got {:?}",
                i + 2,
                line.chars().take(60).collect::<String>()
            ));
        }
    }
    if ops.is_empty() {
        return Err("the patch has no file operations".into());
    }
    Ok(ops)
}

fn is_file_header(l: &str) -> bool {
    l.starts_with(ADD) || l.starts_with(DELETE) || l.starts_with(UPDATE)
}

fn clean_path(p: &str) -> Result<String, String> {
    let p = p.trim();
    if p.is_empty() {
        return Err("empty file path in patch".into());
    }
    Ok(p.to_string())
}

/// Finds `needle` in `hay` at or after `from`: exact, then ignoring
/// trailing whitespace, then ignoring surrounding whitespace.
fn seek(hay: &[String], needle: &[String], from: usize, eof: bool) -> Option<(usize, bool)> {
    if needle.is_empty() {
        return Some((if eof { hay.len() } else { from }, false));
    }
    if needle.len() > hay.len() {
        return None;
    }
    let last = hay.len() - needle.len();
    let candidates: Vec<usize> = if eof {
        std::iter::once(last).chain(from..=last).collect()
    } else {
        (from..=last).collect()
    };
    let passes: [fn(&str) -> &str; 3] = [|s| s, str::trim_end, str::trim];
    for (n, norm) in passes.iter().enumerate() {
        for &start in &candidates {
            if start < from {
                continue;
            }
            if needle
                .iter()
                .enumerate()
                .all(|(k, l)| norm(&hay[start + k]) == norm(l))
            {
                return Some((start, n > 0));
            }
        }
    }
    None
}

/// Applies hunks to `content`. Returns the new content and how many hunks
/// needed a whitespace-tolerant match.
fn apply_hunks(content: &str, hunks: &[Hunk], shown: &str) -> Result<(String, usize), String> {
    let crlf = content.contains("\r\n");
    let mut lines: Vec<String> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    if content.is_empty() {
        lines.clear();
    }
    let mut replacements: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut cursor = 0;
    let mut fuzzy = 0;
    for (n, h) in hunks.iter().enumerate() {
        let label = format!("{shown}, hunk {}", n + 1);
        let mut anchor = None;
        if let Some(header) = &h.header {
            let want = header.trim();
            match (cursor..lines.len()).find(|&k| lines[k].trim() == want) {
                // Search from the anchor line itself: models often repeat it
                // as the first context line.
                Some(k) => {
                    anchor = Some(k);
                    cursor = k;
                }
                None => {
                    return Err(format!(
                        "{label}: the line after @@ ({want:?}) was not found. Read the file again and copy it exactly."
                    ));
                }
            }
        }
        let (start, was_fuzzy) = match (h.old.is_empty(), anchor) {
            // Pure insertion: right after the anchor, or at the end of the file.
            (true, Some(k)) if !h.eof => (k + 1, false),
            (true, None) => (lines.len(), false),
            _ => seek(&lines, &h.old, cursor, h.eof).ok_or_else(|| {
                let first = h.old.iter().find(|l| !l.trim().is_empty()).map(|l| l.trim());
                let near = first
                    .and_then(|f| lines.iter().position(|l| l.trim() == f))
                    .map(|k| format!(" Its first line appears at line {}.", k + 1))
                    .unwrap_or_default();
                format!(
                    "{label}: the context and '-' lines were not found after line {cursor}.{near} Read the file again and copy them exactly."
                )
            })?,
        };
        if was_fuzzy {
            fuzzy += 1;
        }
        replacements.push((start, h.old.len(), h.new.clone()));
        cursor = start + h.old.len();
    }
    for (start, len, new) in replacements.into_iter().rev() {
        lines.splice(start..start + len, new);
    }
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut out = lines.join(eol);
    if !lines.is_empty() {
        out.push_str(eol);
    }
    Ok((out, fuzzy))
}

/// One file change, fully computed before anything is written.
#[derive(Debug)]
struct Planned {
    /// Where the old content was (None for a new file).
    from: Option<PathBuf>,
    /// Where the new content goes (None for a delete).
    to: Option<PathBuf>,
    old: String,
    new: String,
    op: &'static str,
    shown: String,
}

fn plan(ops: &[FileOp], ctx: &ToolContext) -> Result<(Vec<Planned>, usize), String> {
    let mut seen = HashSet::new();
    for op in ops {
        for p in op.paths() {
            if !seen.insert(ctx.resolve(p)) {
                return Err(format!(
                    "{p} appears more than once in the patch; combine its changes"
                ));
            }
        }
    }
    let read_existing = |path: &Path, shown: &str| -> Result<String, String> {
        if path.is_dir() {
            return Err(format!("{shown} is a directory"));
        }
        let text = std::fs::read_to_string(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{shown} does not exist"),
            _ => format!("cannot read {shown}: {e}"),
        })?;
        check_fresh(ctx, path, shown)?;
        Ok(text)
    };
    let mut out = Vec::new();
    let mut fuzzy = 0;
    for op in ops {
        match op {
            FileOp::Add { path, content } => {
                let to = ctx.resolve(path);
                let shown = ctx.display(&to);
                if to.exists() {
                    return Err(format!(
                        "{shown} already exists; use '{UPDATE}{path}' to change it"
                    ));
                }
                out.push(Planned {
                    from: None,
                    to: Some(to),
                    old: String::new(),
                    new: content.clone(),
                    op: "add",
                    shown,
                });
            }
            FileOp::Delete { path } => {
                let from = ctx.resolve(path);
                let shown = ctx.display(&from);
                let old = read_existing(&from, &shown)?;
                out.push(Planned {
                    from: Some(from),
                    to: None,
                    old,
                    new: String::new(),
                    op: "delete",
                    shown,
                });
            }
            FileOp::Update {
                path,
                move_to,
                hunks,
            } => {
                let from = ctx.resolve(path);
                let mut shown = ctx.display(&from);
                let old = read_existing(&from, &shown)?;
                let (new, f) = apply_hunks(&old, hunks, &shown)?;
                fuzzy += f;
                let to = match move_to {
                    Some(m) => {
                        let to = ctx.resolve(m);
                        let to_shown = ctx.display(&to);
                        if to.exists() {
                            return Err(format!(
                                "cannot move {shown} to {to_shown}: it already exists"
                            ));
                        }
                        shown = format!("{shown} → {to_shown}");
                        to
                    }
                    None => from.clone(),
                };
                out.push(Planned {
                    from: Some(from),
                    to: Some(to),
                    old,
                    new,
                    op: if move_to.is_some() { "move" } else { "update" },
                    shown,
                });
            }
        }
    }
    Ok((out, fuzzy))
}

/// Writes every planned change; on failure restores what was already done.
fn commit(planned: &[Planned]) -> Result<(), String> {
    // (path, content before the patch: None if it did not exist)
    let mut undo: Vec<(PathBuf, Option<String>)> = Vec::new();
    let mut step = |p: &Planned| -> std::io::Result<()> {
        if let Some(to) = &p.to {
            let existed = (p.from.as_ref() == Some(to)).then(|| p.old.clone());
            atomic_write(to, &p.new)?;
            undo.push((to.clone(), existed));
        }
        if let Some(from) = &p.from
            && p.to.as_ref() != Some(from)
        {
            std::fs::remove_file(from)?;
            undo.push((from.clone(), Some(p.old.clone())));
        }
        Ok(())
    };
    for p in planned {
        if let Err(e) = step(p) {
            for (path, before) in undo.iter().rev() {
                let _ = match before {
                    Some(text) => atomic_write(path, text),
                    None => std::fs::remove_file(path),
                };
            }
            return Err(format!(
                "writing {} failed ({e}); every file was restored to its state before the patch",
                p.shown
            ));
        }
    }
    Ok(())
}

fn patch_arg(args: &Value) -> Result<&str, String> {
    require_str(args, "patch").or_else(|_| require_str(args, "input"))
}

/// Paths an `apply_patch` call touches, as written in the patch (for
/// compaction's file tracking). Empty when the patch does not parse.
pub fn patch_paths(args: &Value) -> Vec<String> {
    patch_arg(args)
        .ok()
        .and_then(|t| parse(t).ok())
        .map(|ops| {
            ops.iter()
                .flat_map(FileOp::paths)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

impl Tool for ApplyPatchTool {
    fn name(&self) -> &'static str {
        "apply_patch"
    }

    fn description(&self) -> String {
        format!(
            "Change several files in one step: add, update, move or delete files with a patch. All changes apply or none do. \
             Updated and deleted files must be read first. Format:\n{BEGIN}\n{ADD}path/new.txt\n+line of the new file\n\
             {UPDATE}path/existing.rs\n{MOVE}path/renamed.rs   (optional)\n@@ a line just above the change (optional, narrows the search)\n \
             context line (leading space)\n-removed line\n+added line\n{DELETE}path/old.txt\n{END}\n\
             Give about three context lines around each change, copied exactly. Use edit for a single small change."
        )
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {"type": "string", "description": format!("The full patch, from '{BEGIN}' to '{END}'")}
            },
            "required": ["patch"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Edit
    }

    fn summary(&self, args: &Value) -> String {
        match patch_arg(args).ok().map(parse) {
            Some(Ok(ops)) => {
                let paths: Vec<&str> = ops.iter().flat_map(FileOp::paths).collect();
                if paths.len() <= 3 {
                    paths.join(", ")
                } else {
                    format!("{}, … ({} files)", paths[..2].join(", "), paths.len())
                }
            }
            _ => "patch".into(),
        }
    }

    fn target_paths(&self, args: &Value, ctx: &ToolContext) -> Option<Vec<PathBuf>> {
        // An unparseable patch touches nothing; execute reports the error.
        let ops = patch_arg(args).ok().map(parse)?.ok()?;
        Some(
            ops.iter()
                .flat_map(FileOp::paths)
                .map(|p| ctx.resolve(p))
                .collect(),
        )
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let ops = parse(patch_arg(args).ok()?).ok()?;
        let (planned, _) = plan(&ops, ctx).ok()?;
        let diff: String = planned
            .iter()
            .map(|p| unified(&p.old, &p.new, &p.shown, 3).0)
            .collect();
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
            let text = match patch_arg(&args) {
                Ok(t) => t,
                Err(_) => return ToolOutput::error("missing required string argument 'patch'"),
            };
            if text.len() > MAX_WRITE_BYTES {
                return ToolOutput::error("patch exceeds 10 MB");
            }
            let ops = match parse(text) {
                Ok(o) => o,
                Err(e) => {
                    return ToolOutput::error(format!("Invalid patch, nothing changed: {e}."));
                }
            };
            let (planned, fuzzy) = match plan(&ops, ctx) {
                Ok(p) => p,
                Err(e) => {
                    return ToolOutput::error(format!("Patch not applied, nothing changed: {e}."));
                }
            };
            if let Err(e) = commit(&planned) {
                return ToolOutput::error(format!("Patch not applied: {e}."));
            }
            let mut files = Vec::new();
            let mut combined = String::new();
            let (mut added, mut removed) = (0, 0);
            let mut lines = Vec::new();
            for p in &planned {
                if let Some(to) = &p.to
                    && let Ok(meta) = std::fs::metadata(to)
                {
                    ctx.mark_read(to, &meta);
                }
                let (diff, st) = unified(&p.old, &p.new, &p.shown, 3);
                added += st.added;
                removed += st.removed;
                combined.push_str(&diff);
                lines.push(format!(
                    "  {} {} (+{} -{})",
                    p.op, p.shown, st.added, st.removed
                ));
                files.push(
                    json!({"path": p.shown, "op": p.op, "added": st.added, "removed": st.removed}),
                );
            }
            let mut msg = format!(
                "Applied patch to {} file{}:\n{}",
                planned.len(),
                if planned.len() == 1 { "" } else { "s" },
                lines.join("\n")
            );
            if fuzzy > 0 {
                msg.push_str(&format!(
                    "\nNote: {fuzzy} hunk(s) matched only after ignoring whitespace; check indentation."
                ));
            }
            ToolOutput::text(msg).with_details(json!({
                "files": files, "diff": ctx.redactor.redact(&combined), "added": added, "removed": removed,
                "created": planned.iter().all(|p| p.op == "add"),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{CallFacts, Decision, Gate, Mode, RoleProfile};
    use crate::tools::read::ReadTool;
    use crate::tools::testutil::{TempWs, run};

    async fn read(ctx: &ToolContext, path: &str) {
        let out = run(&ReadTool, json!({"path": path}), ctx).await;
        assert!(!out.is_error, "{}", out.text_content());
    }

    fn patch(body: &str) -> Value {
        json!({"patch": format!("{BEGIN}\n{body}\n{END}")})
    }

    #[tokio::test]
    async fn adds_updates_moves_and_deletes_in_one_call() {
        let ws = TempWs::new("patch");
        ws.write(
            "src/lib.rs",
            "fn a() {}\n\nfn add(x: i32, y: i32) -> i32 {\n    x - y\n}\n\nfn b() {}\n",
        );
        ws.write("src/old.rs", "old\n");
        ws.write("src/mv.rs", "keep\nchange me\n");
        let ctx = ws.ctx();
        for p in ["src/lib.rs", "src/old.rs", "src/mv.rs"] {
            read(&ctx, p).await;
        }
        let out = run(
            &ApplyPatchTool,
            patch(
                "*** Add File: src/new.rs\n+pub fn new() {}\n+\n*** Update File: src/lib.rs\n@@ fn add(x: i32, y: i32) -> i32 {\n-    x - y\n+    x + y\n }\n*** Update File: src/mv.rs\n*** Move to: src/moved.rs\n@@\n keep\n-change me\n+changed\n*** Delete File: src/old.rs",
            ),
            &ctx,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        let r = |p: &str| std::fs::read_to_string(ws.root.join(p)).unwrap();
        assert_eq!(r("src/new.rs"), "pub fn new() {}\n\n");
        assert_eq!(
            r("src/lib.rs"),
            "fn a() {}\n\nfn add(x: i32, y: i32) -> i32 {\n    x + y\n}\n\nfn b() {}\n"
        );
        assert_eq!(r("src/moved.rs"), "keep\nchanged\n");
        assert!(!ws.root.join("src/mv.rs").exists());
        assert!(!ws.root.join("src/old.rs").exists());
        let text = out.text_content();
        assert!(text.contains("Applied patch to 4 files"), "{text}");
        assert!(text.contains("move src/mv.rs → src/moved.rs"), "{text}");
        let d = out.details.unwrap();
        assert_eq!(d["files"].as_array().unwrap().len(), 4);
        assert!(d["diff"].as_str().unwrap().contains("+    x + y"));
        // Written files count as read, so a follow-up patch works.
        let again = run(
            &ApplyPatchTool,
            patch("*** Update File: src/lib.rs\n@@\n-fn b() {}\n+fn b() { a() }"),
            &ctx,
        )
        .await;
        assert!(!again.is_error, "{}", again.text_content());
    }

    #[tokio::test]
    async fn any_failure_leaves_every_file_unchanged() {
        let ws = TempWs::new("patch-atomic");
        ws.write("a.txt", "one\ntwo\n");
        ws.write("b.txt", "three\n");
        let ctx = ws.ctx();
        read(&ctx, "a.txt").await;
        read(&ctx, "b.txt").await;
        let cases = [
            // Second hunk does not match.
            "*** Update File: a.txt\n-one\n+ONE\n*** Update File: b.txt\n-four\n+FOUR",
            // Add over an existing file.
            "*** Update File: a.txt\n-one\n+ONE\n*** Add File: b.txt\n+x",
            // Same file twice.
            "*** Update File: a.txt\n-one\n+ONE\n*** Delete File: a.txt",
            // Delete of a file never read.
            "*** Update File: a.txt\n-one\n+ONE\n*** Delete File: c.txt",
        ];
        ws.write("c.txt", "unread\n");
        for body in cases {
            let out = run(&ApplyPatchTool, patch(body), &ctx).await;
            assert!(out.is_error, "{body}");
            assert!(
                out.text_content().contains("nothing changed"),
                "{}",
                out.text_content()
            );
            assert_eq!(
                std::fs::read_to_string(ws.root.join("a.txt")).unwrap(),
                "one\ntwo\n"
            );
            assert_eq!(
                std::fs::read_to_string(ws.root.join("b.txt")).unwrap(),
                "three\n"
            );
            assert!(ws.root.join("c.txt").exists());
        }
        // A write failure after earlier writes rolls them back.
        let planned = vec![
            Planned {
                from: Some(ws.root.join("a.txt")),
                to: Some(ws.root.join("a.txt")),
                old: "one\ntwo\n".into(),
                new: "changed\n".into(),
                op: "update",
                shown: "a.txt".into(),
            },
            Planned {
                from: None,
                to: Some(ws.root.join("new.txt")),
                old: String::new(),
                new: "n\n".into(),
                op: "add",
                shown: "new.txt".into(),
            },
            Planned {
                from: Some(ws.root.join("b.txt")),
                to: Some(ws.root.join("b.txt").join("not-a-dir")),
                old: "three\n".into(),
                new: "x".into(),
                op: "move",
                shown: "b.txt".into(),
            },
        ];
        let err = commit(&planned).unwrap_err();
        assert!(err.contains("restored"), "{err}");
        assert_eq!(
            std::fs::read_to_string(ws.root.join("a.txt")).unwrap(),
            "one\ntwo\n"
        );
        assert!(!ws.root.join("new.txt").exists());
        assert_eq!(
            std::fs::read_to_string(ws.root.join("b.txt")).unwrap(),
            "three\n"
        );
    }

    #[tokio::test]
    async fn matching_rules_whitespace_crlf_eof_and_stale_reads() {
        let ws = TempWs::new("patch-match");
        ws.write(
            "w.rs",
            "fn x() {\n    let a = 1;   \n}\nfn y() {\n    let a = 1;\n}\n",
        );
        ws.write("crlf.txt", "a\r\nb\r\nc\r\n");
        ws.write("tail.txt", "x\nend\nx\nend\n");
        let ctx = ws.ctx();
        for p in ["w.rs", "crlf.txt", "tail.txt"] {
            read(&ctx, p).await;
        }
        // The @@ header picks the second `let a = 1;`.
        let out = run(
            &ApplyPatchTool,
            patch("*** Update File: w.rs\n@@ fn y() {\n-    let a = 1;\n+    let a = 2;"),
            &ctx,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        assert_eq!(
            std::fs::read_to_string(ws.root.join("w.rs")).unwrap(),
            "fn x() {\n    let a = 1;   \n}\nfn y() {\n    let a = 2;\n}\n"
        );
        // Trailing whitespace in the file is tolerated and reported.
        let out = run(
            &ApplyPatchTool,
            patch("*** Update File: w.rs\n fn x() {\n-    let a = 1;\n+    let a = 0;"),
            &ctx,
        )
        .await;
        assert!(
            out.text_content().contains("ignoring whitespace"),
            "{}",
            out.text_content()
        );
        // CRLF files keep CRLF.
        let out = run(
            &ApplyPatchTool,
            patch("*** Update File: crlf.txt\n a\n-b\n+B"),
            &ctx,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        assert_eq!(
            std::fs::read_to_string(ws.root.join("crlf.txt")).unwrap(),
            "a\r\nB\r\nc\r\n"
        );
        // End of File anchors to the last occurrence.
        let out = run(
            &ApplyPatchTool,
            patch("*** Update File: tail.txt\n x\n-end\n+END\n*** End of File"),
            &ctx,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        assert_eq!(
            std::fs::read_to_string(ws.root.join("tail.txt")).unwrap(),
            "x\nend\nx\nEND\n"
        );
        // A file changed on disk after it was read is refused.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(ws.root.join("tail.txt"), "someone else\n").unwrap();
        let out = run(
            &ApplyPatchTool,
            patch("*** Update File: tail.txt\n-someone else\n+me"),
            &ctx,
        )
        .await;
        assert!(
            out.text_content().contains("changed on disk"),
            "{}",
            out.text_content()
        );
        // Not found reports where the first line is.
        let out = run(
            &ApplyPatchTool,
            patch("*** Update File: w.rs\n fn y() {\n-    let b = 9;\n+x"),
            &ctx,
        )
        .await;
        assert!(
            out.text_content().contains("were not found"),
            "{}",
            out.text_content()
        );
    }

    #[test]
    fn parse_errors_are_specific() {
        for (body, want) in [
            ("no markers", "must start with"),
            (&format!("{BEGIN}\n*** Add File: a\n+x"), "must end with"),
            (&format!("{BEGIN}\n{END}"), "no file operations"),
            (
                &format!("{BEGIN}\n*** Add File: a\nx\n{END}"),
                "must start with '+'",
            ),
            (
                &format!("{BEGIN}\n*** Update File: a\n{END}"),
                "has no changes",
            ),
            (
                &format!("{BEGIN}\n*** Update File: a\n@@\n*x\n{END}"),
                "must start with ' ', '-' or '+'",
            ),
            (&format!("{BEGIN}\n*** Rename File: a\n{END}"), "expected"),
            (
                &format!("{BEGIN}\n*** Add File:  \n+x\n{END}"),
                "empty file path",
            ),
        ] {
            let e = parse(body).unwrap_err();
            assert!(e.contains(want), "{body:?}: {e}");
        }
    }

    #[test]
    fn gate_checks_every_path_including_move_targets() {
        let ws = TempWs::new("patch-gate");
        let ctx = ws.ctx();
        let facts = |body: &str| CallFacts::from_call(&ApplyPatchTool, &patch(body), &ctx);
        let f = facts(
            "*** Update File: server/a.rs\n*** Move to: web/a.rs\n@@\n-x\n+y\n*** Add File: tests/t.rs\n+t",
        );
        assert_eq!(
            f.paths,
            vec![
                ws.root.join("server/a.rs"),
                ws.root.join("web/a.rs"),
                ws.root.join("tests/t.rs")
            ]
        );
        let be = Gate::new(Mode::Yolo, &ws.root).with_role(RoleProfile::builtin("back-end"));
        let Decision::Deny { reason } = be.check(&f) else {
            panic!("a back-end patch that moves into web/ must be denied");
        };
        assert!(reason.contains("back-end may only write"), "{reason}");
        let ok = facts("*** Add File: server/new.rs\n+x\n*** Add File: migrations/1.sql\n+y");
        assert_eq!(be.check(&ok), Decision::Allow);
        let git = facts("*** Add File: src/a.rs\n+x\n*** Add File: .git/hooks/pre-commit\n+evil");
        let Decision::Deny { reason } = Gate::new(Mode::Yolo, &ws.root).check(&git) else {
            panic!("protected paths inside a patch must be denied");
        };
        assert!(reason.contains(".git/"), "{reason}");
        let outside = facts("*** Add File: ../escape.txt\n+x");
        assert!(matches!(
            Gate::new(Mode::AutoEdit, &ws.root).check(&outside),
            Decision::Ask { .. }
        ));
        assert!(matches!(
            Gate::new(Mode::Plan, &ws.root).check(&facts("*** Delete File: a.txt")),
            Decision::Deny { .. }
        ));
    }
}
