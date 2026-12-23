//! Notes the agent loop adds to tool results: instructions from nested
//! `AGENTS.md` / `CLAUDE.md` files the first time the agent touches a file
//! below them, and the impact of an edit (who imports the file, which tests
//! cover it, where changed symbols are used).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::graph::tests_for;
use super::{GUIDE_NAMES, RepoIndex};
use crate::diff::{Op, diff_lines};

const MAX_GUIDE_BYTES: usize = 8 * 1024;

/// Guides the model has in context: the ones loaded into the system prompt
/// (`base`) plus nested ones already added to tool results.
#[derive(Debug, Default, Clone)]
pub struct GuideTracker {
    base: HashSet<PathBuf>,
    seen: HashSet<PathBuf>,
}

impl GuideTracker {
    pub fn with_base(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let base: HashSet<PathBuf> = paths
            .into_iter()
            .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
            .collect();
        Self {
            seen: base.clone(),
            base,
        }
    }

    /// Forget nested guides (after compaction or a new conversation), so
    /// they are shown again on the next access.
    pub fn reset(&mut self) {
        self.seen = self.base.clone();
    }

    fn insert(&mut self, p: PathBuf) -> bool {
        self.seen.insert(p)
    }
}

/// Guides between `cwd` (exclusive) and the folder of each path that have
/// not been shown yet. Marks them as shown. Returns (relative path, text).
pub fn new_guides(
    cwd: &Path,
    paths: &[PathBuf],
    seen: &Mutex<GuideTracker>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(mut seen) = seen.lock() else {
        return out;
    };
    for p in paths {
        let Ok(rel) = p.strip_prefix(cwd) else {
            continue;
        };
        let mut dir = cwd.to_path_buf();
        let comps: Vec<_> = rel.components().collect();
        // Folders from the first level below cwd down to the file's folder
        // (or the folder itself, for directory arguments).
        let take = if p.is_dir() {
            comps.len()
        } else {
            comps.len().saturating_sub(1)
        };
        for c in comps.iter().take(take) {
            dir.push(c);
            for name in GUIDE_NAMES {
                let g = dir.join(name);
                if !g.is_file() {
                    continue;
                }
                let key = std::fs::canonicalize(&g).unwrap_or(g.clone());
                if seen.insert(key) {
                    let text = std::fs::read_to_string(&g).unwrap_or_default();
                    let text = if text.len() > MAX_GUIDE_BYTES {
                        let mut end = MAX_GUIDE_BYTES;
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        format!("{}\n[truncated]", &text[..end])
                    } else {
                        text
                    };
                    let shown = g
                        .strip_prefix(cwd)
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    out.push((shown, text));
                }
                // One guide per folder; AGENTS.md wins over CLAUDE.md.
                break;
            }
        }
    }
    out
}

