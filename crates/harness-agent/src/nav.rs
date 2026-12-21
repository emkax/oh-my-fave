//! Fast, token-budgeted workspace folder navigation map for `ohmyfave-agent`.
//!
//! Reads at most the first 2 KB of each folder's primary Markdown guide
//! (`README.md` > `INDEX.md` > `AGENTS.md` > `ARCHITECTURE.md` > first `*.md`)
//! using the gitignore-aware walker so the agent can navigate large repos with
//! minimal prompt tokens and immediately spot undocumented folders.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use crate::walk::{WalkOptions, walk};

pub const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".harness-state",
    ".ohmyfave",
    ".next",
    ".turbo",
    "vendor",
    "__pycache__",
    ".venv",
    "out",
    "coverage",
];

const GUIDE_PRIORITY: &[&str] = &[
    "README.md",
    "README.MD",
    "INDEX.md",
    "AGENTS.md",
    "AGENTS.MD",
    "ARCHITECTURE.md",
    "ARCHITECTURE.MD",
];

const SUMMARY_PREFIX_BYTES: usize = 2048;
pub const MAX_GUIDE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceNavMap {
    pub compact_map: String,
    pub total_folders: usize,
    pub documented_folders: usize,
    pub missing_folders: Vec<String>,
    pub estimated_tokens: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureIssueKind {
    MissingGuide,
    EmptyGuide,
    OversizedGuide,
    BrokenLink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureIssue {
    pub folder: String,
    pub file: Option<String>,
    pub kind: StructureIssueKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureAudit {
    pub total_folders: usize,
    pub documented_folders: usize,
    pub issues: Vec<StructureIssue>,
}

impl StructureAudit {
    pub fn passed(&self) -> bool {
        self.issues.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldPlan {
    pub target_rel: String,
    pub created: bool,
}

fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.contains(&name)
}

fn read_prefix(path: &Path) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let mut buf = vec![0u8; SUMMARY_PREFIX_BYTES];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    String::from_utf8_lossy(&buf)
        .trim_end_matches('\u{FFFD}')
        .to_string()
}

fn extract_summary(markdown: &str, max_chars: usize) -> Option<String> {
    let mut in_frontmatter = false;
    let mut checked = false;
    let mut in_fence = false;
    let mut in_comment = false;

    for raw in markdown.lines() {
        let line = raw.trim();
        if !checked {
            checked = true;
            if line == "---" {
                in_frontmatter = true;
                continue;
            }
        }
        if in_frontmatter {
            if line == "---" {
                in_frontmatter = false;
            }
            continue;
        }
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.starts_with("<!--") {
            if !line.contains("-->") {
                in_comment = true;
            }
            continue;
        }
        if in_comment {
            if line.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("[![")
            || line.starts_with("![")
            || line == "---"
            || line.starts_with('|')
        {
            continue;
        }
        let cleaned = line
            .trim_start_matches(['>', '-', '*', ' '])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !cleaned.is_empty() {
            return Some(if cleaned.chars().count() <= max_chars {
                cleaned
            } else {
                let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
                out.push('…');
                out
            });
        }
    }
    None
}

/// Fast O(1) lookup of a single directory's primary `.md` guide and 1-line summary.
pub fn folder_summary(dir: &Path) -> Option<(String, Option<String>)> {
    let rd = fs::read_dir(dir).ok()?;
    let mut md_files: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_ascii_lowercase().ends_with(".md"))
        .collect();
    if md_files.is_empty() {
        return None;
    }
    md_files.sort();
    let chosen = GUIDE_PRIORITY
        .iter()
        .find_map(|pref| md_files.iter().find(|n| n.as_str() == *pref))
        .or_else(|| md_files.first())?
        .clone();
    let prefix = read_prefix(&dir.join(&chosen));
    let summary = (!prefix.trim().is_empty())
        .then(|| extract_summary(&prefix, 100))
        .flatten();
    Some((chosen, summary))
}

type DirMeta = (usize, Option<String>, Option<String>);

/// Builds a deterministic, token-budgeted workspace folder map from `cwd`.
pub fn build_workspace_map(cwd: &Path, max_depth: usize, max_tokens: usize) -> WorkspaceNavMap {
    let mut dirs: BTreeMap<String, DirMeta> = BTreeMap::new();
    let root_info = folder_summary(cwd);
    if root_info.is_some()
        || fs::read_dir(cwd)
            .ok()
            .is_some_and(|mut r| r.next().is_some())
    {
        let (g, s) = root_info.map(|(g, s)| (Some(g), s)).unwrap_or((None, None));
        dirs.insert(".".to_string(), (0, g, s));
    }

    let opts = WalkOptions {
        max_depth: Some(max_depth),
        ..WalkOptions::default()
    };
    walk(cwd, &opts, |e| {
        if !e.is_dir {
            return true;
        }
        if e.rel.split('/').any(is_ignored_dir) {
            return true;
        }
        // Skip empty directories.
        let non_empty = fs::read_dir(&e.abs)
            .ok()
            .is_some_and(|mut r| r.next().is_some());
        if !non_empty {
            return true;
        }
        let depth = e.rel.matches('/').count() + 1;
        let (g, s) = folder_summary(&e.abs)
            .map(|(g, s)| (Some(g), s))
            .unwrap_or((None, None));
        dirs.insert(e.rel.clone(), (depth, g, s));
        true
    });

    let total_folders = dirs.len();
    let mut documented_folders = 0usize;
    let mut missing_folders = Vec::new();
    let mut ordered: Vec<(&String, &DirMeta)> = dirs.iter().collect();
    ordered.sort_by_key(|(rel, (depth, _, _))| (*depth, rel.as_str()));

    for (rel, (_, guide, _)) in &ordered {
        if guide.is_some() {
            documented_folders += 1;
        } else {
            missing_folders.push((*rel).clone());
        }
    }

    let mut compact_map = String::new();
    let mut used_tokens = 0usize;
    let mut omitted = 0usize;
    let reserve = 12usize;

    for (rel, (_, guide, summary)) in ordered {
        let label = if rel == "." {
            "./".to_string()
        } else {
            format!("{rel}/")
        };
        let tag = match guide {
            Some(g) => format!("[{g}]"),
            None => "[MISSING .md]".to_string(),
        };
        let mut line = format!("{label} {tag}");
        if let Some(s) = summary {
            line.push_str(&format!(" — {s}"));
        }
        line.push('\n');
        let line_tokens = line.len().div_ceil(4).max(1);
        if !compact_map.is_empty() && used_tokens + line_tokens + reserve > max_tokens {
            omitted += 1;
            continue;
        }
        if max_tokens > 0 {
            compact_map.push_str(&line);
            used_tokens += line_tokens;
        }
    }
    if omitted > 0 {
        compact_map.push_str(&format!("… (+{omitted} more folders; run /map or ls)\n"));
    }
    let estimated_tokens = compact_map.len().div_ceil(4);

    WorkspaceNavMap {
        compact_map,
        total_folders,
        documented_folders,
        missing_folders,
        estimated_tokens,
    }
}

fn collect_workspace_dirs(cwd: &Path, max_depth: usize) -> BTreeMap<String, DirMeta> {
    let mut dirs: BTreeMap<String, DirMeta> = BTreeMap::new();
    let root_info = folder_summary(cwd);
    if root_info.is_some()
        || fs::read_dir(cwd)
            .ok()
            .is_some_and(|mut r| r.next().is_some())
    {
        let (g, s) = root_info.map(|(g, s)| (Some(g), s)).unwrap_or((None, None));
        dirs.insert(".".to_string(), (0, g, s));
    }

    let opts = WalkOptions {
        max_depth: Some(max_depth),
        ..WalkOptions::default()
    };
    walk(cwd, &opts, |e| {
        if !e.is_dir {
            return true;
        }
        if e.rel.split('/').any(is_ignored_dir) {
            return true;
        }
        let non_empty = fs::read_dir(&e.abs)
            .ok()
            .is_some_and(|mut r| r.next().is_some());
        if !non_empty {
            return true;
        }
        let depth = e.rel.matches('/').count() + 1;
        let (g, s) = folder_summary(&e.abs)
            .map(|(g, s)| (Some(g), s))
            .unwrap_or((None, None));
        dirs.insert(e.rel.clone(), (depth, g, s));
        true
    });
    dirs
}

fn extract_markdown_links(content: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut in_fence = false;
    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b']' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
                let start = i + 2;
                if let Some(rel_end) = raw[start..].find(')') {
                    let target = raw[start..start + rel_end].trim();
                    let target = target.split_whitespace().next().unwrap_or("");
                    let target = target.trim_matches(['<', '>']);
                    if !target.is_empty() {
                        links.push(target.to_string());
                    }
                    i = start + rel_end + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    links
}

fn is_external_or_anchor(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
        || target.starts_with('#')
}

/// Audits workspace folders up to `max_depth` for missing, empty, oversized,
/// or broken-link Markdown guides.
pub fn audit_workspace_structure(cwd: &Path, max_depth: usize) -> StructureAudit {
    let dirs = collect_workspace_dirs(cwd, max_depth);
    let total_folders = dirs.len();
    let mut documented_folders = 0usize;
    let mut issues = Vec::new();

    for (rel, (_, guide, _)) in &dirs {
        let folder_path = if rel == "." {
            cwd.to_path_buf()
        } else {
            cwd.join(rel)
        };
        let Some(guide_name) = guide else {
            issues.push(StructureIssue {
                folder: rel.clone(),
                file: None,
                kind: StructureIssueKind::MissingGuide,
                detail: "no .md guide found in folder".into(),
            });
            continue;
        };
        documented_folders += 1;
        let guide_path = folder_path.join(guide_name);
        let size = fs::metadata(&guide_path).map(|m| m.len()).unwrap_or(0) as usize;
        if size > MAX_GUIDE_BYTES {
            issues.push(StructureIssue {
                folder: rel.clone(),
                file: Some(guide_name.clone()),
                kind: StructureIssueKind::OversizedGuide,
                detail: format!("{size} bytes exceeds {MAX_GUIDE_BYTES}-byte limit"),
            });
        }
        let Ok(content) = fs::read_to_string(&guide_path) else {
            continue;
        };
        if content.trim().is_empty() {
            issues.push(StructureIssue {
                folder: rel.clone(),
                file: Some(guide_name.clone()),
                kind: StructureIssueKind::EmptyGuide,
                detail: "guide file is empty".into(),
            });
            continue;
        }
        for raw_target in extract_markdown_links(&content) {
            if is_external_or_anchor(&raw_target) {
                continue;
            }
            let path_part = raw_target.split(['#', '?']).next().unwrap_or("").trim();
            if path_part.is_empty() {
                continue;
            }
            let candidate = folder_path.join(path_part);
            if !candidate.exists() {
                issues.push(StructureIssue {
                    folder: rel.clone(),
                    file: Some(guide_name.clone()),
                    kind: StructureIssueKind::BrokenLink,
                    detail: format!("broken relative link '{raw_target}'"),
                });
            }
        }
    }

    StructureAudit {
        total_folders,
        documented_folders,
        issues,
    }
}

fn format_guide_template(cwd: &Path, rel: &str) -> String {
    let dir_path = if rel == "." {
        cwd.to_path_buf()
    } else {
        cwd.join(rel)
    };
    let title = if rel == "." {
        cwd.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Workspace".into())
    } else {
        rel.rsplit('/').next().unwrap_or(rel).to_string()
    };

    let mut entries: Vec<String> = fs::read_dir(&dir_path)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_ignored_dir(&name) {
                return None;
            }
            let is_dir = e.file_type().ok().is_some_and(|t| t.is_dir());
            Some(if is_dir { format!("{name}/") } else { name })
        })
        .collect();
    entries.sort();

    let mut body = format!(
        "# {title}\n\nPurpose: <describe this folder in 1-2 sentences>.\n\n## Key Files\n\n"
    );
    if entries.is_empty() {
        body.push_str("- `<add key files here>`\n");
    } else {
        for item in entries.iter().take(8) {
            body.push_str(&format!("- `{item}`\n"));
        }
    }
    body
}

/// Plans or creates minimal `README.md` guides for folders missing any `.md` guide.
/// Never overwrites an existing file.
pub fn scaffold_missing_guides(
    cwd: &Path,
    max_depth: usize,
    apply: bool,
) -> std::io::Result<Vec<ScaffoldPlan>> {
    let nav = build_workspace_map(cwd, max_depth, 0);
    let mut plans = Vec::new();

    for rel in nav.missing_folders {
        let target = if rel == "." {
            cwd.join("README.md")
        } else {
            cwd.join(&rel).join("README.md")
        };
        if target.exists() {
            continue;
        }
        let target_rel = if rel == "." {
            "README.md".to_string()
        } else {
            format!("{rel}/README.md")
        };
        let mut created = false;
        if apply {
            let content = format_guide_template(cwd, &rel);
            fs::write(&target, content)?;
            created = true;
        }
        plans.push(ScaffoldPlan {
            target_rel,
            created,
        });
    }

    Ok(plans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_compact_map_and_detects_missing_guides() {
        let base =
            std::env::temp_dir().join(format!("ohmyfave-nav-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(base.join("src/api")).unwrap();
        fs::create_dir_all(base.join("web")).unwrap();
        fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(base.join("empty")).unwrap();
        fs::write(base.join("README.md"), "# Demo\n\nRoot project guide.\n").unwrap();
        fs::write(
            base.join("src/README.md"),
            "---\ntitle: Source\n---\n# Source\nBackend API handlers and core logic.\n",
        )
        .unwrap();
        fs::write(base.join("src/api/routes.rs"), "fn main() {}\n").unwrap();
        fs::write(base.join("web/index.ts"), "export {};\n").unwrap();
        fs::write(base.join("node_modules/pkg/index.js"), "1\n").unwrap();

        let map = build_workspace_map(&base, 3, 500);
        assert!(
            map.compact_map
                .contains("./ [README.md] — Root project guide.")
        );
        assert!(
            map.compact_map
                .contains("src/ [README.md] — Backend API handlers and core logic.")
        );
        assert!(map.compact_map.contains("web/ [MISSING .md]"));
        assert!(map.compact_map.contains("src/api/ [MISSING .md]"));
        assert!(!map.compact_map.contains("node_modules"));
        assert!(!map.compact_map.contains("empty/"));
        assert_eq!(map.documented_folders, 2);
        assert_eq!(map.missing_folders.len(), 2);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn audit_detects_missing_empty_oversized_and_broken_links() {
        let base =
            std::env::temp_dir().join(format!("ohmyfave-audit-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(base.join("empty_doc")).unwrap();
        fs::create_dir_all(base.join("big_doc")).unwrap();
        fs::create_dir_all(base.join("missing_doc")).unwrap();

        fs::write(
            base.join("README.md"),
            "# Root\nSee [valid](empty_doc/README.md), [web](https://example.com), [anchor](#top), and [gone](nope.md).\n",
        )
        .unwrap();
        fs::write(base.join("empty_doc/README.md"), "   \n  ").unwrap();
        fs::write(
            base.join("big_doc/README.md"),
            "x".repeat(MAX_GUIDE_BYTES + 10),
        )
        .unwrap();
        fs::write(base.join("missing_doc/app.rs"), "fn main() {}\n").unwrap();

        let audit = audit_workspace_structure(&base, 3);
        assert!(!audit.passed());
        assert_eq!(audit.total_folders, 4);
        assert_eq!(audit.documented_folders, 3);
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == StructureIssueKind::BrokenLink && i.folder == ".")
        );
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == StructureIssueKind::EmptyGuide && i.folder == "empty_doc")
        );
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == StructureIssueKind::OversizedGuide && i.folder == "big_doc")
        );
        assert!(
            audit
                .issues
                .iter()
                .any(|i| i.kind == StructureIssueKind::MissingGuide && i.folder == "missing_doc")
        );
        assert!(
            !audit
                .issues
                .iter()
                .any(|i| i.detail.contains("example.com"))
        );
        assert!(!audit.issues.iter().any(|i| i.detail.contains("#top")));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn scaffold_respects_dry_run_and_never_overwrites() {
        let base = std::env::temp_dir().join(format!(
            "ohmyfave-scaffold-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(base.join("api")).unwrap();
        fs::create_dir_all(base.join("docs")).unwrap();
        fs::write(base.join("README.md"), "# Keep me\n").unwrap();
        fs::write(base.join("api/server.rs"), "fn main() {}\n").unwrap();
        fs::write(base.join("docs/guide.md"), "# Existing guide\n").unwrap();

        let dry = scaffold_missing_guides(&base, 3, false).unwrap();
        assert_eq!(dry.len(), 1);
        assert_eq!(dry[0].target_rel, "api/README.md");
        assert!(!dry[0].created);
        assert!(!base.join("api/README.md").exists());

        let applied = scaffold_missing_guides(&base, 3, true).unwrap();
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0].target_rel, "api/README.md");
        assert!(applied[0].created);
        let generated = fs::read_to_string(base.join("api/README.md")).unwrap();
        assert!(generated.contains("# api"));
        assert!(generated.contains("`server.rs`"));
        assert_eq!(
            fs::read_to_string(base.join("README.md")).unwrap(),
            "# Keep me\n"
        );

        let second = scaffold_missing_guides(&base, 3, true).unwrap();
        assert!(second.is_empty());

        let _ = fs::remove_dir_all(base);
    }
}
