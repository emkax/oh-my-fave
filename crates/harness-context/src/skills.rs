use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use harness_core::{Capability, HarnessError, Result, Role, SafePathPattern, Sha256Digest};
use harness_policy::RoleProfile;
use serde::{Deserialize, Serialize};

pub const DEFAULT_SKILL_DESCRIPTION_BUDGET_TOKENS: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillManifest {
    pub name: String,
    pub version: String,
    pub provenance: String,
    pub skill_md_sha256: Sha256Digest,
    pub compatible_roles: BTreeSet<Role>,
    #[serde(default)]
    pub tags: BTreeSet<String>,
    #[serde(default)]
    pub required_capabilities: BTreeSet<Capability>,
    #[serde(default)]
    pub allowed_resource_paths: Vec<SafePathPattern>,
    pub trusted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub version: String,
    pub tags: BTreeSet<String>,
    pub compatible_roles: BTreeSet<Role>,
    pub estimated_tokens: usize,
    pub skill_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct LoadedSkill {
    manifest: SkillManifest,
    summary: SkillSummary,
    body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCatalogSelection {
    pub estimator: String,
    pub budget_tokens: usize,
    pub estimated_tokens_used: usize,
    pub selected: Vec<SkillSummary>,
    pub omitted_skills: Vec<String>,
}

/// Validates and manages vetted `SKILL.md` + `skill-manifest.toml` skill packages.
#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, LoadedSkill>,
}

impl SkillRegistry {
    pub fn load_from_dir(skills_root: &Path) -> Result<Self> {
        let mut skills = BTreeMap::new();
        if !skills_root.exists() {
            return Err(HarnessError::NotFound(format!(
                "skills directory does not exist: {}",
                skills_root.display()
            )));
        }
        let canon_root = fs::canonicalize(skills_root)
            .map_err(|e| HarnessError::Io(format!("canonicalize skills root: {e}")))?;

        let mut dirs: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&canon_root)
            .map_err(|e| HarnessError::Io(format!("read_dir skills: {e}")))?
        {
            let entry = entry.map_err(|e| HarnessError::Io(format!("dir entry: {e}")))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| HarnessError::Io(format!("metadata {}: {e}", path.display())))?;
            if meta.file_type().is_symlink() {
                return Err(HarnessError::PolicyDenied(format!(
                    "symlink skill directory rejected: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                dirs.push(path);
            }
        }
        dirs.sort();

        for dir in dirs {
            let loaded = load_single_skill(&canon_root, &dir)?;
            if skills.contains_key(&loaded.manifest.name) {
                return Err(HarnessError::Validation(format!(
                    "duplicate skill name '{}'",
                    loaded.manifest.name
                )));
            }
            skills.insert(loaded.manifest.name.clone(), loaded);
        }

        Ok(Self { skills })
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn all_summaries(&self) -> Vec<SkillSummary> {
        self.skills.values().map(|s| s.summary.clone()).collect()
    }

    /// Selects description-only skill metadata within a token budget for a role & task tags.
    pub fn select_descriptions(
        &self,
        role: Role,
        role_profile: &RoleProfile,
        task_tags: &[&str],
        budget_tokens: usize,
    ) -> SkillCatalogSelection {
        let tag_set: BTreeSet<String> = task_tags.iter().map(|s| s.to_ascii_lowercase()).collect();

        let mut eligible: Vec<(usize, &LoadedSkill)> = self
            .skills
            .values()
            .filter(|sk| is_skill_eligible_for_role(sk, role, role_profile))
            .map(|sk| {
                let overlap = sk
                    .manifest
                    .tags
                    .iter()
                    .filter(|t| tag_set.contains(&t.to_ascii_lowercase()))
                    .count();
                (overlap, sk)
            })
            .collect();

        eligible.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.manifest.name.cmp(&b.1.manifest.name))
        });

        let mut selected = Vec::new();
        let mut omitted_skills = Vec::new();
        let mut used = 0usize;

        for (_, sk) in eligible {
            let cost = sk.summary.estimated_tokens;
            if used.saturating_add(cost) <= budget_tokens {
                used += cost;
                selected.push(sk.summary.clone());
            } else {
                omitted_skills.push(sk.manifest.name.clone());
            }
        }

        SkillCatalogSelection {
            estimator: "chars_div_4".into(),
            budget_tokens,
            estimated_tokens_used: used,
            selected,
            omitted_skills,
        }
    }

    /// Loads full `SKILL.md` instructions on demand ONLY when role and capability policy allow.
    pub fn load_skill_body(
        &self,
        role: Role,
        role_profile: &RoleProfile,
        skill_name: &str,
    ) -> Result<&str> {
        let sk = self
            .skills
            .get(skill_name)
            .ok_or_else(|| HarnessError::NotFound(format!("unknown skill '{skill_name}'")))?;
        if !is_skill_eligible_for_role(sk, role, role_profile) {
            return Err(HarnessError::PolicyDenied(format!(
                "skill '{skill_name}' not permitted for role {role}"
            )));
        }
        Ok(&sk.body)
    }
}

fn is_skill_eligible_for_role(sk: &LoadedSkill, role: Role, profile: &RoleProfile) -> bool {
    if !sk.manifest.trusted || !sk.manifest.compatible_roles.contains(&role) {
        return false;
    }
    // God Mode can inspect full approved catalog metadata without requiring specialist write caps.
    if role == Role::GodMode {
        return true;
    }
    // Skill text/manifest can NEVER grant capabilities denied or absent from the role profile.
    for req_cap in &sk.manifest.required_capabilities {
        if profile.denied_capabilities.contains(req_cap)
            || !profile.allowed_capabilities.contains(req_cap)
        {
            return false;
        }
    }
    true
}

