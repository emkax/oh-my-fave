//! Skills (`<dir>/<name>/SKILL.md` with YAML-style frontmatter) and
//! prompt templates (`<dir>/<name>.md`), loaded from the global agent dir
//! and the project's `.ohmyfave/` folder (project entries win).
//!
//! Templates expand `$ARGUMENTS` / `$@` (all arguments) and `$1`..`$9`
//! (positional arguments); without placeholders the arguments are appended.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Path to SKILL.md.
    pub path: PathBuf,
    /// Optional role allowlist parsed from `skill-manifest.toml`. Empty means unrestricted.
    pub compatible_roles: Vec<String>,
}

impl Skill {
    pub fn is_compatible_with(&self, role: Option<&str>) -> bool {
        match role {
            None | Some("") | Some("none") | Some("god-mode") => true,
            Some(r) => {
                self.compatible_roles.is_empty() || self.compatible_roles.iter().any(|c| c == r)
            }
        }
    }
}

/// Parses `compatible_roles = ["role-a", "role-b"]` from `skill-manifest.toml` without extra deps.
fn read_manifest_roles(skill_dir: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(skill_dir.join("skill-manifest.toml")) else {
        return Vec::new();
    };
    for raw in text.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("compatible_roles") else {
            continue;
        };
        let Some(val) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let Some(inner) = val
            .trim()
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
        else {
            continue;
        };
        return inner
            .split(',')
            .map(|item| item.trim().trim_matches('"').trim_matches('\'').to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    Vec::new()
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromptTemplate {
    pub name: String,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
}

/// Splits `---\nkey: value\n---\nbody` into (key/value pairs, body).
pub fn frontmatter(text: &str) -> (Vec<(String, String)>, String) {
    let t = text.trim_start_matches('\u{feff}');
    let Some(rest) = t
        .strip_prefix("---\n")
        .or_else(|| t.strip_prefix("---\r\n"))
    else {
        return (Vec::new(), t.to_string());
    };
    let Some(end) = rest.find("\n---") else {
        return (Vec::new(), t.to_string());
    };
    let head = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']).to_string();
    let pairs = head
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((
                k.trim().to_string(),
                v.trim().trim_matches('"').trim_matches('\'').to_string(),
            ))
        })
        .collect();
    (pairs, body)
}

fn get(pairs: &[(String, String)], key: &str) -> Option<String> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
}

fn first_paragraph(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

pub fn load_skills(dirs: &[PathBuf]) -> Vec<Skill> {
    let mut out: Vec<Skill> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("SKILL.md"))
            .filter(|p| p.is_file())
            .collect();
        paths.sort();
        for p in paths {
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue;
            };
            let (fm, body) = frontmatter(&text);
            let folder = p
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let compatible_roles = p.parent().map(read_manifest_roles).unwrap_or_default();
            let skill = Skill {
                name: get(&fm, "name").unwrap_or(folder),
                description: get(&fm, "description").unwrap_or_else(|| first_paragraph(&body)),
                path: p.clone(),
                compatible_roles,
            };
            out.retain(|s| s.name != skill.name);
            out.push(skill);
        }
    }
    out
}

pub fn load_templates(dirs: &[PathBuf]) -> Vec<PromptTemplate> {
    let mut out: Vec<PromptTemplate> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "md"))
            .collect();
        paths.sort();
        for p in paths {
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue;
            };
            let (fm, body) = frontmatter(&text);
            let name = p
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let t = PromptTemplate {
                description: get(&fm, "description").unwrap_or_else(|| first_paragraph(&body)),
                name,
                body,
                path: p.clone(),
            };
            out.retain(|x| x.name != t.name);
            out.push(t);
        }
    }
    out
}

