//! Patch intelligence around every file change:
//!
//! - **Journal**: the content of each file before the agent changed it,
//!   per tool call, so changes can be rolled back (`undo` tool, `/undo`).
//!   Undo refuses when the file changed since (someone else edited it),
//!   unless forced.
//! - **Formatting preservation**: compares old and new content and reports
//!   changed line endings, a lost final newline, switched indentation
//!   (tabs/spaces), and lines changed only in whitespace.
//! - **Minimal patches**: reports changes much larger than their content
//!   difference (a whole file rewritten to change a few lines).
//! - **Symbol scope**: the byte range of a symbol, so `edit` can match
//!   text only inside one function or replace the function whole.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::diff::{Op, diff_lines};

const JOURNAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

#[derive(Debug, Clone)]
pub struct FileChange {
    pub path: PathBuf,
    /// Content before the change (`None`: the file did not exist).
    pub before: Option<String>,
    /// Hash of the content right after the change (`None`: deleted).
    pub after: Option<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub struct JournalEntry {
    pub id: u64,
    pub tool: String,
    pub summary: String,
    pub changes: Vec<FileChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UndoResult {
    pub id: u64,
    pub summary: String,
    pub restored: Vec<String>,
    pub deleted: Vec<String>,
    /// Files changed since; left alone unless forced.
    pub conflicts: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Journal {
    entries: VecDeque<JournalEntry>,
    bytes: usize,
    next: u64,
}

/// Snapshot of files before a change.
pub fn snapshot(paths: &[PathBuf]) -> Vec<(PathBuf, Option<String>)> {
    paths
        .iter()
        .filter(|p| std::fs::metadata(p).map_or(true, |m| m.is_file() && m.len() <= MAX_FILE_BYTES))
        .map(|p| {
            (
                p.clone(),
                std::fs::read(p)
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned()),
            )
        })
        .collect()
}

fn current(p: &Path) -> Option<String> {
    std::fs::read(p)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

impl Journal {
    /// Records a finished change from the snapshot taken before it.
    /// Files whose content did not change are left out. Returns the entry id.
    pub fn record(
        &mut self,
        tool: &str,
        summary: &str,
        before: Vec<(PathBuf, Option<String>)>,
    ) -> Option<u64> {
        let changes: Vec<FileChange> = before
            .into_iter()
            .filter_map(|(path, before)| {
                let now = current(&path);
                (now != before).then(|| FileChange {
                    after: now.as_deref().map(digest),
                    path,
                    before,
                })
            })
            .collect();
        if changes.is_empty() {
            return None;
        }
        self.next += 1;
        self.bytes += changes
            .iter()
            .map(|c| c.before.as_ref().map_or(0, String::len))
            .sum::<usize>();
        self.entries.push_back(JournalEntry {
            id: self.next,
            tool: tool.into(),
            summary: summary.into(),
            changes,
        });
        while self.bytes > JOURNAL_BYTES
            && let Some(old) = self.entries.pop_front()
        {
            self.bytes -= old
                .changes
                .iter()
                .map(|c| c.before.as_ref().map_or(0, String::len))
                .sum::<usize>();
        }
        Some(self.next)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Newest first: (id, tool, summary, files).
    pub fn list(&self, cwd: &Path) -> Vec<(u64, String, String, Vec<String>)> {
        self.entries
            .iter()
            .rev()
            .map(|e| {
                (
                    e.id,
                    e.tool.clone(),
                    e.summary.clone(),
                    e.changes.iter().map(|c| display(cwd, &c.path)).collect(),
                )
            })
            .collect()
    }

    /// The newest entry: (id, tool, summary).
    pub fn last(&self) -> Option<(u64, &str, &str)> {
        self.entries
            .back()
            .map(|e| (e.id, e.tool.as_str(), e.summary.as_str()))
    }

    /// Files the newest `n` entries touched (for the permission gate).
    pub fn paths_of_last(&self, n: usize) -> Vec<PathBuf> {
        self.entries
            .iter()
            .rev()
            .take(n)
            .flat_map(|e| e.changes.iter().map(|c| c.path.clone()))
            .collect()
    }

    /// Reverts the newest entry. With `force`, files changed since are
    /// reverted too.
    pub fn undo(&mut self, cwd: &Path, force: bool) -> Result<UndoResult, String> {
        let e = self.entries.back().ok_or("nothing to undo")?.clone();
        let mut conflicts = Vec::new();
        for c in &e.changes {
            if current(&c.path).as_deref().map(digest) != c.after {
                conflicts.push(display(cwd, &c.path));
            }
        }
        if !conflicts.is_empty() && !force {
            return Ok(UndoResult {
                id: e.id,
                summary: e.summary,
                restored: Vec::new(),
                deleted: Vec::new(),
                conflicts,
            });
        }
        let (mut restored, mut deleted) = (Vec::new(), Vec::new());
        for c in &e.changes {
            match &c.before {
                Some(text) => {
                    crate::tools::write::atomic_write(&c.path, text)
                        .map_err(|err| format!("cannot restore {}: {err}", c.path.display()))?;
                    restored.push(display(cwd, &c.path));
                }
                None => {
                    let _ = std::fs::remove_file(&c.path);
                    deleted.push(display(cwd, &c.path));
                }
            }
        }
        self.entries.pop_back();
        self.bytes = self.bytes.saturating_sub(
            e.changes
                .iter()
                .map(|c| c.before.as_ref().map_or(0, String::len))
                .sum::<usize>(),
        );
        Ok(UndoResult {
            id: e.id,
            summary: e.summary,
            restored,
            deleted,
            conflicts: if force { conflicts } else { Vec::new() },
        })
    }
}

fn display(cwd: &Path, p: &Path) -> String {
    p.strip_prefix(cwd).map_or_else(
        |_| p.display().to_string(),
        |r| r.to_string_lossy().replace('\\', "/"),
    )
}

fn indent_kind(line: &str) -> Option<char> {
    match line.chars().next() {
        Some('\t') => Some('\t'),
        Some(' ') if line.starts_with("  ") => Some(' '),
        _ => None,
    }
}

/// Notes about formatting and patch size for one changed file.
pub fn formatting_notes(old: &str, new: &str) -> Vec<String> {
    let mut notes = Vec::new();
    if old.is_empty() {
        return notes;
    }
    let crlf_old = old.contains("\r\n");
    let crlf_new = new.contains("\r\n");
    let lf_only_new = new.contains('\n') && !crlf_new;
    if crlf_old && lf_only_new {
        notes.push("line endings changed from CRLF to LF; keep the file's CRLF style".into());
    } else if !crlf_old && old.contains('\n') && crlf_new {
        notes.push("CRLF line endings were introduced into an LF file".into());
    }
    if old.ends_with('\n') && !new.ends_with('\n') && !new.is_empty() {
        notes.push("the final newline was removed".into());
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let count = |ls: &[&str], k: char| ls.iter().filter(|l| indent_kind(l) == Some(k)).count();
    let (tabs_a, spaces_a) = (count(&a, '\t'), count(&a, ' '));
    let ops = diff_lines(&a, &b);
    let inserted: Vec<&str> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Insert(j) => Some(b[*j]),
            _ => None,
        })
        .collect();
    let deleted: Vec<&str> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Delete(i) => Some(a[*i]),
            _ => None,
        })
        .collect();
    let (tabs_ins, spaces_ins) = (count(&inserted, '\t'), count(&inserted, ' '));
    if tabs_a > 3 * spaces_a.max(1) && spaces_ins > 2 && spaces_ins > tabs_ins {
        notes.push(format!(
            "{spaces_ins} new line(s) are indented with spaces in a file indented with tabs"
        ));
    } else if spaces_a > 3 * tabs_a.max(1) && tabs_ins > 2 && tabs_ins > spaces_ins {
        notes.push(format!(
            "{tabs_ins} new line(s) are indented with tabs in a file indented with spaces"
        ));
    }
    // Lines whose only change is whitespace.
    let norm = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut del_norm: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for d in &deleted {
        *del_norm.entry(norm(d)).or_default() += 1;
    }
    let ws_only = inserted
        .iter()
        .filter(|l| !l.trim().is_empty())
        .filter(|l| {
            let k = norm(l);
            match del_norm.get_mut(&k) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            }
        })
        .count();
    if ws_only >= 3 && ws_only * 2 >= inserted.len().max(1) {
        notes.push(format!("{ws_only} line(s) changed only in whitespace; revert reformatting that the task does not need"));
    }
    // Large rewrites for small content changes.
    let changed = inserted.len().max(deleted.len());
    let content_changed = changed - ws_only.min(changed);
    if a.len() >= 40 && changed * 10 >= a.len() * 6 && content_changed * 4 < changed {
        notes.push(format!(
            "{changed} of {} lines changed but only ~{content_changed} differ in content; prefer a minimal edit",
            a.len()
        ));
    }
    notes
}

