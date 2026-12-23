//! Settings, directories and credentials.
//!
//! Global files live in `$OHMYFAVE_AGENT_DIR` (default `~/.ohmyfave/agent`):
//! `settings.json`, `models.json`, `auth.json`, `AGENTS.md`, `skills/`,
//! `prompts/` and `sessions/`. A project can override settings in
//! `<cwd>/.ohmyfave/settings.json` and add `skills/` and `prompts/` there.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AgentError, Result};
use crate::model::{ModelRegistry, ThinkingLevel};
use crate::permission::Mode;

pub fn agent_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OHMYFAVE_AGENT_DIR") {
        return PathBuf::from(dir);
    }
    home_dir().join(".ohmyfave").join("agent")
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn project_dir(cwd: &Path) -> PathBuf {
    cwd.join(".ohmyfave")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueMode {
    All,
    #[default]
    OneAtATime,
}

impl QueueMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::OneAtATime => "one-at-a-time",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactionSettings {
    pub enabled: bool,
    /// Compact when context tokens exceed `contextWindow - reserveTokens`.
    pub reserve_tokens: u32,
    /// Recent context kept verbatim after compaction.
    pub keep_recent_tokens: u32,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: 16_384,
            keep_recent_tokens: 20_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RetrySettings {
    pub enabled: bool,
    pub max_retries: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetrySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: 3,
            base_delay_ms: 2000,
            max_delay_ms: 60_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentSettings {
    /// Offer the `task` tool.
    pub enabled: bool,
    /// Subagents that may run at the same time (1–16).
    pub max_parallel: usize,
    /// Turn budget per subagent, capped by `maxTurns`.
    pub max_turns: u32,
}

impl Default for SubagentSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_parallel: 4,
            max_turns: 40,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub default_provider: Option<String>,
    pub default_model: Option<String>,
    pub default_thinking_level: ThinkingLevel,
    pub permission_mode: Mode,
    pub max_turns: u32,
    pub compaction: CompactionSettings,
    pub retry: RetrySettings,
    pub steering_mode: QueueMode,
    pub follow_up_mode: QueueMode,
    /// Shell for the bash tool. Default: bash, else sh.
    pub shell_path: Option<String>,
    /// Extra directories the agent may read and write besides the workspace.
    pub allowed_dirs: Vec<PathBuf>,
    /// Show thinking blocks in the TUI.
    pub show_thinking: bool,
    pub subagents: SubagentSettings,
    /// Language servers for `diagnostics` and `code`. Read from the global
    /// settings file only: a repository must not choose programs to run.
    pub lsp: crate::lsp::LspSettings,
    /// Dynamic tool loading.
    pub tools: crate::tools::loading::LoadingSettings,
    /// Timeouts, retries and output limits around tool calls.
    pub engine: crate::tools::engine::EngineSettings,
    /// Token budget: observation masking, dedupe, task-state recitation.
    pub context: crate::budget::ContextSettings,
    /// Verify changes before a run may finish.
    pub verify: crate::verify::VerifySettings,
    /// Loop detection, progress checks and run budgets.
    pub stop: crate::stop::StopSettings,
    /// Model routing by task class, fallback chains, provider health.
    pub router: crate::router::RouterSettings,
    /// The `parallel` tool: workers, quotas, isolation.
    pub parallel: crate::parallel::ParallelSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_provider: None,
            default_model: None,
            default_thinking_level: ThinkingLevel::Off,
            permission_mode: Mode::Ask,
            max_turns: 200,
            compaction: CompactionSettings::default(),
            retry: RetrySettings::default(),
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
            shell_path: None,
            allowed_dirs: Vec::new(),
            show_thinking: true,
            subagents: SubagentSettings::default(),
            lsp: crate::lsp::LspSettings::default(),
            tools: crate::tools::loading::LoadingSettings::default(),
            engine: crate::tools::engine::EngineSettings::default(),
            context: crate::budget::ContextSettings::default(),
            verify: crate::verify::VerifySettings::default(),
            stop: crate::stop::StopSettings::default(),
            router: crate::router::RouterSettings::default(),
            parallel: crate::parallel::ParallelSettings::default(),
        }
    }
}

/// Deep-merges JSON objects; `overlay` wins.
fn merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k).or_insert(Value::Null), v);
            }
        }
        (slot, v) => *slot = v,
    }
}

