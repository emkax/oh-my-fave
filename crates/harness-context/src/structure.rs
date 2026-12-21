//! Fast, low-token folder structure scanner, navigation map renderer,
//! compliance auditor, and role-scoped non-overwriting `.md` scaffolder.
//!
//! Enforces the project convention from `skills/folder-md-docs/SKILL.md`:
//! every non-empty source-controlled folder carries a concise Markdown guide
//! (keeping existing `.md` guides, otherwise scaffolding `README.md`) while
//! never touching dependency, cache, VCS, or generated directories.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use harness_core::{HarnessError, Result, Role, SafePathPattern};
use harness_policy::RoleProfile;
use serde::{Deserialize, Serialize};

use crate::manifest::{TOKEN_ESTIMATOR_NAME, estimate_tokens};

/// Directories skipped unconditionally by scanning, auditing, and scaffolding.
pub const IGNORED_DIR_NAMES: &[&str] = &[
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

/// Primary guide priority per folder (first match wins).
pub const GUIDE_PRIORITY: &[&str] = &[
    "README.md",
    "README.MD",
    "INDEX.md",
    "AGENTS.md",
    "AGENTS.MD",
    "ARCHITECTURE.md",
    "ARCHITECTURE.MD",
];

/// Entry-point filenames prioritized in compact maps and generated guides.
const ENTRY_POINT_PRIORITY: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "lib.rs",
    "main.rs",
    "mod.rs",
    "index.ts",
    "index.tsx",
    "index.js",
    "index.mjs",
    "SKILL.md",
    "schema.json",
];

/// Bytes read from the head of a folder's primary `.md` file for summary extraction.
pub const SUMMARY_READ_PREFIX_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderScanOptions {
    pub max_depth: usize,
    pub max_guide_bytes: usize,
    pub max_summary_chars: usize,
}