pub fn render_guides(guides: &[(String, String)]) -> String {
    guides
        .iter()
        .map(|(path, text)| {
            let dir = path.rsplit_once('/').map_or(".", |(d, _)| d);
            format!(
                "<directory-instructions path=\"{path}\">\n{}\n</directory-instructions>\nThese instructions apply to files under {dir}/; follow them for this and later changes there.",
                text.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Lines (1-based, in `new`) that an edit added or changed.
pub fn changed_lines(old: &str, new: &str) -> Vec<usize> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    diff_lines(&a, &b)
        .into_iter()
        .filter_map(|op| match op {
            Op::Insert(j) => Some(j + 1),
            _ => None,
        })
        .collect()
}

/// Added or changed lines per file in a unified diff (as produced by
/// `edit`, `write` and `apply_patch`), keyed by the `+++` path.
pub fn added_lines(diff: &str) -> Vec<(String, Vec<usize>)> {
    let mut out: Vec<(String, Vec<usize>)> = Vec::new();
    let mut line = 0usize;
    for l in diff.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            let p = p.trim().trim_start_matches("b/");
            out.push((p.to_string(), Vec::new()));
            continue;
        }
        if l.starts_with("--- ") {
            continue;
        }
        if let Some(h) = l.strip_prefix("@@") {
            // @@ -a,b +c,d @@
            line = h
                .split_whitespace()
                .find_map(|t| t.strip_prefix('+'))
                .and_then(|t| t.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
            continue;
        }
        let Some(cur) = out.last_mut() else { continue };
        match l.chars().next() {
            Some('+') => {
                cur.1.push(line);
                line += 1;
            }
            Some('-') | Some('\\') => {}
            _ => line += 1,
        }
    }
    out.retain(|(p, _)| !p.is_empty() && p != "/dev/null");
    out
}

/// One-paragraph impact of an edit to `rel`, or `None` when nothing else
/// depends on it. `lines` are the changed lines in the new content.
pub fn impact_note(idx: &RepoIndex, rel: &str, lines: &[usize]) -> Option<String> {
    let fi = idx.file_index(rel)?;
    let f = &idx.files[fi];
    if !f.lang.is_code() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    for &l in lines {
        if let Some(si) = idx.enclosing(fi, l) {
            let n = f.symbols[si].name.clone();
            if !changed.contains(&n) {
                changed.push(n);
            }
        }
    }
    let mut used: Vec<String> = Vec::new();
    for name in changed.iter().take(4) {
        let others: Vec<usize> = idx
            .files_with_ident(name)
            .into_iter()
            .filter(|&x| x != fi)
            .collect();
        if !others.is_empty() {
            used.push(format!(
                "{name} (named in {} other file{})",
                others.len(),
                if others.len() == 1 { "" } else { "s" }
            ));
        }
    }
    if !used.is_empty() {
        parts.push(format!("changed {}", used.join(", ")));
    }
    let importers: Vec<&str> = idx.graph.rdeps[fi]
        .iter()
        .filter(|&&u| idx.files[u].role != super::Role::Test)
        .map(|&u| idx.files[u].rel.as_str())
        .collect();
    if !importers.is_empty() {
        let shown: Vec<&str> = importers.iter().take(4).copied().collect();
        let more = importers.len().saturating_sub(4);
        parts.push(format!(
            "imported by {}{}",
            shown.join(", "),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        ));
    }
    let tests: Vec<String> = tests_for(&idx.files, &idx.graph, fi)
        .into_iter()
        .take(4)
        .map(|(t, _)| idx.files[t].rel.clone())
        .collect();
    if !tests.is_empty() {
        parts.push(format!("covered by {}", tests.join(", ")));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("Impact: {}.", parts.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::super::testutil::Repo;
    use super::*;

    #[test]
    fn guides_are_shown_once_per_folder_and_impact_lists_dependents() {
        let r = Repo::new(&[
            ("src/db/AGENTS.md", "Never drop tables."),
            ("src/db/deep/CLAUDE.md", "Deep rules."),
            ("src/db/deep/AGENTS.md", "Deep AGENTS wins."),
            ("src/db/deep/x.ts", "export function x() {}\n"),
            (
                "src/db/user.ts",
                "export function findUser(id) {\n  return id;\n}\n",
            ),
            (
                "src/api.ts",
                "import { findUser } from './db/user';\nexport function me() { return findUser(1); }\n",
            ),
            (
                "tests/user.test.ts",
                "import { findUser } from '../src/db/user';\n",
            ),
        ]);
        let seen = Mutex::new(GuideTracker::default());
        let g = new_guides(&r.root, &[r.root.join("src/db/deep/x.ts")], &seen);
        let names: Vec<&str> = g.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, ["src/db/AGENTS.md", "src/db/deep/AGENTS.md"]);
        assert!(
            new_guides(&r.root, &[r.root.join("src/db/user.ts")], &seen).is_empty(),
            "shown once"
        );
        seen.lock().unwrap().reset();
        assert_eq!(
            new_guides(&r.root, &[r.root.join("src/db/user.ts")], &seen).len(),
            1,
            "shown again after a reset"
        );
        let based = Mutex::new(GuideTracker::with_base([r.root.join("src/db/AGENTS.md")]));
        assert!(
            new_guides(&r.root, &[r.root.join("src/db/user.ts")], &based).is_empty(),
            "already in the system prompt"
        );
        assert_eq!(
            added_lines("--- a/x.ts\n+++ b/x.ts\n@@ -1,3 +1,4 @@\n a\n-b\n+B\n c\n+d\n"),
            [("x.ts".to_string(), vec![2, 4])]
        );
        assert!(
            render_guides(&g)
                .contains("<directory-instructions path=\"src/db/AGENTS.md\">\nNever drop tables.")
        );

        let idx = RepoIndex::build(&r.root, None, &HashSet::new());
        let note = impact_note(&idx, "src/db/user.ts", &[2]).unwrap();
        assert!(note.contains("findUser (named in 2 other files)"), "{note}");
        assert!(note.contains("imported by src/api.ts"), "{note}");
        assert!(note.contains("covered by tests/user.test.ts"), "{note}");
        assert_eq!(impact_note(&idx, "src/db/deep/x.ts", &[1]), None);
        assert_eq!(changed_lines("a\nb\nc\n", "a\nB\nc\nd\n"), [2, 4]);
    }
}