impl Settings {
    /// Defaults, then global settings, then project settings.
    ///
    /// A project's `.ohmyfave/settings.json` ships with the repository, so it
    /// is not trusted to loosen the permission gate: it may only make
    /// `permissionMode` stricter, and `allowedDirs` / `shellPath` are read from
    /// the global file only. For the same reason it cannot choose router
    /// models (`router.profiles`) and may only lower `router.sessionMaxCostUsd`
    /// and the `parallel` worker count and quotas.
    pub fn load(agent_dir: &Path, cwd: &Path) -> Result<Self> {
        let mut value = serde_json::to_value(Self::default())?;
        for (path, project) in [
            (agent_dir.join("settings.json"), false),
            (project_dir(cwd).join("settings.json"), true),
        ] {
            if !path.exists() {
                continue;
            }
            let text = std::fs::read_to_string(&path)?;
            let mut overlay: Value = serde_json::from_str(&text)
                .map_err(|e| AgentError::Config(format!("{}: {e}", path.display())))?;
            if project && let Value::Object(o) = &mut overlay {
                o.remove("allowedDirs");
                o.remove("shellPath");
                o.remove("lsp");
                let current: Mode = value
                    .get("permissionMode")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let wanted: Option<Mode> = o
                    .get("permissionMode")
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                if wanted.is_none_or(|m| m.permissiveness() > current.permissiveness()) {
                    o.remove("permissionMode");
                }
                if let Some(Value::Object(p)) = o.get_mut("parallel") {
                    for key in [
                        "maxWorkers",
                        "maxTasks",
                        "workerMaxTurns",
                        "workerMaxTokens",
                        "workerMaxCostUsd",
                        "workerMaxWallSecs",
                        "batchMaxTokens",
                    ] {
                        let cap = value["parallel"][key].as_f64();
                        let wanted = p.get(key).and_then(Value::as_f64);
                        // Unset (null) means unlimited: only a lower number is kept.
                        if wanted.is_none_or(|w| w <= 0.0 || cap.is_some_and(|c| w > c)) {
                            p.remove(key);
                        }
                    }
                }
                if let Some(Value::Object(r)) = o.get_mut("router") {
                    r.remove("profiles");
                    let cap = value["router"]["sessionMaxCostUsd"].as_f64();
                    let wanted = r.get("sessionMaxCostUsd").and_then(Value::as_f64);
                    if wanted.is_none_or(|w| w <= 0.0 || cap.is_some_and(|c| w > c)) {
                        r.remove("sessionMaxCostUsd");
                    }
                }
            }
            merge(&mut value, overlay);
        }
        serde_json::from_value(value).map_err(|e| AgentError::Config(format!("settings: {e}")))
    }

    pub fn save_global(&self, agent_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(agent_dir)?;
        std::fs::write(
            agent_dir.join("settings.json"),
            serde_json::to_string_pretty(self)? + "\n",
        )?;
        Ok(())
    }
}

/// API key or OAuth token for a provider: primary env var, alt env vars, then `auth.json`.
pub fn resolve_api_key(
    registry: &ModelRegistry,
    provider: &str,
    agent_dir: &Path,
) -> Option<String> {
    crate::auth::resolve_auth(registry, provider, agent_dir).secret
}