impl Default for FolderScanOptions {
    fn default() -> Self {
        Self {
            max_depth: 6,
            max_guide_bytes: 12 * 1024,
            max_summary_chars: 120,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FolderGuideStatus {
    Documented,
    MissingGuide,
    EmptyGuide,
    OversizedGuide { bytes: usize },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderNode {
    /// Forward-slash path relative to scan root (`"."` for the root itself).
    pub relative_path: String,
    pub depth: usize,
    pub guide_file: Option<String>,
    pub guide_status: FolderGuideStatus,
    pub summary: Option<String>,
    pub entry_points: Vec<String>,
    pub file_count: usize,
    pub child_dirs: Vec<String>,
    pub broken_links: Vec<String>,
    pub owner_role: Option<Role>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructureFindingKind {
    MissingGuide,
    EmptyGuide,
    OversizedGuide,
    BrokenLink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureAuditFinding {
    pub kind: StructureFindingKind,
    pub folder: String,
    pub detail: String,
    pub owner_role: Option<Role>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructureAuditReport {
    pub root: String,
    pub total_folders: usize,
    pub documented_folders: usize,
    pub missing_guide_folders: usize,
    pub empty_guide_folders: usize,
    pub oversized_guide_folders: usize,
    pub broken_link_count: usize,
    pub coverage_pct: f64,
    pub passed: bool,
    pub findings: Vec<StructureAuditFinding>,
    pub by_role_missing: BTreeMap<String, Vec<String>>,
    pub raw_baseline_est_tokens: usize,
    pub compact_map_est_tokens: usize,
    pub token_reduction_pct: f64,
    pub token_estimator: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldFolderDocsOptions {
    pub dry_run: bool,
    pub role_filter: Option<Role>,
    pub max_depth: usize,
}

impl Default for ScaffoldFolderDocsOptions {
    fn default() -> Self {
        Self {
            dry_run: true,
            role_filter: None,
            max_depth: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedGuideFile {
    pub relative_path: String,
    pub folder: String,
    pub owner_role: Option<Role>,
    pub bytes: usize,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaffoldFolderDocsReport {
    pub root: String,
    pub dry_run: bool,
    pub role_filter: Option<Role>,
    pub planned_files: Vec<PlannedGuideFile>,
    pub written_files: Vec<String>,
    pub skipped_out_of_scope: Vec<String>,
    pub skipped_existing: usize,
}

/// Deterministic, single-pass folder navigation index.
#[derive(Debug, Clone)]
pub struct FolderStructureIndex {
    pub root: PathBuf,
    pub nodes: Vec<FolderNode>,
    pub raw_baseline_est_tokens: usize,
}

impl FolderStructureIndex {
    /// Scans `root` deterministically without following symlinks and skipping ignored dirs.
    pub fn scan(root: &Path, opts: &FolderScanOptions) -> Result<Self> {
        let canon_root = fs::canonicalize(root)
            .map_err(|e| HarnessError::Io(format!("canonicalize {}: {e}", root.display())))?;
        if !canon_root.is_dir() {
            return Err(HarnessError::Validation(format!(
                "structure root is not a directory: {}",
                root.display()
            )));
        }
        let profiles = RoleProfile::load_embedded_defaults().unwrap_or_default();
        let mut nodes = Vec::new();
        let mut raw_chars = 0usize;

        scan_dir(
            &canon_root,
            &canon_root,
            0,
            opts,
            &profiles,
            &mut nodes,
            &mut raw_chars,
        )?;

        nodes.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.relative_path.cmp(&b.relative_path))
        });

        Ok(Self {
            root: canon_root,
            nodes,
            raw_baseline_est_tokens: raw_chars.div_ceil(4),
        })
    }

    pub fn node(&self, rel_path: &str) -> Option<&FolderNode> {
        self.nodes.iter().find(|n| n.relative_path == rel_path)
    }

    /// Renders a dense, token-budgeted navigation map suitable for LLM prompt prefixes.
    pub fn render_compact_map(&self, max_tokens: usize, role_filter: Option<Role>) -> String {
        if self.nodes.is_empty() || max_tokens == 0 {
            return String::new();
        }
        let mut ordered: Vec<&FolderNode> = self.nodes.iter().collect();
        if let Some(role) = role_filter {
            ordered.sort_by_key(|n| {
                let role_rank = if n.owner_role == Some(role) {
                    0u8
                } else if n.depth <= 1 {
                    1u8
                } else {
                    2u8
                };
                (role_rank, n.depth, n.relative_path.as_str())
            });
        }

        let mut out = String::new();
        let mut used_tokens = 0usize;
        let mut omitted = 0usize;
        let reserve = 14usize;

        for node in ordered {
            let label = if node.relative_path == "." {
                "./".to_string()
            } else {
                format!("{}/", node.relative_path)
            };
            let guide_tag = match &node.guide_file {
                Some(g) => format!("[{g}]"),
                None => "[MISSING .md]".to_string(),
            };
            let mut line = format!("{label} {guide_tag}");
            if let Some(sum) = &node.summary {
                line.push_str(&format!(" — {sum}"));
            } else if !node.entry_points.is_empty() {
                line.push_str(&format!(" (entry: {})", node.entry_points.join(", ")));
            }
            if let Some(role) = node.owner_role {
                line.push_str(&format!(" @{role}"));
            }
            line.push('\n');

            let line_tokens = estimate_tokens(&line);
            if !out.is_empty() && used_tokens + line_tokens + reserve > max_tokens {
                omitted += 1;
                continue;
            }
            if out.is_empty() && line_tokens > max_tokens {
                out.push_str(&truncate_chars(&line, max_tokens.saturating_mul(3)));
                omitted = self.nodes.len().saturating_sub(1);
                break;
            }
            out.push_str(&line);
            used_tokens += line_tokens;
        }
        if omitted > 0 {
            out.push_str(&format!(
                "… (+{omitted} more folders; inspect child README.md)\n"
            ));
        }
        out
    }

    /// Evaluates documentation coverage, empty/oversized guides, broken relative links,
    /// and token savings versus raw file listings + full guide bodies.
    pub fn audit(&self, role_filter: Option<Role>) -> StructureAuditReport {
        let mut findings = Vec::new();
        let mut by_role_missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut documented = 0usize;
        let mut missing = 0usize;
        let mut empty = 0usize;
        let mut oversized = 0usize;
        let mut broken_links = 0usize;

        for node in &self.nodes {
            if let Some(want) = role_filter
                && node.owner_role != Some(want)
                && node.relative_path != "."
            {
                continue;
            }
            match node.guide_status {
                FolderGuideStatus::Documented => documented += 1,
                FolderGuideStatus::MissingGuide => {
                    missing += 1;
                    let role_key = node
                        .owner_role
                        .map(|r| r.as_str().to_string())
                        .unwrap_or_else(|| "shared".into());
                    by_role_missing
                        .entry(role_key)
                        .or_default()
                        .push(node.relative_path.clone());
                    findings.push(StructureAuditFinding {
                        kind: StructureFindingKind::MissingGuide,
                        folder: node.relative_path.clone(),
                        detail: format!(
                            "folder has {} file(s) and {} child dir(s) without a .md guide",
                            node.file_count,
                            node.child_dirs.len()
                        ),
                        owner_role: node.owner_role,
                    });
                }
                FolderGuideStatus::EmptyGuide => {
                    empty += 1;
                    findings.push(StructureAuditFinding {
                        kind: StructureFindingKind::EmptyGuide,
                        folder: node.relative_path.clone(),
                        detail: format!(
                            "{} has no non-empty content",
                            node.guide_file.as_deref().unwrap_or("guide.md")
                        ),
                        owner_role: node.owner_role,
                    });
                }
                FolderGuideStatus::OversizedGuide { bytes } => {
                    oversized += 1;
                    findings.push(StructureAuditFinding {
                        kind: StructureFindingKind::OversizedGuide,
                        folder: node.relative_path.clone(),
                        detail: format!(
                            "{} is {bytes} bytes (keep folder guides concise to save agent tokens)",
                            node.guide_file.as_deref().unwrap_or("guide.md")
                        ),
                        owner_role: node.owner_role,
                    });
                }
            }
            for link in &node.broken_links {
                broken_links += 1;
                findings.push(StructureAuditFinding {
                    kind: StructureFindingKind::BrokenLink,
                    folder: node.relative_path.clone(),
                    detail: format!(
                        "{} links to missing target '{link}'",
                        node.guide_file.as_deref().unwrap_or("guide.md")
                    ),
                    owner_role: node.owner_role,
                });
            }
        }

        let total = documented + missing + empty + oversized;
        let coverage_pct = if total == 0 {
            100.0
        } else {
            ((documented + oversized) as f64 / total as f64) * 100.0
        };
        let compact = self.render_compact_map(600, role_filter);
        let compact_tokens = estimate_tokens(&compact);
        let token_reduction_pct = if self.raw_baseline_est_tokens == 0 {
            0.0
        } else {
            let saved = self.raw_baseline_est_tokens.saturating_sub(compact_tokens);
            (saved as f64 / self.raw_baseline_est_tokens as f64) * 100.0
        };
        let passed = missing == 0 && empty == 0 && broken_links == 0;

        StructureAuditReport {
            root: self.root.display().to_string(),
            total_folders: total,
            documented_folders: documented + oversized,
            missing_guide_folders: missing,
            empty_guide_folders: empty,
            oversized_guide_folders: oversized,
            broken_link_count: broken_links,
            coverage_pct: (coverage_pct * 100.0).round() / 100.0,
            passed,
            findings,
            by_role_missing,
            raw_baseline_est_tokens: self.raw_baseline_est_tokens,
            compact_map_est_tokens: compact_tokens,
            token_reduction_pct: (token_reduction_pct * 100.0).round() / 100.0,
            token_estimator: TOKEN_ESTIMATOR_NAME.to_string(),
        }
    }
}

/// Generates concise, non-overwriting `README.md` guides for folders missing a `.md` file.
/// When `opts.role_filter` is set, only folders inside that role's `allowed_write_globs`
/// are written; out-of-scope folders are reported in `skipped_out_of_scope`.
pub fn scaffold_missing_folder_guides(
    root: &Path,
    opts: &ScaffoldFolderDocsOptions,
) -> Result<ScaffoldFolderDocsReport> {
    let scan_opts = FolderScanOptions {
        max_depth: opts.max_depth,
        ..FolderScanOptions::default()
    };
    let index = FolderStructureIndex::scan(root, &scan_opts)?;
    let profiles = RoleProfile::load_embedded_defaults().unwrap_or_default();
    let role_profile = opts.role_filter.and_then(|r| profiles.get(&r));

    let mut planned_files = Vec::new();
    let mut written_files = Vec::new();
    let mut skipped_out_of_scope = Vec::new();
    let mut skipped_existing = 0usize;

    for node in &index.nodes {
        if node.guide_status != FolderGuideStatus::MissingGuide {
            skipped_existing += 1;
            continue;
        }
        let target_rel = if node.relative_path == "." {
            "README.md".to_string()
        } else {
            format!("{}/README.md", node.relative_path)
        };
        let target_abs = index.root.join(&target_rel);
        // Never overwrite an existing README.md even if case or status differed.
        if target_abs.exists() {
            skipped_existing += 1;
            continue;
        }
        if let Some(profile) = role_profile
            && !role_may_write_path(profile, &target_rel)
        {
            skipped_out_of_scope.push(node.relative_path.clone());
            continue;
        }

        let content = render_scaffold_readme(node, &index);
        if !opts.dry_run {
            let safe = SafePathPattern::new(&target_rel)?;
            let abs = index.root.join(safe.as_str());
            if let Some(parent) = abs.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| HarnessError::Io(format!("mkdir {}: {e}", parent.display())))?;
            }
            fs::write(&abs, content.as_bytes())
                .map_err(|e| HarnessError::Io(format!("write {}: {e}", abs.display())))?;
            written_files.push(target_rel.clone());
        }
        planned_files.push(PlannedGuideFile {
            relative_path: target_rel,
            folder: node.relative_path.clone(),
            owner_role: node.owner_role,
            bytes: content.len(),
            content,
        });
    }

    Ok(ScaffoldFolderDocsReport {
        root: index.root.display().to_string(),
        dry_run: opts.dry_run,
        role_filter: opts.role_filter,
        planned_files,
        written_files,
        skipped_out_of_scope,
        skipped_existing,
    })
}

pub fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIR_NAMES.contains(&name)
}

fn scan_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    opts: &FolderScanOptions,
    profiles: &BTreeMap<Role, RoleProfile>,
    out: &mut Vec<FolderNode>,
    raw_chars: &mut usize,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };

    let mut files: Vec<(String, u64)> = Vec::new();
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !is_ignored_dir(&name) {
                dirs.push((name, path));
            }
        } else if meta.is_file() {
            files.push((name, meta.len()));
        }
    }

    files.sort_by(|a, b| a.0.cmp(&b.0));
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    // Skip empty folders (matching skills/folder-md-docs/SKILL.md).
    if files.is_empty() && dirs.is_empty() {
        return Ok(());
    }

    let rel_path = relative_slash(root, dir);
    // Raw baseline counts every filename line plus full guide size.
    for (fname, _) in &files {
        *raw_chars += rel_path.len() + fname.len() + 2;
    }

    let guide_file = pick_primary_guide(&files);
    let mut guide_status = FolderGuideStatus::MissingGuide;
    let mut summary = None;
    let mut broken_links = Vec::new();

    if let Some(ref gname) = guide_file {
        let guide_path = dir.join(gname);
        let size = files
            .iter()
            .find(|(n, _)| n == gname)
            .map(|(_, s)| *s as usize)
            .unwrap_or(0);
        *raw_chars += size;
        if size == 0 {
            guide_status = FolderGuideStatus::EmptyGuide;
        } else {
            let prefix = read_prefix_utf8(&guide_path, SUMMARY_READ_PREFIX_BYTES);
            if prefix.trim().is_empty() {
                guide_status = FolderGuideStatus::EmptyGuide;
            } else {
                summary = extract_summary_line(&prefix, opts.max_summary_chars);
                guide_status = if size > opts.max_guide_bytes {
                    FolderGuideStatus::OversizedGuide { bytes: size }
                } else {
                    FolderGuideStatus::Documented
                };
                // Check relative links in guides up to max_guide_bytes (bounded IO).
                let full_for_links = if size <= opts.max_guide_bytes {
                    fs::read_to_string(&guide_path).unwrap_or(prefix)
                } else {
                    prefix
                };
                broken_links = find_broken_relative_links(dir, root, &full_for_links);
            }
        }
    }

    let entry_points = pick_entry_points(&files, guide_file.as_deref());
    let owner_role = detect_owner_role(&rel_path, profiles);
    let child_dirs: Vec<String> = dirs.iter().map(|(n, _)| n.clone()).collect();

    out.push(FolderNode {
        relative_path: rel_path,
        depth,
        guide_file,
        guide_status,
        summary,
        entry_points,
        file_count: files.len(),
        child_dirs,
        broken_links,
        owner_role,
    });

    if depth < opts.max_depth {
        for (_, child_path) in dirs {
            scan_dir(root, &child_path, depth + 1, opts, profiles, out, raw_chars)?;
        }
    }
    Ok(())
}

fn relative_slash(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => ".".to_string(),
    }
}

fn pick_primary_guide(files: &[(String, u64)]) -> Option<String> {
    for preferred in GUIDE_PRIORITY {
        if let Some((name, _)) = files.iter().find(|(n, _)| n == preferred) {
            return Some(name.clone());
        }
    }
    files
        .iter()
        .find(|(n, _)| {
            let lower = n.to_ascii_lowercase();
            lower.ends_with(".md")
        })
        .map(|(n, _)| n.clone())
}

fn pick_entry_points(files: &[(String, u64)], guide: Option<&str>) -> Vec<String> {
    let mut picked = Vec::new();
    for pref in ENTRY_POINT_PRIORITY {
        if files.iter().any(|(n, _)| n == pref) && !picked.iter().any(|x| x == pref) {
            picked.push((*pref).to_string());
        }
    }
    for (name, _) in files {
        if picked.len() >= 4 {
            break;
        }
        if Some(name.as_str()) == guide || name.to_ascii_lowercase().ends_with(".md") {
            continue;
        }
        if !picked.iter().any(|x| x == name) {
            picked.push(name.clone());
        }
    }
    picked.truncate(4);
    picked
}

fn read_prefix_utf8(path: &Path, limit: usize) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let mut buf = vec![0u8; limit];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    let lossy = String::from_utf8_lossy(&buf);
    // Drop a trailing replacement char if we sliced mid-UTF-8 code point.
    lossy.trim_end_matches('\u{FFFD}').to_string()
}

