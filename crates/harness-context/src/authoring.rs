use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use harness_core::{Capability, HarnessError, Result, Role, Sha256Digest};

use crate::skills::{SkillManifest, SkillRegistry, validate_skill_name};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldSkillResult {
    pub skill_dir: PathBuf,
    pub skill_md_path: PathBuf,
    pub manifest_path: PathBuf,
    pub sha256: Sha256Digest,
}

/// Scaffolds a vetted `SKILL.md` + `skill-manifest.toml` package and verifies its digest cleanly.
pub fn scaffold_skill_package(
    skills_root: &Path,
    name: &str,
    compatible_roles: BTreeSet<Role>,
    description: &str,
    required_capabilities: BTreeSet<Capability>,
) -> Result<ScaffoldSkillResult> {
    validate_skill_name(name)?;
    if compatible_roles.is_empty() {
        return Err(HarnessError::Validation(
            "skill compatible_roles must not be empty".into(),
        ));
    }
    let clean_desc = description.trim();
    if clean_desc.is_empty() || clean_desc.len() > 1024 || clean_desc.contains('\n') {
        return Err(HarnessError::Validation(
            "skill description must be a non-empty single line <= 1024 chars".into(),
        ));
    }

    let skill_dir = skills_root.join(name);
    fs::create_dir_all(&skill_dir)
        .map_err(|e| HarnessError::Io(format!("create skill dir: {e}")))?;

    let skill_md_content = format!(
        "---\nname: {name}\ndescription: {clean_desc}\n---\n\n# {name}\n\n- Follow all harness role boundaries and scoped tool policies.\n"
    );
    let sha256 = Sha256Digest::from_bytes(skill_md_content.as_bytes());

    let manifest = SkillManifest {
        name: name.to_string(),
        version: "0.1.0".into(),
        provenance: "authored-local".into(),
        skill_md_sha256: sha256.clone(),
        compatible_roles,
        tags: BTreeSet::from(["authored".into()]),
        required_capabilities,
        allowed_resource_paths: Vec::new(),
        trusted: true,
    };

    let manifest_toml = toml::to_string_pretty(&manifest)
        .map_err(|e| HarnessError::Validation(format!("serialize skill manifest: {e}")))?;

    let skill_md_path = skill_dir.join("SKILL.md");
    let manifest_path = skill_dir.join("skill-manifest.toml");
    fs::write(&skill_md_path, skill_md_content.as_bytes())
        .map_err(|e| HarnessError::Io(format!("write SKILL.md: {e}")))?;
    fs::write(&manifest_path, manifest_toml.as_bytes())
        .map_err(|e| HarnessError::Io(format!("write skill-manifest.toml: {e}")))?;

    validate_authored_skill(skills_root, name)?;
    Ok(ScaffoldSkillResult {
        skill_dir,
        skill_md_path,
        manifest_path,
        sha256,
    })
}

pub fn validate_authored_skill(skills_root: &Path, name: &str) -> Result<SkillRegistry> {
    let reg = SkillRegistry::load_from_dir(skills_root)?;
    if !reg.all_summaries().iter().any(|s| s.name == name) {
        return Err(HarnessError::NotFound(format!(
            "authored skill '{name}' missing after load"
        )));
    }
    Ok(reg)
}
