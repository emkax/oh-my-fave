//! Models and providers. Built-in entries cover common hosted and local
//! providers; `models.json` in the agent directory adds or overrides them
//! using the same shape as Pi's models configuration.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{AgentError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Api {
    #[serde(rename = "anthropic-messages")]
    AnthropicMessages,
    #[serde(rename = "openai-completions")]
    OpenAiCompletions,
    #[serde(rename = "scripted")]
    Scripted,
}

impl Api {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic-messages",
            Self::OpenAiCompletions => "openai-completions",
            Self::Scripted => "scripted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelCost {
    /// US dollars per million tokens.
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// Same fields as Pi's `Model` object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub api: Api,
    pub provider: String,
    pub base_url: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default = "default_input")]
    pub input: Vec<String>,
    pub context_window: u32,
    pub max_tokens: u32,
    #[serde(default)]
    pub cost: ModelCost,
}

fn default_input() -> Vec<String> {
    vec!["text".into()]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    #[default]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ThinkingLevel {
    pub const ALL: [ThinkingLevel; 6] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|l| l.as_str() == s.to_ascii_lowercase())
            .ok_or_else(|| {
                AgentError::Invalid(format!(
                    "unknown thinking level '{s}' (off, minimal, low, medium, high, xhigh)"
                ))
            })
    }

    /// Anthropic extended-thinking token budget.
    pub fn anthropic_budget(self) -> Option<u32> {
        match self {
            Self::Off => None,
            Self::Minimal => Some(1024),
            Self::Low => Some(4096),
            Self::Medium => Some(10_240),
            Self::High => Some(32_768),
            Self::Xhigh => Some(64_000),
        }
    }

    /// OpenAI `reasoning_effort` value.
    pub fn openai_effort(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Minimal => Some("minimal"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High | Self::Xhigh => Some("high"),
        }
    }

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|l| *l == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    pub fn levels_for(model: &ModelInfo) -> Vec<ThinkingLevel> {
        if model.reasoning {
            Self::ALL[..5].to_vec()
        } else {
            vec![Self::Off]
        }
    }
}

/// How to reach a provider: API style, base URL and the env var holding its key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub name: String,
    pub api: Api,
    pub base_url: String,
    /// Environment variable with the API key; `None` for keyless local servers.
    #[serde(default)]
    pub api_key_env: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn m(
    provider: &str,
    api: Api,
    base: &str,
    id: &str,
    name: &str,
    reasoning: bool,
    images: bool,
    ctx: u32,
    out: u32,
    cost: [f64; 4],
) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        name: name.into(),
        api,
        provider: provider.into(),
        base_url: base.into(),
        reasoning,
        input: if images {
            vec!["text".into(), "image".into()]
        } else {
            vec!["text".into()]
        },
        context_window: ctx,
        max_tokens: out,
        cost: ModelCost {
            input: cost[0],
            output: cost[1],
            cache_read: cost[2],
            cache_write: cost[3],
        },
    }
}

const ANTHROPIC: &str = "https://api.anthropic.com";
const OPENAI: &str = "https://api.openai.com/v1";

fn builtin_providers() -> Vec<ProviderInfo> {
    let p = |name: &str, api: Api, base: &str, env: Option<&str>| ProviderInfo {
        name: name.into(),
        api,
        base_url: base.into(),
        api_key_env: env.map(String::from),
    };
    vec![
        p(
            "anthropic",
            Api::AnthropicMessages,
            ANTHROPIC,
            Some("ANTHROPIC_API_KEY"),
        ),
        p(
            "openai",
            Api::OpenAiCompletions,
            OPENAI,
            Some("OPENAI_API_KEY"),
        ),
        p(
            "openrouter",
            Api::OpenAiCompletions,
            "https://openrouter.ai/api/v1",
            Some("OPENROUTER_API_KEY"),
        ),
        p(
            "google",
            Api::OpenAiCompletions,
            "https://generativelanguage.googleapis.com/v1beta/openai",
            Some("GEMINI_API_KEY"),
        ),
        p(
            "groq",
            Api::OpenAiCompletions,
            "https://api.groq.com/openai/v1",
            Some("GROQ_API_KEY"),
        ),
        p(
            "xai",
            Api::OpenAiCompletions,
            "https://api.x.ai/v1",
            Some("XAI_API_KEY"),
        ),
        p(
            "deepseek",
            Api::OpenAiCompletions,
            "https://api.deepseek.com/v1",
            Some("DEEPSEEK_API_KEY"),
        ),
        p(
            "mistral",
            Api::OpenAiCompletions,
            "https://api.mistral.ai/v1",
            Some("MISTRAL_API_KEY"),
        ),
        p(
            "cerebras",
            Api::OpenAiCompletions,
            "https://api.cerebras.ai/v1",
            Some("CEREBRAS_API_KEY"),
        ),
        p(
            "ollama",
            Api::OpenAiCompletions,
            "http://127.0.0.1:11434/v1",
            None,
        ),
        p(
            "lmstudio",
            Api::OpenAiCompletions,
            "http://127.0.0.1:1234/v1",
            None,
        ),
        p(
            "vllm",
            Api::OpenAiCompletions,
            "http://127.0.0.1:8000/v1",
            None,
        ),
        p("scripted", Api::Scripted, "", None),
    ]
}

