//! Subagent definitions and the policy that keeps a subagent inside its
//! parent's permissions. The `task` tool (`tools/task.rs`) runs them.
//!
//! Where definitions come from, later entries winning by name:
//!
//! 1. Built-in: `explore` (read-only search) and `general` (inherits the
//!    parent's mode and role).
//! 2. One agent per OhMyFAVE specialist role (`back-end`, `front-end`, …),
//!    which runs with that role's write scope.
//! 3. `<agent_dir>/agents/<name>.md`, then the project's
//!    `.ohmyfave/agents/<name>.md` (skipped with `--no-approve`).
//!
//! A definition file is Markdown with frontmatter; the body is appended to
//! the subagent's system prompt:
//!
//! ```text
//! ---
//! name: docs-writer
//! description: Writes and updates documentation
//! tools: read, grep, find, ls, edit, write
//! mode: auto-edit
//! role: front-end
//! model: anthropic/claude-haiku-4-5
//! max-turns: 30
//! ---
//! You write concise, accurate docs. ...
//! ```
//!
//! Definitions are untrusted input (a repository can ship them), so none of
//! their fields can widen access: the child's mode is the stricter of the
//! parent's and the definition's, the tool list can only remove tools, and
//! a role change is allowed only where `child_policy` says so.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::permission::{Mode, RoleProfile};
use crate::resources::frontmatter;
use crate::tools::{Tool, ToolKind};
use crate::types::Usage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSource {
    Builtin,
    Role,
    User,
    Project,
}

impl AgentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Role => "role",
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// One kind of subagent the `task` tool can start.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDef {
    pub name: String,
    pub description: String,
    /// Appended to the subagent's system prompt.
    pub instructions: String,
    /// Most permissive mode this agent may use. `None` inherits the parent's.
    pub mode: Option<Mode>,
    /// Role profile for the subagent. `None` inherits the parent's role.
    pub role: Option<String>,
    /// Tool names the subagent may use. `None` means all of the parent's.
    pub tools: Option<Vec<String>>,
    /// `provider/id` or a model id. `None` uses the parent's model.
    pub model: Option<String>,
    pub max_turns: Option<u32>,
    pub source: AgentSource,
    pub path: Option<PathBuf>,
}

/// Tools the `explore` agent gets. `bash` is limited to read-only commands
/// by plan mode.
pub const EXPLORE_TOOLS: &[&str] = &[
    "read", "search", "code", "git", "grep", "find", "ls", "bash",
];

const EXPLORE_PROMPT: &str = "You are an exploration subagent. Search and read the codebase to answer the question you were given. \
You cannot change files, and bash only runs read-only commands. Start with search mode task, use code for definitions and callers, then read only the ranges that matter; \
run independent searches in the same step. Finish with a concise report: the answer first, then the evidence as path:line \
references. Do not paste whole files.";

const GENERAL_PROMPT: &str = "You are a general-purpose subagent working on one delegated task. Do the task completely within \
your permissions and verify the result with the project's own checks when it has them. Finish with a concise report: what you \
found or changed (with file paths), how you verified it, and anything left open.";

fn role_prompt(role: &RoleProfile) -> String {
    let scope = if role.write_globs.is_empty() {
        "nothing; you are read-only".to_string()
    } else {
        role.write_globs.join(", ")
    };
    format!(
        "You are the {} specialist subagent ({}). You may only change files matching: {scope}. Do the delegated task \
         completely, verify it, and finish with a concise report: changes (file paths), verification, and open issues.",
        role.name, role.description
    )
}

