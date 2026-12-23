//! System prompt assembly: base instructions, tool guidelines, project
//! context files (`AGENTS.md` / `CLAUDE.md` from the global agent dir and
//! from every folder between the git root and the working directory),
//! the skills index and environment facts.

use std::path::{Path, PathBuf};

use crate::permission::{Mode, RoleProfile};
use crate::resources::Skill;
use crate::types::ToolSpec;

pub const CONTEXT_FILE_NAMES: &[&str] = &["AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];
const MAX_CONTEXT_FILE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct ContextFile {
    pub path: PathBuf,
    pub content: String,
}

fn git_root(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

fn read_context(dir: &Path) -> Option<ContextFile> {
    // At most one file per folder; AGENTS.md wins over CLAUDE.md.
    CONTEXT_FILE_NAMES.iter().find_map(|name| {
        let p = dir.join(name);
        let text = std::fs::read_to_string(&p).ok()?;
        let text = if text.len() > MAX_CONTEXT_FILE_BYTES {
            let mut end = MAX_CONTEXT_FILE_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}\n\n[truncated: file is larger than 64 KB]", &text[..end])
        } else {
            text
        };
        Some(ContextFile {
            path: p,
            content: text,
        })
    })
}

/// Global file first, then folders from the git root (or cwd) down to cwd.
pub fn load_context_files(agent_dir: &Path, cwd: &Path) -> Vec<ContextFile> {
    let mut out = Vec::new();
    if let Some(f) = read_context(agent_dir) {
        out.push(f);
    }
    let top = git_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    let mut chain = Vec::new();
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        chain.push(d.to_path_buf());
        if d == top {
            break;
        }
        dir = d.parent();
    }
    for d in chain.into_iter().rev() {
        if let Some(f) = read_context(&d)
            && !out.iter().any(|o: &ContextFile| o.path == f.path)
        {
            out.push(f);
        }
    }
    out
}

pub struct PromptInputs<'a> {
    pub cwd: &'a Path,
    pub tools: &'a [ToolSpec],
    pub context_files: &'a [ContextFile],
    pub skills: &'a [Skill],
    pub mode: Mode,
    pub role: Option<&'a RoleProfile>,
    /// Replaces the base instructions entirely (`--system-prompt`).
    pub custom: Option<&'a str>,
    /// Appended at the end (`--append-system-prompt`).
    pub append: Option<&'a str>,
    /// Compact token-budgeted workspace folder navigation map.
    pub folder_map: Option<&'a str>,
    pub model_name: &'a str,
    /// One line per deferred tool (dynamic loading); empty when every
    /// tool's schema is sent.
    pub deferred: &'a str,
}

const BASE: &str = "You are OhMyFAVE, an expert software engineering agent working in the user's project through tools. \
You read code before changing it, make focused changes that match the existing style, and verify your work by running the \
project's own checks when that is possible.";

const GUIDELINES: &str = "Guidelines:
- Before changing code, run search with mode task and the task description. It returns the relevant files, the line ranges to read, the tests that cover them and the AGENTS.md files that apply. Read only those ranges; do not read whole directories or the whole repository.
- Use search, read, grep, find and ls to explore; do not use cat, grep or find in bash for that.
- Read a file before editing it. Use edit for targeted changes (copy oldText exactly, including indentation) and write only for new files or full rewrites.
- Keep changes minimal and scoped to the request. Do not reformat unrelated code or add features nobody asked for.
- After changes, run diagnostics on the files you changed, then verify (it runs the tests that cover the change and the full suite) and fix what you broke. When you finish after changing files, the harness runs verify itself and sends failures back to you; you are done only when it passes.
- For tasks with three or more steps, keep a todo list with the todo tool and update it as you go.
- A tool call that is denied or declined is final: do not retry it; choose another approach or ask the user.
- Never read or print secrets (.env files, keys, tokens) and never commit, push, publish or deploy unless the user explicitly asks.
- When you are done, reply with a short summary of what you changed and how you verified it, citing file paths.";