fn builtin_models() -> Vec<ModelInfo> {
    use Api::*;
    let a = |id, name, r, ctx, out, cost| {
        m(
            "anthropic",
            AnthropicMessages,
            ANTHROPIC,
            id,
            name,
            r,
            true,
            ctx,
            out,
            cost,
        )
    };
    let o = |id, name, r, img, ctx, out, cost| {
        m(
            "openai",
            OpenAiCompletions,
            OPENAI,
            id,
            name,
            r,
            img,
            ctx,
            out,
            cost,
        )
    };
    vec![
        a(
            "claude-sonnet-4-5",
            "Claude Sonnet 4.5",
            true,
            200_000,
            64_000,
            [3.0, 15.0, 0.3, 3.75],
        ),
        a(
            "claude-opus-4-5",
            "Claude Opus 4.5",
            true,
            200_000,
            64_000,
            [5.0, 25.0, 0.5, 6.25],
        ),
        a(
            "claude-haiku-4-5",
            "Claude Haiku 4.5",
            true,
            200_000,
            64_000,
            [1.0, 5.0, 0.1, 1.25],
        ),
        a(
            "claude-sonnet-4-20250514",
            "Claude Sonnet 4",
            true,
            200_000,
            64_000,
            [3.0, 15.0, 0.3, 3.75],
        ),
        o(
            "gpt-5",
            "GPT-5",
            true,
            true,
            400_000,
            128_000,
            [1.25, 10.0, 0.125, 0.0],
        ),
        o(
            "gpt-5-mini",
            "GPT-5 mini",
            true,
            true,
            400_000,
            128_000,
            [0.25, 2.0, 0.025, 0.0],
        ),
        o(
            "gpt-4.1",
            "GPT-4.1",
            false,
            true,
            1_047_576,
            32_768,
            [2.0, 8.0, 0.5, 0.0],
        ),
        o(
            "o4-mini",
            "o4-mini",
            true,
            true,
            200_000,
            100_000,
            [1.1, 4.4, 0.275, 0.0],
        ),
        m(
            "google",
            OpenAiCompletions,
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "gemini-2.5-pro",
            "Gemini 2.5 Pro",
            true,
            true,
            1_048_576,
            65_536,
            [1.25, 10.0, 0.31, 0.0],
        ),
        m(
            "google",
            OpenAiCompletions,
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "gemini-2.5-flash",
            "Gemini 2.5 Flash",
            true,
            true,
            1_048_576,
            65_536,
            [0.3, 2.5, 0.075, 0.0],
        ),
        m(
            "xai",
            OpenAiCompletions,
            "https://api.x.ai/v1",
            "grok-4",
            "Grok 4",
            true,
            true,
            256_000,
            64_000,
            [3.0, 15.0, 0.75, 0.0],
        ),
        m(
            "deepseek",
            OpenAiCompletions,
            "https://api.deepseek.com/v1",
            "deepseek-chat",
            "DeepSeek V3",
            false,
            false,
            128_000,
            8_192,
            [0.27, 1.1, 0.07, 0.0],
        ),
        m(
            "groq",
            OpenAiCompletions,
            "https://api.groq.com/openai/v1",
            "moonshotai/kimi-k2-instruct",
            "Kimi K2 (Groq)",
            false,
            false,
            131_072,
            16_384,
            [1.0, 3.0, 0.0, 0.0],
        ),
        m(
            "openrouter",
            OpenAiCompletions,
            "https://openrouter.ai/api/v1",
            "anthropic/claude-sonnet-4.5",
            "Claude Sonnet 4.5 (OpenRouter)",
            true,
            true,
            200_000,
            64_000,
            [3.0, 15.0, 0.3, 3.75],
        ),
        m(
            "ollama",
            OpenAiCompletions,
            "http://127.0.0.1:11434/v1",
            "qwen3-coder",
            "Qwen3 Coder (Ollama)",
            false,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "scripted",
            Scripted,
            "",
            "scripted",
            "Scripted offline model",
            true,
            true,
            200_000,
            16_384,
            [0.0; 4],
        ),
    ]
}