/// Formatting and patch-size notes for every file in a snapshot that
/// existed before and still exists, as `path: note` lines.
pub fn review(cwd: &Path, before: &[(PathBuf, Option<String>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (path, old) in before {
        let (Some(old), Some(new)) = (old, current(path)) else {
            continue;
        };
        if *old == new {
            continue;
        }
        for n in formatting_notes(old, &new) {
            out.push(format!("{}: {n}", display(cwd, path)));
        }
    }
    out
}

/// Byte range (start, end) of lines `first..=last` (1-based) in `text`,
/// including the last line's newline.
pub fn line_span(text: &str, first: usize, last: usize) -> Option<(usize, usize)> {
    let mut starts = vec![0usize];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let start = *starts.get(first.checked_sub(1)?)?;
    let end = starts.get(last).copied().unwrap_or(text.len());
    (start <= end).then_some((start, end))
}

/// Where a symbol is in a file (1-based lines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSpan {
    /// First line, including doc comments and attributes directly above.
    pub first: usize,
    /// The definition line itself.
    pub def: usize,
    pub last: usize,
    pub kind: String,
}

/// The line range of `symbol` (name or `Type::method`) in `text`, found
/// by parsing the text itself (so it is current even if the index is not).
/// Several definitions with the same name are an error that names their lines.
pub fn symbol_lines(rel: &str, text: &str, symbol: &str) -> Result<SymbolSpan, String> {
    let lang = crate::repo::lang::Lang::from_path(rel);
    let ex = crate::repo::lang::extract(lang, text);
    let (container, name) = match symbol.rsplit_once("::").or_else(|| symbol.rsplit_once('.')) {
        Some((c, n)) if !c.is_empty() => (Some(c.rsplit("::").next().unwrap_or(c)), n),
        _ => (None, symbol),
    };
    let hits: Vec<&crate::repo::lang::RawSymbol> = ex
        .symbols
        .iter()
        .filter(|s| s.name == name && container.is_none_or(|c| s.container.as_deref() == Some(c)))
        .filter(|s| s.kind != crate::repo::lang::SymbolKind::Impl)
        .collect();
    match hits.as_slice() {
        [] => {
            let names: Vec<&str> = ex
                .symbols
                .iter()
                .filter(|s| s.kind.is_callable() || s.kind.is_container())
                .map(|s| s.name.as_str())
                .take(30)
                .collect();
            Err(format!(
                "no symbol '{symbol}' in {rel} (symbols: {})",
                names.join(", ")
            ))
        }
        [s] => {
            // Include doc comments and attributes directly above.
            let lines: Vec<&str> = text.lines().collect();
            let mut first = s.line;
            while first > 1 {
                let l = lines[first - 2].trim_start();
                if l.starts_with("///")
                    || l.starts_with("#[")
                    || l.starts_with('@')
                    || l.starts_with("/**")
                    || l.starts_with("* ")
                    || l == "*/"
                    || l.starts_with("//!")
                {
                    first -= 1;
                } else {
                    break;
                }
            }
            Ok(SymbolSpan {
                first,
                def: s.line,
                last: s.end_line.max(s.line),
                kind: s.kind.as_str().to_string(),
            })
        }
        many => Err(format!(
            "'{symbol}' is defined {} times in {rel} (lines {}); use Type::method or oldText to pick one",
            many.len(),
            many.iter()
                .map(|s| s.line.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_records_undoes_and_detects_conflicts() {
        let root = std::env::temp_dir().join(format!(
            "ohmyfave-journal-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let n = root.join("new.txt");
        std::fs::write(&a, "one\n").unwrap();
        let mut j = Journal::default();
        let snap = snapshot(&[a.clone(), n.clone()]);
        std::fs::write(&a, "two\n").unwrap();
        std::fs::write(&n, "created\n").unwrap();
        assert_eq!(j.record("apply_patch", "a.txt, new.txt", snap), Some(1));
        assert_eq!(
            j.record("edit", "noop", snapshot(std::slice::from_ref(&a))),
            None,
            "no content change, no entry"
        );
        let snap = snapshot(std::slice::from_ref(&a));
        std::fs::write(&a, "three\n").unwrap();
        j.record("edit", "a.txt", snap);
        // Someone else edits a.txt: undo refuses without force.
        std::fs::write(&a, "external\n").unwrap();
        let r = j.undo(&root, false).unwrap();
        assert_eq!(r.conflicts, ["a.txt"]);
        assert!(r.restored.is_empty());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
        let r = j.undo(&root, true).unwrap();
        assert_eq!(r.restored, ["a.txt"]);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "two\n");
        let r = j.undo(&root, false).unwrap();
        assert_eq!(
            (r.restored, r.deleted),
            (vec!["a.txt".to_string()], vec!["new.txt".to_string()])
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\n");
        assert!(!n.exists());
        assert!(j.undo(&root, false).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn formatting_and_minimal_patch_notes() {
        let old = "a\r\nb\r\n";
        assert!(
            formatting_notes(old, "a\nb\nc\n")
                .iter()
                .any(|n| n.contains("CRLF to LF"))
        );
        assert!(
            formatting_notes("a\nb\n", "a\nb")
                .iter()
                .any(|n| n.contains("final newline"))
        );
        let tabs: String = (0..10).map(|i| format!("\tline{i}\n")).collect();
        let mixed = format!("{tabs}    x1\n    x2\n    x3\n");
        assert!(
            formatting_notes(&tabs, &mixed)
                .iter()
                .any(|n| n.contains("indented with spaces in a file indented with tabs"))
        );
        let body: String = (0..50).map(|i| format!("fn f{i}() {{ x(); }}\n")).collect();
        let reformatted: String = (0..50)
            .map(|i| format!("fn f{i}() {{  x();  }}\n"))
            .collect();
        let notes = formatting_notes(&body, &reformatted);
        assert!(
            notes
                .iter()
                .any(|n| n.contains("changed only in whitespace")),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|n| n.contains("prefer a minimal edit")),
            "{notes:?}"
        );
        let small = body.replace("fn f3() { x(); }", "fn f3() { y(); }");
        assert!(
            formatting_notes(&body, &small).is_empty(),
            "a real one-line change is fine"
        );
    }

    #[test]
    fn symbol_ranges_include_docs_and_reject_ambiguity() {
        let src = "struct A;\nimpl A {\n    /// Docs.\n    #[inline]\n    fn go(&self) -> u8 {\n        1\n    }\n}\nimpl B {\n    fn go(&self) {}\n}\nfn solo() {\n    2;\n}\n";
        let solo = symbol_lines("x.rs", src, "solo").unwrap();
        assert_eq!(
            (solo.first, solo.def, solo.last, solo.kind.as_str()),
            (12, 12, 14, "function")
        );
        let go = symbol_lines("x.rs", src, "A::go").unwrap();
        assert_eq!(
            (go.first, go.def),
            (3, 5),
            "doc comment and attribute included"
        );
        assert!(
            symbol_lines("x.rs", src, "go")
                .unwrap_err()
                .contains("defined 2 times")
        );
        assert!(
            symbol_lines("x.rs", src, "nope")
                .unwrap_err()
                .contains("symbols: A")
        );
        let (s, e) = line_span(src, 12, 14).unwrap();
        assert_eq!(&src[s..e], "fn solo() {\n    2;\n}\n");
    }
}