pub fn build_system_prompt(i: &PromptInputs<'_>) -> String {
    let mut out = String::new();
    out.push_str(i.custom.unwrap_or(BASE));
    out.push_str("\n\n");
    if i.custom.is_none() {
        out.push_str(GUIDELINES);
        out.push_str("\n\n");
    }
    out.push_str("Available tools:\n");
    for t in i.tools {
        let first = t.description.split(". ").next().unwrap_or(&t.description);
        out.push_str(&format!("- {}: {}\n", t.name, first.trim_end_matches('.')));
    }
    if !i.deferred.trim().is_empty() {
        out.push_str("\nMore tools (not loaded yet; call one directly or load it with tool_search, and it stays loaded):\n");
        out.push_str(i.deferred.trim_end());
        out.push('\n');
    }
    out.push_str(&format!(
        "\nPermission mode: {} ({}).\n",
        i.mode.as_str(),
        i.mode.describe()
    ));
    if let Some(r) = i.role {
        let scope = if r.write_globs.is_empty() {
            "nothing (read-only)".into()
        } else {
            r.write_globs.join(", ")
        };
        out.push_str(&format!(
            "Role: {} ({}). You may only change files matching: {scope}.\n",
            r.name, r.description
        ));
    }
    if !i.context_files.is_empty() {
        out.push_str("\n# Project context\nInstructions from context files. Follow them; more specific (deeper) files win on conflicts.\n");
        for f in i.context_files {
            out.push_str(&format!(
                "\n## {}\n\n{}\n",
                f.path.display(),
                f.content.trim_end()
            ));
        }
    }
    if !i.skills.is_empty() {
        out.push_str("\n# Skills\nSpecialized instructions are available. When a task matches a skill, read its SKILL.md with the read tool first and follow it.\n<skills>\n");
        for s in i.skills {
            out.push_str(&format!(
                "- {} ({}): {}\n",
                s.name,
                s.path.display(),
                s.description
            ));
        }
        out.push_str("</skills>\n");
    }
    if let Some(map) = i.folder_map
        && !map.trim().is_empty()
    {
        out.push_str(
            "\n# Workspace Map\nRead a folder's `.md` guide before diving into files; update or add `README.md` when creating/reorganizing folders.\n",
        );
        out.push_str(map);
        if !map.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&format!(
        "\n# Environment\n- Working directory: {}\n- Platform: {} {}\n- Date: {}\n- Model: {}\n",
        i.cwd.display(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        chrono::Local::now().format("%Y-%m-%d"),
        i.model_name
    ));
    if let Some(a) = i.append {
        out.push('\n');
        out.push_str(a);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_global_and_nested_context_files_in_order() {
        let base =
            std::env::temp_dir().join(format!("ohmyfave-ctx-{}", uuid::Uuid::new_v4().simple()));
        let agent = base.join("agent");
        let repo = base.join("repo");
        let sub = repo.join("crates/core");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(agent.join("AGENTS.md"), "global rules").unwrap();
        std::fs::write(repo.join("AGENTS.md"), "repo rules").unwrap();
        std::fs::write(repo.join("CLAUDE.md"), "ignored: AGENTS.md wins").unwrap();
        std::fs::write(sub.join("CLAUDE.md"), "crate rules").unwrap();
        std::fs::write(base.join("AGENTS.md"), "outside the repo, not loaded").unwrap();
        let files = load_context_files(&agent, &sub);
        let texts: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(texts, ["global rules", "repo rules", "crate rules"]);

        let tools = vec![ToolSpec {
            name: "read".into(),
            description: "Read a file. More detail.".into(),
            parameters: serde_json::json!({}),
        }];
        let prompt = build_system_prompt(&PromptInputs {
            cwd: &sub,
            tools: &tools,
            context_files: &files,
            skills: &[],
            mode: Mode::Plan,
            role: RoleProfile::builtin("reviewer").as_ref(),
            custom: None,
            append: Some("Extra rule."),
            folder_map: None,
            model_name: "Test",
            deferred: "",
        });
        assert!(prompt.contains("- read: Read a file\n"));
        assert!(prompt.contains("Permission mode: plan (read-only"));
        assert!(prompt.contains("Role: reviewer"));
        assert!(prompt.find("repo rules").unwrap() < prompt.find("crate rules").unwrap());
        assert!(prompt.trim_end().ends_with("Extra rule."));
        let _ = std::fs::remove_dir_all(base);
    }
}