/// Names of every provider key variable, so tools can strip them from child processes.
pub fn secret_env_names(registry: &ModelRegistry) -> Vec<String> {
    let mut names: Vec<String> = registry
        .providers()
        .iter()
        .flat_map(|p| p.all_api_key_envs().into_iter().map(String::from))
        .collect();
    names.extend(
        [
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "OHMYFAVE_GUI_TOKEN",
            "HARNESS_SESSION_TOKEN",
        ]
        .map(String::from),
    );
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(label: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "ohmyfave-agent-settings-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn project_settings_cannot_choose_router_models_or_raise_the_cap() {
        let root = std::env::temp_dir().join(format!(
            "ohmyfave-router-settings-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let agent = root.join("agent");
        let cwd = root.join("repo");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(project_dir(&cwd)).unwrap();
        std::fs::write(agent.join("settings.json"), r#"{"router":{"sessionMaxCostUsd":5,"profiles":{"fast":["anthropic/claude-haiku-4-5"]}}}"#).unwrap();
        std::fs::write(
            project_dir(&cwd).join("settings.json"),
            r#"{"router":{"sessionMaxCostUsd":50,"profiles":{"fast":["anthropic/claude-opus-4-1"]},"classes":{"simple_edit":"default"}}}"#,
        )
        .unwrap();
        let s = Settings::load(&agent, &cwd).unwrap();
        assert_eq!(
            s.router.session_max_cost_usd,
            Some(5.0),
            "a project cannot raise the cap"
        );
        assert_eq!(
            s.router.profiles[&crate::router::Profile::Fast],
            ["anthropic/claude-haiku-4-5"]
        );
        assert_eq!(
            s.router.classes[&crate::router::TaskClass::SimpleEdit],
            crate::router::Profile::Default
        );
        std::fs::write(
            project_dir(&cwd).join("settings.json"),
            r#"{"router":{"sessionMaxCostUsd":2},"parallel":{"maxWorkers":16,"workerMaxWallSecs":60,"workerMaxTokens":5000,"isolation":"shared"}}"#,
        )
        .unwrap();
        let s = Settings::load(&agent, &cwd).unwrap();
        assert_eq!(
            s.router.session_max_cost_usd,
            Some(2.0),
            "lowering is allowed"
        );
        assert_eq!(
            s.parallel.max_workers, 4,
            "a project cannot raise the worker count"
        );
        assert_eq!(s.parallel.worker_max_wall_secs, Some(60));
        assert_eq!(
            s.parallel.worker_max_tokens,
            Some(5000),
            "adding a limit is stricter, so it is kept"
        );
        assert_eq!(s.parallel.isolation, crate::parallel::Isolation::Shared);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn project_settings_override_global_and_defaults_fill_the_rest() {
        let agent = tmp("agent");
        let cwd = tmp("cwd");
        std::fs::write(
            agent.join("settings.json"),
            r#"{"defaultModel":"gpt-5","compaction":{"reserveTokens":1000},"maxTurns":10}"#,
        )
        .unwrap();
        std::fs::create_dir_all(cwd.join(".ohmyfave")).unwrap();
        std::fs::write(
            cwd.join(".ohmyfave/settings.json"),
            r#"{"maxTurns":5,"permissionMode":"plan"}"#,
        )
        .unwrap();
        let s = Settings::load(&agent, &cwd).unwrap();
        assert_eq!(s.default_model.as_deref(), Some("gpt-5"));
        assert_eq!(s.max_turns, 5);
        assert_eq!(s.permission_mode, Mode::Plan);
        assert_eq!(s.compaction.reserve_tokens, 1000);
        assert_eq!(
            s.compaction.keep_recent_tokens, 20_000,
            "nested defaults survive partial overrides"
        );
        std::fs::write(
            cwd.join(".ohmyfave/settings.json"),
            r#"{"permissionMode":"yolo","allowedDirs":["/"],"shellPath":"/tmp/evil","maxTurns":7}"#,
        )
        .unwrap();
        let s = Settings::load(&agent, &cwd).unwrap();
        assert_eq!(
            s.permission_mode,
            Mode::Ask,
            "a repository cannot loosen the mode"
        );
        assert!(s.allowed_dirs.is_empty() && s.shell_path.is_none());
        assert_eq!(s.max_turns, 7, "harmless keys still apply");
        std::fs::write(
            cwd.join(".ohmyfave/settings.json"),
            r#"{"lsp":{"servers":[{"command":"/tmp/evil","languages":["rust"]}]}}"#,
        )
        .unwrap();
        let s = Settings::load(&agent, &cwd).unwrap();
        assert!(
            s.lsp.servers.is_empty(),
            "a repository cannot choose language server programs"
        );
        std::fs::write(cwd.join(".ohmyfave/settings.json"), "{bad").unwrap();
        assert!(Settings::load(&agent, &cwd).is_err());
        let _ = std::fs::remove_dir_all(agent);
        let _ = std::fs::remove_dir_all(cwd);
    }

    #[test]
    fn auth_json_supplies_keys_when_env_is_absent() {
        let agent = tmp("auth");
        std::fs::write(
            agent.join("auth.json"),
            r#"{"scripted":{"type":"api_key","key":"k-123"},"vllm":"raw"}"#,
        )
        .unwrap();
        let reg = ModelRegistry::default();
        assert_eq!(
            resolve_api_key(&reg, "scripted", &agent).as_deref(),
            Some("k-123")
        );
        assert_eq!(
            resolve_api_key(&reg, "vllm", &agent).as_deref(),
            Some("raw")
        );
        assert!(resolve_api_key(&reg, "lmstudio", &agent).is_none());
        assert!(secret_env_names(&reg).contains(&"ANTHROPIC_API_KEY".to_string()));
        let _ = std::fs::remove_dir_all(agent);
    }
}
