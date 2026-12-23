//! Dynamic tool loading.
//!
//! Sending every tool's full JSON schema on every request costs ~3k tokens
//! before the conversation starts. Instead, a small core set is always
//! sent, and the rest are *deferred*: the system prompt lists each as one
//! line (name, purpose, argument signature), and their schemas are sent
//! only after the model activates them with `tool_search` or simply calls
//! them (a call to a deferred tool runs and activates it). Activated tools
//! stay active for the session, so the tool list, and with it the provider's
//! prompt cache, changes only when a tool is first used.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::engine::signature;
use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_str, spec};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::repo::search::{analyze, terms};
use crate::types::ToolSpec;

/// Tools sent on every request when dynamic loading is on.
pub const DEFAULT_CORE: &[&str] = &[
    "read",
    "search",
    "edit",
    "write",
    "bash",
    "diagnostics",
    "task",
    "plan",
    "verify",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoadingSettings {
    /// Send only core tools plus activated ones (`false`: every tool, every turn).
    pub dynamic: bool,
    /// Override the core set.
    pub core: Option<Vec<String>>,
}

impl Default for LoadingSettings {
    fn default() -> Self {
        Self {
            dynamic: true,
            core: None,
        }
    }
}

/// Which tools are active. Shared by the runtime, the agent loop and
/// `tool_search`.
#[derive(Debug, Default)]
pub struct ToolSet {
    active: Mutex<BTreeSet<String>>,
    /// `false`: everything is active.
    dynamic: bool,
}

impl ToolSet {
    pub fn new(loading: &LoadingSettings, available: &[Arc<dyn Tool>]) -> Arc<Self> {
        let core: Vec<String> = loading
            .core
            .clone()
            .unwrap_or_else(|| DEFAULT_CORE.iter().map(|s| s.to_string()).collect());
        let mut active: BTreeSet<String> = available
            .iter()
            .map(|t| t.name().to_string())
            .filter(|n| !loading.dynamic || core.contains(n))
            .collect();
        if loading.dynamic {
            active.insert("tool_search".into());
        }
        Arc::new(Self {
            active: Mutex::new(active),
            dynamic: loading.dynamic,
        })
    }

    /// Everything active (no deferral).
    pub fn all() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn is_dynamic(&self) -> bool {
        self.dynamic
    }

    pub fn is_active(&self, name: &str) -> bool {
        !self.dynamic || self.active.lock().is_ok_and(|a| a.contains(name))
    }

    /// Activates tools. Returns the names that were not active before.
    pub fn activate(&self, names: &[&str]) -> Vec<String> {
        let Ok(mut a) = self.active.lock() else {
            return Vec::new();
        };
        names
            .iter()
            .filter(|n| a.insert(n.to_string()))
            .map(|n| n.to_string())
            .collect()
    }

    pub fn active_names(&self) -> Vec<String> {
        self.active
            .lock()
            .map(|a| a.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Schemas to send: the active tools, in registry order.
pub fn active_specs(tools: &[Arc<dyn Tool>], set: &ToolSet) -> Vec<ToolSpec> {
    tools
        .iter()
        .filter(|t| set.is_active(t.name()))
        .map(|t| spec(t.as_ref()))
        .collect()
}

/// One line per deferred tool, for the system prompt.
pub fn deferred_index(tools: &[Arc<dyn Tool>], set: &ToolSet) -> String {
    tools
        .iter()
        .filter(|t| !set.is_active(t.name()))
        .map(|t| {
            let d = t.description();
            let first = d.split(". ").next().unwrap_or(&d).trim_end_matches('.');
            format!("- {}({}): {first}", t.name(), signature(&t.parameters()))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `tool_search`: activates deferred tools by name or by what they do.
pub struct ToolSearchTool {
    pub set: Arc<ToolSet>,
    /// (name, description, parameters) of every available tool.
    pub catalog: Vec<(String, String, Value)>,
}

impl ToolSearchTool {
    pub fn new(set: Arc<ToolSet>, tools: &[Arc<dyn Tool>]) -> Self {
        Self {
            set,
            catalog: tools
                .iter()
                .map(|t| (t.name().to_string(), t.description(), t.parameters()))
                .collect(),
        }
    }

    fn rank(&self, query: &str) -> Vec<(String, f32)> {
        let q = analyze(query);
        let mut out: Vec<(String, f32)> = self
            .catalog
            .iter()
            .map(|(name, desc, _)| {
                let words: BTreeSet<String> =
                    terms(&format!("{name} {desc}")).into_iter().collect();
                let name_terms: BTreeSet<String> = terms(name).into_iter().collect();
                let s: f32 = q
                    .terms
                    .iter()
                    .map(|(t, w)| {
                        if name_terms.contains(t) {
                            3.0 * w
                        } else if words.contains(t) {
                            *w
                        } else {
                            0.0
                        }
                    })
                    .sum();
                (name.clone(), s)
            })
            .filter(|(_, s)| *s > 0.0)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out
    }
}

impl Tool for ToolSearchTool {
    fn name(&self) -> &'static str {
        "tool_search"
    }

    fn description(&self) -> String {
        "Load more tools. Pass names (from the 'More tools' list in the system prompt) or describe what you need (\"git history\", \
         \"call hierarchy\", \"fetch a web page\"). Loaded tools are available from your next step and stay loaded. You may \
         also call a listed tool directly; it is loaded on first use."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "names": {"type": "array", "items": {"type": "string"}},
                "query": {"type": "string"}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Internal
    }

    fn summary(&self, args: &Value) -> String {
        match args.get("names").and_then(Value::as_array) {
            Some(n) if !n.is_empty() => n
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            _ => arg_str(args, "query").unwrap_or("?").to_string(),
        }
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        _ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let known: Vec<&str> = self.catalog.iter().map(|c| c.0.as_str()).collect();
            let mut wanted: Vec<String> = args
                .get("names")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let unknown: Vec<String> = wanted
                .iter()
                .filter(|n| !known.contains(&n.as_str()))
                .cloned()
                .collect();
            wanted.retain(|n| known.contains(&n.as_str()));
            if let Some(q) = arg_str(&args, "query").filter(|q| !q.trim().is_empty()) {
                // A query looks for tools the model does not have yet.
                let ranked: Vec<(String, f32)> = self
                    .rank(q)
                    .into_iter()
                    .filter(|(n, _)| !self.set.is_active(n))
                    .collect();
                let best = ranked.first().map_or(0.0, |r| r.1);
                for (n, sc) in ranked.into_iter().take(3) {
                    if sc >= best * 0.5 && !wanted.contains(&n) {
                        wanted.push(n);
                    }
                }
            }
            if wanted.is_empty() {
                let names: Vec<&str> = known
                    .iter()
                    .copied()
                    .filter(|n| !self.set.is_active(n))
                    .collect();
                return ToolOutput::error(format!(
                    "No tool matches{}. Loadable tools: {}.",
                    if unknown.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", unknown.join(", "))
                    },
                    names.join(", ")
                ));
            }
            let refs: Vec<&str> = wanted.iter().map(String::as_str).collect();
            let added = self.set.activate(&refs);
            let mut s = String::new();
            for (name, desc, params) in wanted
                .iter()
                .filter_map(|w| self.catalog.iter().find(|c| &c.0 == w))
            {
                let state = if added.contains(name) {
                    "loaded"
                } else {
                    "already loaded"
                };
                s.push_str(&format!(
                    "{name}({}) [{state}]: {desc}\n",
                    signature(params)
                ));
            }
            if !unknown.is_empty() {
                s.push_str(&format!("Unknown: {}\n", unknown.join(", ")));
            }
            ToolOutput::text(s.trim_end())
                .with_details(json!({"loaded": added, "requested": wanted}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::builtin_tools;
    use crate::tools::testutil::{TempWs, run};

    #[test]
    fn core_set_index_and_activation() {
        let tools = builtin_tools();
        let set = ToolSet::new(&LoadingSettings::default(), &tools);
        assert!(set.is_active("read") && set.is_active("bash") && set.is_active("tool_search"));
        assert!(!set.is_active("git") && !set.is_active("web_fetch"));
        let specs = active_specs(&tools, &set);
        assert!(specs.iter().all(|s| set.is_active(&s.name)));
        let idx = deferred_index(&tools, &set);
        assert!(
            idx.contains("- git(action: status|diff|log|show|blame|branch|changed"),
            "{idx}"
        );
        assert!(!idx.contains("- read("), "{idx}");
        assert_eq!(set.activate(&["git", "read"]), ["git"]);
        assert!(set.is_active("git"));
        let all = ToolSet::new(
            &LoadingSettings {
                dynamic: false,
                core: None,
            },
            &tools,
        );
        assert!(all.is_active("web_fetch") && !all.is_dynamic());
    }

    #[tokio::test]
    async fn tool_search_loads_by_name_and_by_need() {
        let tools = builtin_tools();
        let set = ToolSet::new(&LoadingSettings::default(), &tools);
        let ts = ToolSearchTool::new(set.clone(), &tools);
        let ws = TempWs::new("toolsearch");
        let ctx = ws.ctx();
        let out = run(
            &ts,
            json!({"query": "who calls this function, call hierarchy"}),
            &ctx,
        )
        .await;
        assert!(
            out.text_content().starts_with("code("),
            "{}",
            out.text_content()
        );
        assert!(set.is_active("code"));
        let out = run(&ts, json!({"query": "commit history"}), &ctx).await;
        assert!(
            out.text_content().contains("git("),
            "{}",
            out.text_content()
        );
        let out = run(&ts, json!({"names": ["web_fetch", "nope"]}), &ctx).await;
        assert!(
            out.text_content().contains("web_fetch(")
                && out.text_content().contains("Unknown: nope")
        );
        let out = run(&ts, json!({"names": ["nope"]}), &ctx).await;
        assert!(out.is_error && out.text_content().contains("Loadable tools:"));
    }
}