/// Extracts the first meaningful prose line from a Markdown document, skipping
/// YAML frontmatter, headings, HTML comments, badges, fences, and blank lines.
pub fn extract_summary_line(markdown: &str, max_chars: usize) -> Option<String> {
    let mut in_frontmatter = false;
    let mut frontmatter_checked = false;
    let mut in_code_fence = false;
    let mut in_html_comment = false;

    for raw in markdown.lines() {
        let line = raw.trim();
        if !frontmatter_checked {
            frontmatter_checked = true;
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
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }
        if line.starts_with("<!--") {
            if !line.contains("-->") {
                in_html_comment = true;
            }
            continue;
        }
        if in_html_comment {
            if line.contains("-->") {
                in_html_comment = false;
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
            return Some(truncate_chars(&cleaned, max_chars));
        }
    }
    None
}

fn find_broken_relative_links(dir: &Path, root: &Path, markdown: &str) -> Vec<String> {
    let mut broken = Vec::new();
    let mut in_code_fence = false;

    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }
        let mut rest = line;
        while let Some(open) = rest.find("](") {
            let after = &rest[open + 2..];
            let Some(close) = after.find(')') else {
                break;
            };
            let raw_target = after[..close].trim();
            rest = &after[close + 1..];

            // Ignore images, external URLs, anchors, mailto, and template placeholders.
            if raw_target.is_empty()
                || raw_target.starts_with('#')
                || raw_target.starts_with("http://")
                || raw_target.starts_with("https://")
                || raw_target.starts_with("mailto:")
                || raw_target.starts_with("file://")
                || raw_target.starts_with('<')
                || raw_target.contains(' ')
            {
                continue;
            }
            let path_part = raw_target
                .split(['#', '?'])
                .next()
                .unwrap_or("")
                .trim_end_matches('/');
            if path_part.is_empty() {
                continue;
            }
            let candidate = dir.join(path_part);
            // Only validate links that stay inside root (or fail if escaped).
            if let Ok(canon) = fs::canonicalize(&candidate) {
                if !canon.starts_with(root) {
                    broken.push(raw_target.to_string());
                }
            } else if !candidate.exists() {
                broken.push(raw_target.to_string());
            }
        }
    }
    broken.sort();
    broken.dedup();
    broken
}

