//! Directory walker that honors `.gitignore` and `.ignore` files at every
//! level, never follows directory symlinks, and skips VCS and dependency
//! folders. Entries are visited in sorted order.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::glob::Glob;

/// Folders skipped during recursion even when not gitignored. They are
/// still searchable when passed as the starting path.
pub const ALWAYS_SKIP: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "__pycache__",
    ".venv",
    ".harness-state",
    ".mypy_cache",
    ".pytest_cache",
];

#[derive(Debug, Clone)]
struct Rule {
    glob: Glob,
    negate: bool,
    dir_only: bool,
    anchored: bool,
    /// Directory of the ignore file, relative to the walk root ("" for root).
    base: String,
}

fn parse_ignore(text: &str, base: &str) -> Vec<Rule> {
    let mut rules = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negate, line) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line.strip_prefix('\\').unwrap_or(line)),
        };
        let dir_only = line.ends_with('/');
        let line = line.trim_end_matches('/');
        let anchored = line.contains('/');
        let line = line.trim_start_matches('/');
        if line.is_empty() {
            continue;
        }
        if let Ok(glob) = Glob::new(line) {
            rules.push(Rule {
                glob,
                negate,
                dir_only,
                anchored,
                base: base.to_string(),
            });
        }
    }
    rules
}

fn ignored(rules: &[Rule], rel: &str, is_dir: bool) -> bool {
    let mut result = false;
    for r in rules {
        if r.dir_only && !is_dir {
            continue;
        }
        let sub = if r.base.is_empty() {
            rel
        } else if let Some(s) = rel.strip_prefix(&r.base).and_then(|s| s.strip_prefix('/')) {
            s
        } else {
            continue;
        };
        let hit = if r.anchored {
            r.glob.is_match(sub)
        } else {
            r.glob.is_match(sub.rsplit('/').next().unwrap_or(sub))
        };
        if hit {
            result = !r.negate;
        }
    }
    result
}

#[derive(Debug, Clone)]
pub struct WalkOptions {
    pub respect_gitignore: bool,
    pub max_depth: Option<usize>,
    /// Stop after visiting this many entries.
    pub max_entries: usize,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            respect_gitignore: true,
            max_depth: None,
            max_entries: 200_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WalkEntry {
    pub abs: PathBuf,
    /// Path relative to the walk root, with `/` separators.
    pub rel: String,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// Walks `root` depth-first. `visit` returns `false` to stop. Returns
/// `true` if the walk stopped early (limit reached or `visit` said stop).
pub fn walk(root: &Path, opts: &WalkOptions, mut visit: impl FnMut(&WalkEntry) -> bool) -> bool {
    let mut stack: Vec<(PathBuf, String, usize, Rc<Vec<Rule>>)> =
        vec![(root.to_path_buf(), String::new(), 0, Rc::new(Vec::new()))];
    let mut seen = 0usize;
    while let Some((dir, rel, depth, inherited)) = stack.pop() {
        let mut rules = inherited;
        if opts.respect_gitignore {
            for name in [".gitignore", ".ignore"] {
                if let Ok(text) = std::fs::read_to_string(dir.join(name)) {
                    let mut next = (*rules).clone();
                    next.extend(parse_ignore(&text, &rel));
                    rules = Rc::new(next);
                }
            }
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<(String, PathBuf, bool, bool)> = read
            .filter_map(|e| e.ok())
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let ft = e.file_type().ok();
                let is_symlink = ft.is_some_and(|t| t.is_symlink());
                let is_dir = if is_symlink {
                    false
                } else {
                    ft.is_some_and(|t| t.is_dir())
                };
                (name, e.path(), is_dir, is_symlink)
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut subdirs = Vec::new();
        for (name, abs, is_dir, is_symlink) in entries {
            if is_dir && ALWAYS_SKIP.contains(&name.as_str()) {
                continue;
            }
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if opts.respect_gitignore && ignored(&rules, &child_rel, is_dir) {
                continue;
            }
            seen += 1;
            if seen > opts.max_entries {
                return true;
            }
            let entry = WalkEntry {
                abs: abs.clone(),
                rel: child_rel.clone(),
                is_dir,
                is_symlink,
            };
            if !visit(&entry) {
                return true;
            }
            if is_dir && opts.max_depth.is_none_or(|d| depth < d) {
                subdirs.push((abs, child_rel, depth + 1, rules.clone()));
            }
        }
        // Reverse so the first subdirectory is popped first (sorted DFS order).
        stack.extend(subdirs.into_iter().rev());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_nested_gitignores_negation_and_skip_lists() {
        let root =
            std::env::temp_dir().join(format!("ohmyfave-walk-{}", uuid::Uuid::new_v4().simple()));
        let w = |p: &str, s: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        w(".gitignore", "*.log\n/build/\n!keep.log\ndocs/*.tmp\n");
        w("a.rs", "");
        w("x.log", "");
        w("keep.log", "");
        w("build/out.o", "");
        w("sub/build/kept.txt", "");
        w("sub/.gitignore", "secret.txt\n");
        w("sub/secret.txt", "");
        w("sub/ok.txt", "");
        w("docs/a.tmp", "");
        w("docs/deep/b.tmp", "");
        w("node_modules/pkg/index.js", "");
        w(".git/HEAD", "");
        let mut seen = Vec::new();
        walk(&root, &WalkOptions::default(), |e| {
            if !e.is_dir {
                seen.push(e.rel.clone());
            }
            true
        });
        seen.sort();
        assert_eq!(
            seen,
            [
                ".gitignore",
                "a.rs",
                "docs/deep/b.tmp",
                "keep.log",
                "sub/.gitignore",
                "sub/build/kept.txt",
                "sub/ok.txt"
            ]
        );
        let mut count = 0;
        let stopped = walk(&root, &WalkOptions::default(), |_| {
            count += 1;
            count < 2
        });
        assert!(stopped);
        let _ = std::fs::remove_dir_all(root);
    }
}