/// `explore`, `general` and one agent per specialist role (God Mode
/// coordinates and is not offered as a subagent).
pub fn builtin_agents() -> Vec<AgentDef> {
    let mut out = vec![
        AgentDef {
            name: "explore".into(),
            description: "Read-only codebase search. Fast, safe to run several in parallel.".into(),
            instructions: EXPLORE_PROMPT.into(),
            mode: Some(Mode::Plan),
            role: None,
            tools: Some(EXPLORE_TOOLS.iter().map(|s| s.to_string()).collect()),
            model: None,
            max_turns: None,
            source: AgentSource::Builtin,
            path: None,
        },
        AgentDef {
            name: "general".into(),
            description: "Multi-step task with the same permissions as you (mode and role).".into(),
            instructions: GENERAL_PROMPT.into(),
            mode: None,
            role: None,
            tools: None,
            model: None,
            max_turns: None,
            source: AgentSource::Builtin,
            path: None,
        },
    ];
    for name in RoleProfile::BUILTIN_NAMES {
        if name == "god-mode" {
            continue;
        }
        let Some(role) = RoleProfile::builtin(name) else {
            continue;
        };
        out.push(AgentDef {
            name: name.into(),
            description: format!("{} role: {}", name, role.description),
            instructions: role_prompt(&role),
            mode: None,
            role: Some(name.into()),
            tools: None,
            model: None,
            max_turns: None,
            source: AgentSource::Role,
            path: None,
        });
    }
    out
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn parse_list(v: &str) -> Vec<String> {
    v.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split([',', ' '])
        .map(|s| s.trim().trim_matches('"').trim_matches('\''))
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Parses one agent file. `Err` explains why the file was skipped.
pub fn parse_agent_file(path: &Path, text: &str, source: AgentSource) -> Result<AgentDef, String> {
    let (fm, body) = frontmatter(text);
    let get = |keys: &[&str]| {
        fm.iter()
            .find(|(k, _)| keys.contains(&k.as_str()))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = get(&["name"]).unwrap_or(stem);
    if !valid_name(&name) {
        return Err(format!(
            "invalid agent name '{name}' (use lowercase letters, digits, '-' and '_')"
        ));
    }
    let mode = match get(&["mode", "permission-mode", "permissionMode"]) {
        // An unknown mode is rejected instead of ignored: ignoring it would
        // give the agent the parent's (possibly wider) mode.
        Some(m) => Some(Mode::parse(&m).map_err(|e| e.to_string())?),
        None => None,
    };
    let role = get(&["role"]).filter(|r| r != "inherit");
    if let Some(r) = &role
        && !(r == "none" || valid_name(r))
    {
        return Err(format!("invalid role '{r}'"));
    }
    let max_turns = match get(&["max-turns", "maxTurns", "max_turns"]) {
        Some(v) => Some(
            v.parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("max-turns must be a positive number, got '{v}'"))?,
        ),
        None => None,
    };
    let instructions = body.trim().to_string();
    let description = get(&["description"]).unwrap_or_else(|| {
        instructions
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("Custom subagent")
            .chars()
            .take(160)
            .collect()
    });
    Ok(AgentDef {
        name,
        description,
        instructions,
        mode,
        role,
        tools: get(&["tools"]).map(|t| parse_list(&t)),
        model: get(&["model"]),
        max_turns,
        source,
        path: Some(path.to_path_buf()),
    })
}

/// Built-in and role agents, then user and project files. Returns the
/// definitions and one warning per skipped file.
pub fn load_agents(
    agent_dir: &Path,
    cwd: &Path,
    include_project: bool,
) -> (Vec<AgentDef>, Vec<String>) {
    let mut defs = builtin_agents();
    let mut warnings = Vec::new();
    let mut dirs = vec![(agent_dir.join("agents"), AgentSource::User)];
    if include_project {
        dirs.push((
            crate::settings::project_dir(cwd).join("agents"),
            AgentSource::Project,
        ));
    }
    for (dir, source) in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "md") && p.is_file())
            .collect();
        paths.sort();
        for p in paths {
            let parsed = std::fs::read_to_string(&p)
                .map_err(|e| e.to_string())
                .and_then(|text| parse_agent_file(&p, &text, source));
            match parsed {
                Ok(def) => {
                    defs.retain(|d| d.name != def.name);
                    defs.push(def);
                }
                Err(e) => warnings.push(format!("{}: {e}", p.display())),
            }
        }
    }
    (defs, warnings)
}

/// Mode and role a subagent runs with.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildPolicy {
    pub mode: Mode,
    pub role: Option<RoleProfile>,
}

/// Decides the subagent's mode and role from the parent's.
///
/// - Mode: the stricter of the parent's mode and the definition's.
/// - Role: a definition without a role inherits the parent's. A parent
///   without a role (an unrestricted operator session) may start any role,
///   which only narrows access. A God Mode parent may start any specialist
///   role: that is how God Mode coordinates without writing code itself.
///   Any other role may only start subagents in its own role.
pub fn child_policy(
    parent_mode: Mode,
    parent_role: Option<&RoleProfile>,
    def: &AgentDef,
    cwd: &Path,
) -> Result<ChildPolicy, String> {
    let mode = match def.mode {
        Some(m) if m.permissiveness() < parent_mode.permissiveness() => m,
        _ => parent_mode,
    };
    let wanted = def.role.as_deref().filter(|r| *r != "none");
    let role = match (wanted, parent_role) {
        (Some("god-mode"), _) => {
            return Err("god-mode coordinates and cannot be started as a subagent".into());
        }
        (None, p) => p.cloned(),
        (Some(r), Some(p)) if p.name == r => Some(p.clone()),
        (Some(r), None) => Some(load_role(r, cwd)?),
        (Some(r), Some(p)) if p.name == "god-mode" => Some(load_role(r, cwd)?),
        (Some(r), Some(p)) => {
            return Err(format!(
                "the {} role cannot start a {r} subagent; only god-mode or a session without a role can delegate to another role",
                p.name
            ));
        }
    };
    Ok(ChildPolicy { mode, role })
}