fn load_single_skill(canon_root: &Path, dir: &Path) -> Result<LoadedSkill> {
    scan_no_unsafe_entries(canon_root, dir)?;

    let manifest_path = dir.join("skill-manifest.toml");
    let skill_md_path = dir.join("SKILL.md");
    if !manifest_path.is_file() || !skill_md_path.is_file() {
        return Err(HarnessError::Validation(format!(
            "skill directory {} must contain SKILL.md and skill-manifest.toml",
            dir.display()
        )));
    }

    let manifest_raw = fs::read_to_string(&manifest_path)
        .map_err(|e| HarnessError::Io(format!("read manifest: {e}")))?;
    let manifest: SkillManifest = toml::from_str(&manifest_raw).map_err(|e| {
        HarnessError::Validation(format!(
            "invalid skill manifest {}: {e}",
            manifest_path.display()
        ))
    })?;

    if !manifest.trusted {
        return Err(HarnessError::PolicyDenied(format!(
            "untrusted skill '{}' rejected",
            manifest.name
        )));
    }
    validate_skill_name(&manifest.name)?;

    let raw_md = fs::read_to_string(&skill_md_path)
        .map_err(|e| HarnessError::Io(format!("read SKILL.md: {e}")))?;
    let normalized_md = raw_md.replace("\r\n", "\n");
    let actual_sha = Sha256Digest::from_bytes(normalized_md.as_bytes());
    if actual_sha != manifest.skill_md_sha256 {
        return Err(HarnessError::PolicyDenied(format!(
            "skill '{}' hash mismatch: expected {}, got {actual_sha}",
            manifest.name, manifest.skill_md_sha256
        )));
    }

    let (fm_name, fm_desc, body) = parse_frontmatter(&normalized_md)?;
    if fm_name != manifest.name {
        return Err(HarnessError::Validation(format!(
            "frontmatter name '{fm_name}' != manifest name '{}'",
            manifest.name
        )));
    }
    if fm_desc.trim().is_empty() || fm_desc.len() > 1024 {
        return Err(HarnessError::Validation(format!(
            "skill '{}' description length invalid ({})",
            manifest.name,
            fm_desc.len()
        )));
    }

    let est_tokens = (fm_name.len() + fm_desc.len()).div_ceil(4);
    let summary = SkillSummary {
        name: manifest.name.clone(),
        description: fm_desc,
        version: manifest.version.clone(),
        tags: manifest.tags.clone(),
        compatible_roles: manifest.compatible_roles.clone(),
        estimated_tokens: est_tokens.max(1),
        skill_dir: dir.to_path_buf(),
    };

    Ok(LoadedSkill {
        manifest,
        summary,
        body,
    })
}

fn scan_no_unsafe_entries(canon_root: &Path, dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(|e| HarnessError::Io(format!("read_dir: {e}")))? {
        let entry = entry.map_err(|e| HarnessError::Io(format!("dir entry: {e}")))?;
        let p = entry.path();
        let meta = fs::symlink_metadata(&p)
            .map_err(|e| HarnessError::Io(format!("metadata {}: {e}", p.display())))?;
        if meta.file_type().is_symlink() {
            return Err(HarnessError::PolicyDenied(format!(
                "symlink rejected inside skill package: {}",
                p.display()
            )));
        }
        let canon = fs::canonicalize(&p)
            .map_err(|e| HarnessError::Io(format!("canonicalize {}: {e}", p.display())))?;
        if !canon.starts_with(canon_root) {
            return Err(HarnessError::PolicyDenied(format!(
                "skill path escaped root: {}",
                p.display()
            )));
        }
        if meta.is_dir() {
            scan_no_unsafe_entries(canon_root, &p)?;
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            if matches!(
                ext_l.as_str(),
                "sh" | "ps1" | "bat" | "cmd" | "exe" | "js" | "py"
            ) {
                return Err(HarnessError::PolicyDenied(format!(
                    "unapproved executable script rejected in skill package: {}",
                    p.display()
                )));
            }
        }
    }
    Ok(())
}

pub fn validate_skill_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(HarnessError::Validation(format!(
            "skill name length invalid: {name:?}"
        )));
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        return Err(HarnessError::Validation(format!(
            "skill name cannot start/end with '-' or contain '--': {name:?}"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(HarnessError::Validation(format!(
            "skill name must be lowercase a-z, 0-9, or '-': {name:?}"
        )));
    }
    Ok(())
}

fn parse_frontmatter(md: &str) -> Result<(String, String, String)> {
    let rest = md.strip_prefix("---\n").ok_or_else(|| {
        HarnessError::Validation("SKILL.md missing leading '---' frontmatter".into())
    })?;
    let end = rest.find("\n---\n").ok_or_else(|| {
        HarnessError::Validation("SKILL.md missing closing '---' frontmatter".into())
    })?;
    let fm = &rest[..end];
    let body = rest[end + "\n---\n".len()..].to_string();

    let mut name: Option<String> = None;
    let mut desc: Option<String> = None;
    for line in fm.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("name:") {
            name = Some(val.trim().trim_matches('"').trim_matches('\'').to_string());
        } else if let Some(val) = trimmed.strip_prefix("description:") {
            desc = Some(val.trim().trim_matches('"').trim_matches('\'').to_string());
        }
    }

    let name =
        name.ok_or_else(|| HarnessError::Validation("SKILL.md frontmatter missing name".into()))?;
    let desc = desc.ok_or_else(|| {
        HarnessError::Validation("SKILL.md frontmatter missing description".into())
    })?;
    validate_skill_name(&name)?;
    Ok((name, desc, body))
}