/// Splits arguments like a shell: whitespace-separated, quotes group words.
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (_, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn expand_template(body: &str, args: &str) -> String {
    let parts = split_args(args);
    let has_placeholder = body.contains("$ARGUMENTS")
        || body.contains("$@")
        || (1..=9).any(|n| body.contains(&format!("${n}")));
    if !has_placeholder {
        return if args.trim().is_empty() {
            body.to_string()
        } else {
            format!("{}\n\n{}", body.trim_end(), args.trim())
        };
    }
    let mut out = body
        .replace("$ARGUMENTS", args.trim())
        .replace("$@", args.trim());
    for n in (1..=9).rev() {
        out = out.replace(
            &format!("${n}"),
            parts.get(n - 1).map(String::as_str).unwrap_or(""),
        );
    }
    out
}

pub fn resource_dirs(agent_dir: &Path, cwd: &Path, kind: &str) -> Vec<PathBuf> {
    if kind == "skills" {
        vec![
            agent_dir.join(kind),
            cwd.join("skills"),
            crate::settings::project_dir(cwd).join(kind),
        ]
    } else {
        vec![
            agent_dir.join(kind),
            crate::settings::project_dir(cwd).join(kind),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_skills_and_templates_with_project_override() {
        let base =
            std::env::temp_dir().join(format!("ohmyfave-res-{}", uuid::Uuid::new_v4().simple()));
        let g = base.join("global");
        let p = base.join("project");
        let w = |path: PathBuf, s: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, s).unwrap();
        };
        w(
            g.join("skills/review/SKILL.md"),
            "---\nname: code-review\ndescription: Review diffs\n---\n# Review\nsteps",
        );
        w(
            g.join("skills/plain/SKILL.md"),
            "# Plain\n\nFirst paragraph describes it.",
        );
        w(
            p.join("skills/review2/SKILL.md"),
            "---\nname: code-review\ndescription: Project review rules\n---\nbody",
        );
        w(
            g.join("prompts/fix.md"),
            "---\ndescription: Fix an issue\n---\nFix issue $1 in $2. Context: $ARGUMENTS",
        );
        w(p.join("prompts/fix.md"), "Project fix for $1");
        w(g.join("prompts/explain.md"), "Explain this code.");
        let skills = load_skills(&[g.join("skills"), p.join("skills")]);
        let names: Vec<(&str, &str)> = skills
            .iter()
            .map(|s| (s.name.as_str(), s.description.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("plain", "First paragraph describes it."),
                ("code-review", "Project review rules")
            ]
        );
        // Skill with skill-manifest.toml compatible_roles filters cleanly by role.
        w(
            p.join("skills/be-only/SKILL.md"),
            "---\nname: be-only\ndescription: Backend skill\n---\nbody",
        );
        w(
            p.join("skills/be-only/skill-manifest.toml"),
            "name = \"be-only\"\ncompatible_roles = [\"back-end\", \"god-mode\"]\n",
        );
        let filtered = load_skills(&[p.join("skills")]);
        let be = filtered.iter().find(|s| s.name == "be-only").unwrap();
        assert!(be.is_compatible_with(Some("back-end")));
        assert!(be.is_compatible_with(Some("god-mode")));
        assert!(be.is_compatible_with(None));
        assert!(!be.is_compatible_with(Some("front-end")));
        let t = load_templates(&[g.join("prompts"), p.join("prompts")]);
        assert_eq!(
            t.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            ["explain", "fix"]
        );
        assert_eq!(expand_template(&t[1].body, "42"), "Project fix for 42");
        assert_eq!(
            expand_template(
                "Fix issue $1 in $2. Context: $ARGUMENTS",
                "42 \"src/a b.rs\""
            ),
            "Fix issue 42 in src/a b.rs. Context: 42 \"src/a b.rs\""
        );
        assert_eq!(
            expand_template("Explain this code.", "main.rs"),
            "Explain this code.\n\nmain.rs"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn resource_dirs_loads_repo_skills_with_project_override() {
        let base = std::env::temp_dir().join(format!(
            "ohmyfave-res-dirs-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let global = base.join("global");
        let cwd = base.join("workspace");
        let write = |path: PathBuf, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write(
            cwd.join("skills/alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Repo skill\n---\nbody",
        );
        write(
            cwd.join(".ohmyfave/skills/alpha-override/SKILL.md"),
            "---\nname: alpha\ndescription: Project override\n---\nbody",
        );
        let dirs = resource_dirs(&global, &cwd, "skills");
        let loaded = load_skills(&dirs);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "alpha");
        assert_eq!(loaded[0].description, "Project override");
        let _ = std::fs::remove_dir_all(base);
    }
}