/// The models.json file: `{"providers": {"name": {"baseUrl", "api", "apiKeyEnv", "models": [...]}}}`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFile {
    #[serde(default)]
    providers: BTreeMap<String, ModelsFileProvider>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFileProvider {
    base_url: Option<String>,
    api: Option<Api>,
    api_key_env: Option<String>,
    #[serde(default)]
    models: Vec<ModelsFileModel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFileModel {
    id: String,
    name: Option<String>,
    #[serde(default)]
    reasoning: bool,
    input: Option<Vec<String>>,
    context_window: Option<u32>,
    max_tokens: Option<u32>,
    #[serde(default)]
    cost: ModelCost,
}

#[derive(Debug, Clone)]
pub struct ModelRegistry {
    providers: Vec<ProviderInfo>,
    models: Vec<ModelInfo>,
}

impl Default for ModelRegistry {
    fn default() -> Self {
        Self {
            providers: builtin_providers(),
            models: builtin_models(),
        }
    }
}

impl ModelRegistry {
    /// Built-ins plus `<agent_dir>/models.json` if present.
    pub fn load(agent_dir: &Path) -> Result<Self> {
        let mut reg = Self::default();
        let path = agent_dir.join("models.json");
        if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            reg.merge_json(&text)
                .map_err(|e| AgentError::Config(format!("{}: {e}", path.display())))?;
        }
        Ok(reg)
    }

    pub fn merge_json(&mut self, text: &str) -> Result<()> {
        let file: ModelsFile = serde_json::from_str(text)?;
        for (name, p) in file.providers {
            let existing = self.providers.iter().position(|x| x.name == name);
            let base = existing.map(|i| self.providers[i].clone());
            let info = ProviderInfo {
                name: name.clone(),
                api: p
                    .api
                    .or(base.as_ref().map(|b| b.api))
                    .unwrap_or(Api::OpenAiCompletions),
                base_url: p
                    .base_url
                    .or(base.as_ref().map(|b| b.base_url.clone()))
                    .ok_or_else(|| {
                        AgentError::Config(format!("provider '{name}' needs a baseUrl"))
                    })?,
                api_key_env: p.api_key_env.or(base.and_then(|b| b.api_key_env)),
            };
            match existing {
                Some(i) => self.providers[i] = info.clone(),
                None => self.providers.push(info.clone()),
            }
            for fm in p.models {
                let model = ModelInfo {
                    name: fm.name.unwrap_or_else(|| fm.id.clone()),
                    id: fm.id,
                    api: info.api,
                    provider: name.clone(),
                    base_url: info.base_url.clone(),
                    reasoning: fm.reasoning,
                    input: fm.input.unwrap_or_else(default_input),
                    context_window: fm.context_window.unwrap_or(128_000),
                    max_tokens: fm.max_tokens.unwrap_or(16_384),
                    cost: fm.cost,
                };
                self.models
                    .retain(|x| !(x.provider == model.provider && x.id == model.id));
                self.models.push(model);
            }
        }
        Ok(())
    }

    pub fn models(&self) -> &[ModelInfo] {
        &self.models
    }

    pub fn providers(&self) -> &[ProviderInfo] {
        &self.providers
    }

    pub fn provider(&self, name: &str) -> Option<&ProviderInfo> {
        self.providers.iter().find(|p| p.name == name)
    }

    /// Resolves `provider` + `model_id`. Unknown ids on a known provider get
    /// generic limits so new models work before they are added here.
    pub fn resolve(&self, provider: &str, model_id: &str) -> Result<ModelInfo> {
        if let Some(found) = self
            .models
            .iter()
            .find(|m| m.provider == provider && m.id == model_id)
        {
            return Ok(found.clone());
        }
        let p = self.provider(provider).ok_or_else(|| {
            let names: Vec<_> = self.providers.iter().map(|p| p.name.as_str()).collect();
            AgentError::Config(format!(
                "unknown provider '{provider}' (known: {})",
                names.join(", ")
            ))
        })?;
        Ok(ModelInfo {
            id: model_id.into(),
            name: model_id.into(),
            api: p.api,
            provider: provider.into(),
            base_url: p.base_url.clone(),
            reasoning: false,
            input: default_input(),
            context_window: 128_000,
            max_tokens: 16_384,
            cost: ModelCost::default(),
        })
    }

    /// Accepts `provider/model`, a bare model id, or a fuzzy fragment of a known model.
    pub fn find(&self, spec: &str) -> Result<ModelInfo> {
        if let Some((prov, id)) = spec.split_once('/')
            && self.provider(prov).is_some()
        {
            return self.resolve(prov, id);
        }
        if let Some(m) = self.models.iter().find(|m| m.id == spec) {
            return Ok(m.clone());
        }
        let needle = spec.to_ascii_lowercase();
        let matches: Vec<_> = self
            .models
            .iter()
            .filter(|m| {
                m.id.to_ascii_lowercase().contains(&needle)
                    || m.name.to_ascii_lowercase().contains(&needle)
            })
            .collect();
        match matches.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(AgentError::Config(format!(
                "no model matches '{spec}'; use provider/model"
            ))),
            many => Err(AgentError::Config(format!(
                "'{spec}' is ambiguous: {}",
                many.iter()
                    .map(|m| format!("{}/{}", m.provider, m.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_models_by_spec_and_fuzzy_name() {
        let r = ModelRegistry::default();
        assert_eq!(
            r.find("anthropic/claude-sonnet-4-5")
                .unwrap()
                .context_window,
            200_000
        );
        assert_eq!(r.find("gpt-5-mini").unwrap().provider, "openai");
        assert_eq!(r.find("haiku").unwrap().id, "claude-haiku-4-5");
        assert!(r.find("claude").is_err(), "ambiguous");
        let unknown = r.find("openai/gpt-9-turbo").unwrap();
        assert_eq!(unknown.api, Api::OpenAiCompletions);
        assert_eq!(unknown.context_window, 128_000);
        assert!(r.find("nope/x").is_err());
    }

    #[test]
    fn models_json_adds_providers_and_overrides_models() {
        let mut r = ModelRegistry::default();
        r.merge_json(
            r#"{"providers":{"local":{"baseUrl":"http://10.0.0.2:8080/v1","api":"openai-completions","models":[{"id":"coder","contextWindow":32768}]},
                "anthropic":{"models":[{"id":"claude-sonnet-4-5","name":"Custom","contextWindow":1000000}]}}}"#,
        )
        .unwrap();
        let local = r.find("local/coder").unwrap();
        assert_eq!(local.base_url, "http://10.0.0.2:8080/v1");
        assert_eq!(local.context_window, 32_768);
        let a = r.resolve("anthropic", "claude-sonnet-4-5").unwrap();
        assert_eq!(a.name, "Custom");
        assert_eq!(a.context_window, 1_000_000);
        assert_eq!(a.api, Api::AnthropicMessages, "provider api inherited");
    }

    #[test]
    fn thinking_levels() {
        assert_eq!(ThinkingLevel::parse("HIGH").unwrap(), ThinkingLevel::High);
        assert!(ThinkingLevel::parse("ultra").is_err());
        assert_eq!(ThinkingLevel::Xhigh.next(), ThinkingLevel::Off);
        assert_eq!(ThinkingLevel::Medium.anthropic_budget(), Some(10_240));
        assert_eq!(ThinkingLevel::Off.openai_effort(), None);
    }
}