fn detect_owner_role(rel_path: &str, profiles: &BTreeMap<Role, RoleProfile>) -> Option<Role> {
    if rel_path == "." {
        return None;
    }
    let probe = format!("{rel_path}/README.md");
    let mut matches = Vec::new();
    for (role, profile) in profiles {
        if role_may_write_path(profile, &probe) {
            matches.push(*role);
        }
    }
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

fn role_may_write_path(profile: &RoleProfile, rel_path: &str) -> bool {
    profile
        .allowed_write_globs
        .iter()
        .any(|g| g.matches(rel_path))
}

fn render_scaffold_readme(node: &FolderNode, index: &FolderStructureIndex) -> String {
    let title = if node.relative_path == "." {
        index
            .root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Project Root".into())
    } else {
        node.relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&node.relative_path)
            .to_string()
    };
    let mut out = format!("# {title}\n\n");
    let role_note = node
        .owner_role
        .map(|r| format!(" Owned by `{r}` role."))
        .unwrap_or_default();
    out.push_str(&format!(
        "Directory `{}` containing {} file(s) and {} child folder(s).{role_note}\n",
        node.relative_path,
        node.file_count,
        node.child_dirs.len()
    ));

    if !node.entry_points.is_empty() {
        out.push_str("\n## Key Files\n\n");
        for ep in &node.entry_points {
            out.push_str(&format!("- [`{ep}`]({ep})\n"));
        }
    }

    if !node.child_dirs.is_empty() {
        out.push_str("\n## Child Folders\n\n");
        for child in &node.child_dirs {
            let child_rel = if node.relative_path == "." {
                child.clone()
            } else {
                format!("{}/{child}", node.relative_path)
            };
            let target = index
                .node(&child_rel)
                .and_then(|n| n.guide_file.as_deref())
                .map(|g| format!("{child}/{g}"))
                .unwrap_or_else(|| format!("{child}/"));
            out.push_str(&format!("- [`{child}/`]({target})\n"));
        }
    }

    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