fn load_role(name: &str, cwd: &Path) -> Result<RoleProfile, String> {
    RoleProfile::load(name, cwd).ok_or_else(|| format!("unknown role '{name}'"))
}

/// The parent's tools a subagent gets: never `task` (no nesting), only the
/// definition's tools when it lists them, and no file-changing tools in
/// plan mode (they would be denied anyway).
pub fn child_tools(parent: &[Arc<dyn Tool>], def: &AgentDef, mode: Mode) -> Vec<Arc<dyn Tool>> {
    parent
        .iter()
        .filter(|t| t.kind() != ToolKind::Delegate)
        // The parent's tool_search is bound to the parent's tool set.
        .filter(|t| t.name() != "tool_search")
        .filter(|t| {
            def.tools
                .as_ref()
                .is_none_or(|names| names.iter().any(|n| n == t.name()))
        })
        .filter(|t| mode != Mode::Plan || t.kind() != ToolKind::Edit)
        .cloned()
        .collect()
}

/// Model usage a subagent reported in its tool result details.
pub fn subagent_usage(details: Option<&Value>) -> Option<Usage> {
    let d = details?;
    let u = d
        .get("subagent")
        .or_else(|| d.get("parallel"))?
        .get("usage")?;
    serde_json::from_value(u.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(mode: Option<Mode>, role: Option<&str>) -> AgentDef {
        AgentDef {
            name: "t".into(),
            description: String::new(),
            instructions: String::new(),
            mode,
            role: role.map(String::from),
            tools: None,
            model: None,
            max_turns: None,
            source: AgentSource::Builtin,
            path: None,
        }
    }

    fn role(name: &str) -> RoleProfile {
        RoleProfile::builtin(name).unwrap()
    }

    #[test]
    fn child_mode_is_never_looser_than_the_parent() {
        let cwd = std::env::temp_dir();
        for parent in Mode::ALL {
            for wanted in Mode::ALL {
                let p = child_policy(parent, None, &def(Some(wanted), None), &cwd).unwrap();
                assert!(p.mode.permissiveness() <= parent.permissiveness());
                assert!(p.mode.permissiveness() <= wanted.permissiveness());
            }
            let inherit = child_policy(parent, None, &def(None, None), &cwd).unwrap();
            assert_eq!(inherit.mode, parent);
        }
    }

    #[test]
    fn role_changes_follow_the_delegation_rules() {
        let cwd = std::env::temp_dir();
        let be = role("back-end");
        let gm = role("god-mode");
        // Inherit.
        let p = child_policy(Mode::Ask, Some(&be), &def(None, None), &cwd).unwrap();
        assert_eq!(p.role.unwrap().name, "back-end");
        // Same role.
        assert!(child_policy(Mode::Ask, Some(&be), &def(None, Some("back-end")), &cwd).is_ok());
        // A specialist cannot switch to another role.
        let e =
            child_policy(Mode::Ask, Some(&be), &def(None, Some("front-end")), &cwd).unwrap_err();
        assert!(e.contains("cannot start a front-end subagent"), "{e}");
        // God Mode delegates to specialists; an unrestricted session may narrow.
        let p = child_policy(Mode::Ask, Some(&gm), &def(None, Some("front-end")), &cwd).unwrap();
        assert_eq!(p.role.unwrap().write_globs, role("front-end").write_globs);
        assert!(child_policy(Mode::Ask, None, &def(None, Some("testing")), &cwd).is_ok());
        // Nobody can start God Mode as a subagent, and unknown roles fail closed.
        assert!(child_policy(Mode::Ask, None, &def(None, Some("god-mode")), &cwd).is_err());
        assert!(child_policy(Mode::Ask, Some(&gm), &def(None, Some("god-mode")), &cwd).is_err());
        assert!(child_policy(Mode::Ask, None, &def(None, Some("no-such-role")), &cwd).is_err());
        // God Mode's explore/general subagents inherit its read-only role.
        let p = child_policy(Mode::Ask, Some(&gm), &def(None, None), &cwd).unwrap();
        assert!(p.role.unwrap().write_globs.is_empty());
        // `none` means inherit, not "drop the role".
        let p = child_policy(Mode::Ask, Some(&be), &def(None, Some("none")), &cwd).unwrap();
        assert_eq!(p.role.unwrap().name, "back-end");
    }

    #[test]
    fn agent_files_parse_and_bad_ones_are_rejected() {
        let p = Path::new("/x/agents/docs.md");
        let d = parse_agent_file(
            p,
            "---\ndescription: Docs\ntools: read, grep, edit\nmode: plan\nrole: front-end\nmax-turns: 12\nmodel: openai/gpt-5\n---\nWrite docs.\n",
            AgentSource::Project,
        )
        .unwrap();
        assert_eq!(d.name, "docs");
        assert_eq!(d.tools.as_deref().unwrap(), ["read", "grep", "edit"]);
        assert_eq!(d.mode, Some(Mode::Plan));
        assert_eq!(d.role.as_deref(), Some("front-end"));
        assert_eq!(d.max_turns, Some(12));
        assert_eq!(d.model.as_deref(), Some("openai/gpt-5"));
        assert_eq!(d.instructions, "Write docs.");
        let list = parse_agent_file(p, "---\ntools: [read, \"ls\"]\n---\nx", AgentSource::User);
        assert_eq!(list.unwrap().tools.unwrap(), ["read", "ls"]);
        for bad in [
            "---\nmode: plann\n---\nx",
            "---\nname: Bad Name\n---\nx",
            "---\nmax-turns: 0\n---\nx",
            "---\nrole: ../../etc\n---\nx",
        ] {
            assert!(
                parse_agent_file(p, bad, AgentSource::Project).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn project_files_override_builtins_and_report_bad_files() {
        let base =
            std::env::temp_dir().join(format!("ohmyfave-agents-{}", uuid::Uuid::new_v4().simple()));
        let global = base.join("global");
        let cwd = base.join("ws");
        std::fs::create_dir_all(global.join("agents")).unwrap();
        std::fs::create_dir_all(cwd.join(".ohmyfave/agents")).unwrap();
        std::fs::write(global.join("agents/helper.md"), "Helps.").unwrap();
        std::fs::write(
            cwd.join(".ohmyfave/agents/explore.md"),
            "---\ndescription: Project explore\nmode: yolo\n---\nFind things.",
        )
        .unwrap();
        std::fs::write(
            cwd.join(".ohmyfave/agents/broken.md"),
            "---\nmode: x\n---\n",
        )
        .unwrap();
        let (defs, warnings) = load_agents(&global, &cwd, true);
        let explore = defs.iter().find(|d| d.name == "explore").unwrap();
        assert_eq!(explore.source, AgentSource::Project);
        assert_eq!(explore.mode, Some(Mode::Yolo));
        assert!(
            defs.iter()
                .any(|d| d.name == "helper" && d.source == AgentSource::User)
        );
        assert!(
            defs.iter()
                .any(|d| d.name == "back-end" && d.source == AgentSource::Role)
        );
        assert!(!defs.iter().any(|d| d.name == "god-mode"));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        // Even a project "yolo" explore agent stays at the parent's mode.
        let p = child_policy(Mode::Ask, None, explore, &cwd).unwrap();
        assert_eq!(p.mode, Mode::Ask);
        let (defs, _) = load_agents(&global, &cwd, false);
        assert_eq!(
            defs.iter().find(|d| d.name == "explore").unwrap().source,
            AgentSource::Builtin,
            "--no-approve ignores project agents"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn child_tools_drop_task_and_respect_lists_and_plan_mode() {
        struct FakeTask;
        impl Tool for FakeTask {
            fn name(&self) -> &'static str {
                "task"
            }
            fn description(&self) -> String {
                String::new()
            }
            fn parameters(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            fn kind(&self) -> ToolKind {
                ToolKind::Delegate
            }
            fn summary(&self, _: &Value) -> String {
                String::new()
            }
            fn execute<'a>(
                &'a self,
                _: Value,
                _: &'a crate::tools::ToolContext,
                _: &'a crate::AbortSignal,
                _: crate::tools::Progress<'a>,
            ) -> crate::provider::BoxFuture<'a, crate::tools::ToolOutput> {
                Box::pin(async { crate::tools::ToolOutput::text("") })
            }
        }
        let mut tools = crate::tools::builtin_tools();
        tools.push(Arc::new(FakeTask));
        let explore = &builtin_agents()[0];
        let names = |v: Vec<Arc<dyn Tool>>| v.iter().map(|t| t.name()).collect::<Vec<_>>();
        let got = names(child_tools(&tools, explore, Mode::Plan));
        assert!(got.iter().all(|n| EXPLORE_TOOLS.contains(n)), "{got:?}");
        let general = &builtin_agents()[1];
        let got = names(child_tools(&tools, general, Mode::Plan));
        assert!(!got.contains(&"edit") && !got.contains(&"write"));
        let got = names(child_tools(&tools, general, Mode::Ask));
        assert!(got.contains(&"edit"));
        assert!(!got.contains(&"task"));
    }

    #[test]
    fn usage_round_trips_through_details() {
        let u = Usage {
            input: 10,
            output: 5,
            total_tokens: 15,
            ..Default::default()
        };
        let d = serde_json::json!({"subagent": {"usage": u}});
        assert_eq!(subagent_usage(Some(&d)), Some(u));
        assert_eq!(
            subagent_usage(Some(&serde_json::json!({"diff": "x"}))),
            None
        );
        assert_eq!(subagent_usage(None), None);
    }
}
