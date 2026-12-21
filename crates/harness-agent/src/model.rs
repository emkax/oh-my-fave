//! Models and providers. Built-in entries cover frontier labs, coding
//! gateways, aggregators, fast-inference clouds, and local servers;
//! `models.json` in the agent directory adds or overrides them using the
//! same shape as Pi's models configuration.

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

    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "anthropic-messages" | "messages" => Ok(Self::AnthropicMessages),
            "openai" | "openai-completions" | "openai-compatible" | "chat-completions" => {
                Ok(Self::OpenAiCompletions)
            }
            "scripted" => Ok(Self::Scripted),
            _ => Err(AgentError::Invalid(format!(
                "unknown API style '{s}' (expected openai-completions or anthropic-messages)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderCategory {
    Frontier,
    CodingGateway,
    Aggregator,
    FastInference,
    Local,
    #[default]
    Custom,
}

impl ProviderCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Frontier => "Frontier Labs",
            Self::CodingGateway => "Coding Gateways",
            Self::Aggregator => "Aggregators & Cloud",
            Self::FastInference => "Fast Inference",
            Self::Local => "Local Servers",
            Self::Custom => "Custom",
        }
    }

    pub fn sort_order(self) -> u8 {
        match self {
            Self::Frontier => 0,
            Self::CodingGateway => 1,
            Self::Aggregator => 2,
            Self::FastInference => 3,
            Self::Local => 4,
            Self::Custom => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthHeaderStyle {
    #[default]
    Default,
    Bearer,
    XApiKey,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginMethod {
    ApiKey,
    OAuthDevice,
    OAuthPkce,
    PublicFree,
    ExternalImport,
    LocalNoAuth,
}

impl LoginMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "API Key",
            Self::OAuthDevice => "OAuth Device Flow (Browser)",
            Self::OAuthPkce => "OAuth Sign-In (PKCE Browser)",
            Self::PublicFree => "Public Free Tier (No Key)",
            Self::ExternalImport => "Import from Local CLI",
            Self::LocalNoAuth => "Local Server (No Auth Required)",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::OAuthDevice => "oauth-device",
            Self::OAuthPkce => "oauth-pkce",
            Self::PublicFree => "public",
            Self::ExternalImport => "import",
            Self::LocalNoAuth => "local",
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

pub fn is_local_url(base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]")
}

/// How to reach a provider: API style, base URL, env vars, headers and login metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub category: ProviderCategory,
    pub api: Api,
    pub base_url: String,
    /// Primary environment variable with the API key; `None` for keyless local servers.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Alternative environment variable names checked when the primary is unset.
    #[serde(default)]
    pub alt_api_key_envs: Vec<String>,
    /// Short case-insensitive aliases (e.g. `gemini` -> `google`, `cmd` -> `commandcode`).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// URL where the operator can create an API key.
    #[serde(default)]
    pub key_url: Option<String>,
    /// HTTP authentication header style.
    #[serde(default)]
    pub auth_header: AuthHeaderStyle,
    /// Extra static HTTP headers sent with requests to this provider.
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    /// Supported login flows shown in `/login`.
    #[serde(default)]
    pub login_methods: Vec<LoginMethod>,
}

impl ProviderInfo {
    pub fn display(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }

    pub fn all_api_key_envs(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(primary) = self.api_key_env.as_deref() {
            out.push(primary);
        }
        for alt in &self.alt_api_key_envs {
            if !out.contains(&alt.as_str()) {
                out.push(alt.as_str());
            }
        }
        out
    }

    pub fn is_local(&self) -> bool {
        is_local_url(&self.base_url)
    }

    pub fn matches_name_or_alias(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        self.name.eq_ignore_ascii_case(&q)
            || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(&q))
    }
}

/// Specification used to persist a custom provider into `<agent_dir>/models.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderSpec {
    pub name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub base_url: String,
    #[serde(default = "default_custom_api")]
    pub api: Api,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub auth_header: AuthHeaderStyle,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

fn default_custom_api() -> Api {
    Api::OpenAiCompletions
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
const GOOGLE_OPENAI: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
const OPENCODE_ZEN: &str = "https://opencode.ai/zen/v1";
const COMMANDCODE_OPENAI: &str = "https://api.commandcode.ai/provider/v1";
const COMMANDCODE_ANTHROPIC: &str = "https://api.commandcode.ai/provider";
const GITHUB_COPILOT: &str = "https://api.githubcopilot.com";
const GITHUB_MODELS: &str = "https://models.inference.ai.azure.com";
const OPENROUTER: &str = "https://openrouter.ai/api/v1";
const VERCEL_GATEWAY: &str = "https://ai-gateway.vercel.sh/v1";
const HUGGINGFACE: &str = "https://router.huggingface.co/v1";
const NVIDIA: &str = "https://integrate.api.nvidia.com/v1";
const GROQ: &str = "https://api.groq.com/openai/v1";
const XAI: &str = "https://api.x.ai/v1";
const DEEPSEEK: &str = "https://api.deepseek.com/v1";
const MISTRAL: &str = "https://api.mistral.ai/v1";
const CEREBRAS: &str = "https://api.cerebras.ai/v1";
const TOGETHER: &str = "https://api.together.xyz/v1";
const FIREWORKS: &str = "https://api.fireworks.ai/inference/v1";
const PERPLEXITY: &str = "https://api.perplexity.ai";
const MOONSHOT: &str = "https://api.moonshot.ai/v1";
const QWEN: &str = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
const ZHIPU: &str = "https://open.bigmodel.cn/api/paas/v4";
const OLLAMA: &str = "http://127.0.0.1:11434/v1";
const LMSTUDIO: &str = "http://127.0.0.1:1234/v1";
const VLLM: &str = "http://127.0.0.1:8000/v1";

#[allow(clippy::too_many_arguments)]
fn prov(
    name: &str,
    display_name: &str,
    category: ProviderCategory,
    api: Api,
    base_url: &str,
    api_key_env: Option<&str>,
    alt_envs: &[&str],
    aliases: &[&str],
    key_url: Option<&str>,
    auth_header: AuthHeaderStyle,
    extra_headers: &[(&str, &str)],
    login_methods: &[LoginMethod],
) -> ProviderInfo {
    ProviderInfo {
        name: name.into(),
        display_name: display_name.into(),
        category,
        api,
        base_url: base_url.into(),
        api_key_env: api_key_env.map(String::from),
        alt_api_key_envs: alt_envs.iter().map(|s| (*s).to_string()).collect(),
        aliases: aliases.iter().map(|s| (*s).to_string()).collect(),
        key_url: key_url.map(String::from),
        auth_header,
        extra_headers: extra_headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
        login_methods: login_methods.to_vec(),
    }
}

fn builtin_providers() -> Vec<ProviderInfo> {
    use AuthHeaderStyle::*;
    use LoginMethod::*;
    use ProviderCategory::*;
    vec![
        // --- Frontier Labs ---
        prov(
            "anthropic",
            "Anthropic (Claude)",
            Frontier,
            Api::AnthropicMessages,
            ANTHROPIC,
            Some("ANTHROPIC_API_KEY"),
            &[],
            &["claude"],
            Some("https://console.anthropic.com/settings/keys"),
            Default,
            &[],
            &[ApiKey, ExternalImport],
        ),
        prov(
            "openai",
            "OpenAI",
            Frontier,
            Api::OpenAiCompletions,
            OPENAI,
            Some("OPENAI_API_KEY"),
            &[],
            &[],
            Some("https://platform.openai.com/api-keys"),
            Default,
            &[],
            &[ApiKey, ExternalImport],
        ),
        prov(
            "openai-codex",
            "OpenAI Codex (ChatGPT)",
            Frontier,
            Api::OpenAiCompletions,
            OPENAI,
            Some("OPENAI_CODEX_TOKEN"),
            &["OPENAI_API_KEY"],
            &["codex", "chatgpt"],
            Some("https://platform.openai.com/api-keys"),
            Bearer,
            &[],
            &[OAuthPkce, ExternalImport, ApiKey],
        ),
        prov(
            "google",
            "Google Gemini",
            Frontier,
            Api::OpenAiCompletions,
            GOOGLE_OPENAI,
            Some("GEMINI_API_KEY"),
            &["GOOGLE_API_KEY"],
            &["gemini", "google-gemini"],
            Some("https://aistudio.google.com/apikey"),
            Bearer,
            &[],
            &[ApiKey, ExternalImport],
        ),
        prov(
            "xai",
            "xAI (Grok)",
            Frontier,
            Api::OpenAiCompletions,
            XAI,
            Some("XAI_API_KEY"),
            &[],
            &["grok"],
            Some("https://console.x.ai"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "deepseek",
            "DeepSeek",
            Frontier,
            Api::OpenAiCompletions,
            DEEPSEEK,
            Some("DEEPSEEK_API_KEY"),
            &[],
            &[],
            Some("https://platform.deepseek.com/api_keys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "mistral",
            "Mistral AI",
            Frontier,
            Api::OpenAiCompletions,
            MISTRAL,
            Some("MISTRAL_API_KEY"),
            &[],
            &[],
            Some("https://console.mistral.ai/api-keys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        // --- Coding Gateways ---
        prov(
            "opencode",
            "OpenCode Zen",
            CodingGateway,
            Api::OpenAiCompletions,
            OPENCODE_ZEN,
            Some("OPENCODE_API_KEY"),
            &["OPENCODE_ZEN_API_KEY"],
            &["opencode-zen", "zen"],
            Some("https://opencode.ai/auth"),
            Bearer,
            &[],
            &[ApiKey, PublicFree, ExternalImport],
        ),
        prov(
            "commandcode",
            "Command Code",
            CodingGateway,
            Api::OpenAiCompletions,
            COMMANDCODE_OPENAI,
            Some("CMD_API_KEY"),
            &["COMMAND_CODE_API_KEY"],
            &["command-code", "cmd"],
            Some("https://studio.commandcode.ai"),
            Both,
            &[],
            &[ApiKey, ExternalImport],
        ),
        prov(
            "github-copilot",
            "GitHub Copilot",
            CodingGateway,
            Api::OpenAiCompletions,
            GITHUB_COPILOT,
            Some("COPILOT_GITHUB_TOKEN"),
            &["GH_TOKEN", "GITHUB_TOKEN"],
            &["copilot", "gh-copilot"],
            Some("https://github.com/settings/copilot"),
            Bearer,
            &[
                ("Copilot-Integration-Id", "vscode-chat"),
                ("Editor-Version", "vscode/1.99.0"),
                ("Editor-Plugin-Version", "copilot-chat/0.26.0"),
            ],
            &[OAuthDevice, ApiKey, ExternalImport],
        ),
        prov(
            "github-models",
            "GitHub Models",
            CodingGateway,
            Api::OpenAiCompletions,
            GITHUB_MODELS,
            Some("GITHUB_TOKEN"),
            &["GH_TOKEN"],
            &["gh-models"],
            Some("https://github.com/settings/tokens"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        // --- Aggregators & Cloud Gateways ---
        prov(
            "openrouter",
            "OpenRouter",
            Aggregator,
            Api::OpenAiCompletions,
            OPENROUTER,
            Some("OPENROUTER_API_KEY"),
            &[],
            &["or"],
            Some("https://openrouter.ai/keys"),
            Bearer,
            &[
                ("X-Title", "OhMyFAVE"),
                ("HTTP-Referer", "https://github.com/emkax/oh-my-fave"),
            ],
            &[ApiKey, ExternalImport],
        ),
        prov(
            "vercel-ai-gateway",
            "Vercel AI Gateway",
            Aggregator,
            Api::OpenAiCompletions,
            VERCEL_GATEWAY,
            Some("AI_GATEWAY_API_KEY"),
            &["VERCEL_AI_GATEWAY_API_KEY"],
            &["vercel", "ai-gateway"],
            Some("https://vercel.com/d?to=/~/ai-gateway"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "huggingface",
            "Hugging Face Router",
            Aggregator,
            Api::OpenAiCompletions,
            HUGGINGFACE,
            Some("HF_TOKEN"),
            &["HUGGINGFACE_HUB_TOKEN"],
            &["hf"],
            Some("https://huggingface.co/settings/tokens"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "nvidia",
            "NVIDIA NIM",
            Aggregator,
            Api::OpenAiCompletions,
            NVIDIA,
            Some("NVIDIA_API_KEY"),
            &[],
            &["nim"],
            Some("https://build.nvidia.com"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        // --- Fast Inference & Regional Frontier ---
        prov(
            "groq",
            "Groq",
            FastInference,
            Api::OpenAiCompletions,
            GROQ,
            Some("GROQ_API_KEY"),
            &[],
            &[],
            Some("https://console.groq.com/keys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "cerebras",
            "Cerebras",
            FastInference,
            Api::OpenAiCompletions,
            CEREBRAS,
            Some("CEREBRAS_API_KEY"),
            &[],
            &[],
            Some("https://cloud.cerebras.ai"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "together",
            "Together AI",
            FastInference,
            Api::OpenAiCompletions,
            TOGETHER,
            Some("TOGETHER_API_KEY"),
            &[],
            &["togetherai"],
            Some("https://api.together.xyz/settings/api-keys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "fireworks",
            "Fireworks AI",
            FastInference,
            Api::OpenAiCompletions,
            FIREWORKS,
            Some("FIREWORKS_API_KEY"),
            &[],
            &["fireworks-ai"],
            Some("https://fireworks.ai/account/api-keys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "perplexity",
            "Perplexity",
            FastInference,
            Api::OpenAiCompletions,
            PERPLEXITY,
            Some("PERPLEXITY_API_KEY"),
            &[],
            &["pplx"],
            Some("https://www.perplexity.ai/settings/api"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "moonshot",
            "Moonshot AI (Kimi)",
            FastInference,
            Api::OpenAiCompletions,
            MOONSHOT,
            Some("MOONSHOT_API_KEY"),
            &["KIMI_API_KEY"],
            &["kimi"],
            Some("https://platform.moonshot.ai/console/api-keys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "qwen",
            "Alibaba Qwen (DashScope)",
            FastInference,
            Api::OpenAiCompletions,
            QWEN,
            Some("DASHSCOPE_API_KEY"),
            &["QWEN_API_KEY"],
            &["dashscope", "alibaba"],
            Some("https://dashscope.console.aliyun.com/apiKey"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        prov(
            "zhipu",
            "Zhipu AI (GLM)",
            FastInference,
            Api::OpenAiCompletions,
            ZHIPU,
            Some("ZHIPU_API_KEY"),
            &["GLM_API_KEY"],
            &["glm", "z-ai"],
            Some("https://open.bigmodel.cn/usercenter/apikeys"),
            Bearer,
            &[],
            &[ApiKey],
        ),
        // --- Local Servers ---
        prov(
            "ollama",
            "Ollama (Local)",
            Local,
            Api::OpenAiCompletions,
            OLLAMA,
            None,
            &[],
            &[],
            None,
            Default,
            &[],
            &[LocalNoAuth, ApiKey],
        ),
        prov(
            "lmstudio",
            "LM Studio (Local)",
            Local,
            Api::OpenAiCompletions,
            LMSTUDIO,
            None,
            &[],
            &[],
            None,
            Default,
            &[],
            &[LocalNoAuth, ApiKey],
        ),
        prov(
            "vllm",
            "vLLM (Local)",
            Local,
            Api::OpenAiCompletions,
            VLLM,
            None,
            &[],
            &[],
            None,
            Default,
            &[],
            &[LocalNoAuth, ApiKey],
        ),
        // --- Offline Test ---
        prov(
            "scripted",
            "Scripted Offline",
            Local,
            Api::Scripted,
            "",
            None,
            &[],
            &[],
            None,
            Default,
            &[],
            &[LocalNoAuth],
        ),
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
        // Anthropic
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
        // OpenAI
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
        o(
            "o3",
            "o3",
            true,
            true,
            200_000,
            100_000,
            [2.0, 8.0, 0.5, 0.0],
        ),
        // OpenAI Codex (ChatGPT OAuth)
        m(
            "openai-codex",
            OpenAiCompletions,
            OPENAI,
            "gpt-5-codex",
            "GPT-5 Codex",
            true,
            true,
            400_000,
            128_000,
            [0.0; 4],
        ),
        m(
            "openai-codex",
            OpenAiCompletions,
            OPENAI,
            "gpt-5",
            "GPT-5 (Codex)",
            true,
            true,
            400_000,
            128_000,
            [0.0; 4],
        ),
        m(
            "openai-codex",
            OpenAiCompletions,
            OPENAI,
            "o4-mini",
            "o4-mini (Codex)",
            true,
            true,
            200_000,
            100_000,
            [0.0; 4],
        ),
        // Google Gemini
        m(
            "google",
            OpenAiCompletions,
            GOOGLE_OPENAI,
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
            GOOGLE_OPENAI,
            "gemini-2.5-flash",
            "Gemini 2.5 Flash",
            true,
            true,
            1_048_576,
            65_536,
            [0.3, 2.5, 0.075, 0.0],
        ),
        m(
            "google",
            OpenAiCompletions,
            GOOGLE_OPENAI,
            "gemini-2.5-flash-lite",
            "Gemini 2.5 Flash Lite",
            false,
            true,
            1_048_576,
            65_536,
            [0.1, 0.4, 0.025, 0.0],
        ),
        // xAI
        m(
            "xai",
            OpenAiCompletions,
            XAI,
            "grok-4",
            "Grok 4",
            true,
            true,
            256_000,
            64_000,
            [3.0, 15.0, 0.75, 0.0],
        ),
        m(
            "xai",
            OpenAiCompletions,
            XAI,
            "grok-code-fast-1",
            "Grok Code Fast 1",
            true,
            false,
            256_000,
            64_000,
            [0.2, 1.5, 0.02, 0.0],
        ),
        m(
            "xai",
            OpenAiCompletions,
            XAI,
            "grok-3-mini",
            "Grok 3 Mini",
            true,
            false,
            131_072,
            32_768,
            [0.3, 0.5, 0.075, 0.0],
        ),
        // DeepSeek
        m(
            "deepseek",
            OpenAiCompletions,
            DEEPSEEK,
            "deepseek-chat",
            "DeepSeek V3",
            false,
            false,
            128_000,
            8_192,
            [0.27, 1.1, 0.07, 0.0],
        ),
        m(
            "deepseek",
            OpenAiCompletions,
            DEEPSEEK,
            "deepseek-reasoner",
            "DeepSeek R1",
            true,
            false,
            128_000,
            64_000,
            [0.55, 2.19, 0.14, 0.0],
        ),
        // Mistral
        m(
            "mistral",
            OpenAiCompletions,
            MISTRAL,
            "codestral-latest",
            "Codestral",
            false,
            false,
            256_000,
            32_768,
            [0.3, 0.9, 0.0, 0.0],
        ),
        m(
            "mistral",
            OpenAiCompletions,
            MISTRAL,
            "devstral-medium-latest",
            "Devstral Medium",
            false,
            false,
            131_072,
            32_768,
            [0.4, 2.0, 0.0, 0.0],
        ),
        m(
            "mistral",
            OpenAiCompletions,
            MISTRAL,
            "mistral-large-latest",
            "Mistral Large",
            false,
            true,
            128_000,
            16_384,
            [2.0, 6.0, 0.0, 0.0],
        ),
        // OpenCode Zen
        m(
            "opencode",
            OpenAiCompletions,
            OPENCODE_ZEN,
            "claude-sonnet-4-5",
            "Claude Sonnet 4.5 (OpenCode)",
            true,
            true,
            200_000,
            64_000,
            [3.0, 15.0, 0.3, 3.75],
        ),
        m(
            "opencode",
            OpenAiCompletions,
            OPENCODE_ZEN,
            "gpt-5",
            "GPT-5 (OpenCode)",
            true,
            true,
            400_000,
            128_000,
            [1.25, 10.0, 0.125, 0.0],
        ),
        m(
            "opencode",
            OpenAiCompletions,
            OPENCODE_ZEN,
            "gemini-2.5-pro",
            "Gemini 2.5 Pro (OpenCode)",
            true,
            true,
            1_048_576,
            65_536,
            [1.25, 10.0, 0.31, 0.0],
        ),
        m(
            "opencode",
            OpenAiCompletions,
            OPENCODE_ZEN,
            "big-pickle",
            "Big Pickle (OpenCode)",
            true,
            false,
            200_000,
            64_000,
            [0.0; 4],
        ),
        m(
            "opencode",
            OpenAiCompletions,
            OPENCODE_ZEN,
            "grok-code",
            "Grok Code (OpenCode)",
            true,
            false,
            256_000,
            64_000,
            [0.0; 4],
        ),
        m(
            "opencode",
            OpenAiCompletions,
            OPENCODE_ZEN,
            "qwen3-coder",
            "Qwen3 Coder (OpenCode)",
            false,
            false,
            131_072,
            32_768,
            [0.0; 4],
        ),
        // Command Code (Anthropic Messages + OpenAI Chat Completions gateway)
        m(
            "commandcode",
            AnthropicMessages,
            COMMANDCODE_ANTHROPIC,
            "claude-sonnet-4-5",
            "Claude Sonnet 4.5 (Command Code)",
            true,
            true,
            200_000,
            64_000,
            [0.0; 4],
        ),
        m(
            "commandcode",
            OpenAiCompletions,
            COMMANDCODE_OPENAI,
            "gpt-5",
            "GPT-5 (Command Code)",
            true,
            true,
            400_000,
            128_000,
            [0.0; 4],
        ),
        m(
            "commandcode",
            OpenAiCompletions,
            COMMANDCODE_OPENAI,
            "deepseek-v3",
            "DeepSeek V3 (Command Code)",
            false,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "commandcode",
            OpenAiCompletions,
            COMMANDCODE_OPENAI,
            "gemini-2.5-pro",
            "Gemini 2.5 Pro (Command Code)",
            true,
            true,
            1_048_576,
            65_536,
            [0.0; 4],
        ),
        // GitHub Copilot
        m(
            "github-copilot",
            OpenAiCompletions,
            GITHUB_COPILOT,
            "gpt-4.1",
            "GPT-4.1 (Copilot)",
            false,
            true,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "github-copilot",
            OpenAiCompletions,
            GITHUB_COPILOT,
            "claude-sonnet-4",
            "Claude Sonnet 4 (Copilot)",
            true,
            true,
            200_000,
            64_000,
            [0.0; 4],
        ),
        m(
            "github-copilot",
            OpenAiCompletions,
            GITHUB_COPILOT,
            "gemini-2.5-pro",
            "Gemini 2.5 Pro (Copilot)",
            true,
            true,
            128_000,
            64_000,
            [0.0; 4],
        ),
        m(
            "github-copilot",
            OpenAiCompletions,
            GITHUB_COPILOT,
            "o4-mini",
            "o4-mini (Copilot)",
            true,
            true,
            128_000,
            64_000,
            [0.0; 4],
        ),
        // GitHub Models
        m(
            "github-models",
            OpenAiCompletions,
            GITHUB_MODELS,
            "gpt-4.1",
            "GPT-4.1 (GitHub Models)",
            false,
            true,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "github-models",
            OpenAiCompletions,
            GITHUB_MODELS,
            "o4-mini",
            "o4-mini (GitHub Models)",
            true,
            true,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "github-models",
            OpenAiCompletions,
            GITHUB_MODELS,
            "DeepSeek-R1",
            "DeepSeek R1 (GitHub Models)",
            true,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        // OpenRouter
        m(
            "openrouter",
            OpenAiCompletions,
            OPENROUTER,
            "anthropic/claude-sonnet-4.5",
            "Claude Sonnet 4.5 (OpenRouter)",
            true,
            true,
            200_000,
            64_000,
            [3.0, 15.0, 0.3, 3.75],
        ),
        m(
            "openrouter",
            OpenAiCompletions,
            OPENROUTER,
            "openai/gpt-5",
            "GPT-5 (OpenRouter)",
            true,
            true,
            400_000,
            128_000,
            [1.25, 10.0, 0.125, 0.0],
        ),
        m(
            "openrouter",
            OpenAiCompletions,
            OPENROUTER,
            "google/gemini-2.5-pro",
            "Gemini 2.5 Pro (OpenRouter)",
            true,
            true,
            1_048_576,
            65_536,
            [1.25, 10.0, 0.31, 0.0],
        ),
        m(
            "openrouter",
            OpenAiCompletions,
            OPENROUTER,
            "deepseek/deepseek-r1",
            "DeepSeek R1 (OpenRouter)",
            true,
            false,
            128_000,
            64_000,
            [0.55, 2.19, 0.14, 0.0],
        ),
        m(
            "openrouter",
            OpenAiCompletions,
            OPENROUTER,
            "qwen/qwen3-coder",
            "Qwen3 Coder (OpenRouter)",
            false,
            false,
            262_144,
            65_536,
            [0.3, 1.2, 0.0, 0.0],
        ),
        // Vercel AI Gateway
        m(
            "vercel-ai-gateway",
            OpenAiCompletions,
            VERCEL_GATEWAY,
            "anthropic/claude-sonnet-4.5",
            "Claude Sonnet 4.5 (Vercel)",
            true,
            true,
            200_000,
            64_000,
            [3.0, 15.0, 0.3, 3.75],
        ),
        m(
            "vercel-ai-gateway",
            OpenAiCompletions,
            VERCEL_GATEWAY,
            "openai/gpt-5",
            "GPT-5 (Vercel)",
            true,
            true,
            400_000,
            128_000,
            [1.25, 10.0, 0.125, 0.0],
        ),
        m(
            "vercel-ai-gateway",
            OpenAiCompletions,
            VERCEL_GATEWAY,
            "google/gemini-2.5-pro",
            "Gemini 2.5 Pro (Vercel)",
            true,
            true,
            1_048_576,
            65_536,
            [1.25, 10.0, 0.31, 0.0],
        ),
        // Hugging Face
        m(
            "huggingface",
            OpenAiCompletions,
            HUGGINGFACE,
            "Qwen/Qwen3-Coder-480B-A35B-Instruct",
            "Qwen3 Coder 480B (HF)",
            false,
            false,
            262_144,
            32_768,
            [0.0; 4],
        ),
        m(
            "huggingface",
            OpenAiCompletions,
            HUGGINGFACE,
            "deepseek-ai/DeepSeek-V3-0324",
            "DeepSeek V3 (HF)",
            false,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        // NVIDIA NIM
        m(
            "nvidia",
            OpenAiCompletions,
            NVIDIA,
            "qwen/qwen3-coder-480b-a35b-instruct",
            "Qwen3 Coder 480B (NVIDIA)",
            false,
            false,
            262_144,
            32_768,
            [0.0; 4],
        ),
        m(
            "nvidia",
            OpenAiCompletions,
            NVIDIA,
            "meta/llama-3.3-70b-instruct",
            "Llama 3.3 70B (NVIDIA)",
            false,
            false,
            131_072,
            16_384,
            [0.0; 4],
        ),
        // Groq
        m(
            "groq",
            OpenAiCompletions,
            GROQ,
            "moonshotai/kimi-k2-instruct",
            "Kimi K2 (Groq)",
            false,
            false,
            131_072,
            16_384,
            [1.0, 3.0, 0.0, 0.0],
        ),
        m(
            "groq",
            OpenAiCompletions,
            GROQ,
            "llama-3.3-70b-versatile",
            "Llama 3.3 70B (Groq)",
            false,
            false,
            131_072,
            32_768,
            [0.59, 0.79, 0.0, 0.0],
        ),
        // Cerebras
        m(
            "cerebras",
            OpenAiCompletions,
            CEREBRAS,
            "qwen-3-coder-480b",
            "Qwen3 Coder 480B (Cerebras)",
            false,
            false,
            131_072,
            32_768,
            [2.0, 2.0, 0.0, 0.0],
        ),
        m(
            "cerebras",
            OpenAiCompletions,
            CEREBRAS,
            "llama-3.3-70b",
            "Llama 3.3 70B (Cerebras)",
            false,
            false,
            131_072,
            16_384,
            [0.85, 1.2, 0.0, 0.0],
        ),
        // Together AI
        m(
            "together",
            OpenAiCompletions,
            TOGETHER,
            "Qwen/Qwen3-Coder-480B-A35B-Instruct-FP8",
            "Qwen3 Coder 480B (Together)",
            false,
            false,
            262_144,
            32_768,
            [2.0, 2.0, 0.0, 0.0],
        ),
        m(
            "together",
            OpenAiCompletions,
            TOGETHER,
            "deepseek-ai/DeepSeek-V3",
            "DeepSeek V3 (Together)",
            false,
            false,
            128_000,
            16_384,
            [1.25, 1.25, 0.0, 0.0],
        ),
        // Fireworks AI
        m(
            "fireworks",
            OpenAiCompletions,
            FIREWORKS,
            "accounts/fireworks/models/qwen3-coder-480b-a35b-instruct",
            "Qwen3 Coder 480B (Fireworks)",
            false,
            false,
            262_144,
            32_768,
            [0.45, 1.8, 0.0, 0.0],
        ),
        m(
            "fireworks",
            OpenAiCompletions,
            FIREWORKS,
            "accounts/fireworks/models/deepseek-v3",
            "DeepSeek V3 (Fireworks)",
            false,
            false,
            128_000,
            16_384,
            [0.9, 0.9, 0.0, 0.0],
        ),
        // Perplexity
        m(
            "perplexity",
            OpenAiCompletions,
            PERPLEXITY,
            "sonar-pro",
            "Sonar Pro (Perplexity)",
            false,
            false,
            200_000,
            8_192,
            [3.0, 15.0, 0.0, 0.0],
        ),
        m(
            "perplexity",
            OpenAiCompletions,
            PERPLEXITY,
            "sonar-reasoning-pro",
            "Sonar Reasoning Pro",
            true,
            false,
            128_000,
            8_192,
            [2.0, 8.0, 0.0, 0.0],
        ),
        // Moonshot / Kimi
        m(
            "moonshot",
            OpenAiCompletions,
            MOONSHOT,
            "kimi-k2-0711-preview",
            "Kimi K2 (Moonshot)",
            false,
            false,
            131_072,
            32_768,
            [0.6, 2.5, 0.0, 0.0],
        ),
        m(
            "moonshot",
            OpenAiCompletions,
            MOONSHOT,
            "kimi-latest",
            "Kimi Latest",
            false,
            true,
            131_072,
            16_384,
            [0.2, 1.0, 0.0, 0.0],
        ),
        // Alibaba Qwen / DashScope
        m(
            "qwen",
            OpenAiCompletions,
            QWEN,
            "qwen3-coder-plus",
            "Qwen3 Coder Plus",
            false,
            false,
            131_072,
            32_768,
            [1.0, 5.0, 0.0, 0.0],
        ),
        m(
            "qwen",
            OpenAiCompletions,
            QWEN,
            "qwen3-max",
            "Qwen3 Max",
            true,
            false,
            262_144,
            65_536,
            [1.2, 6.0, 0.0, 0.0],
        ),
        // Zhipu AI / GLM
        m(
            "zhipu",
            OpenAiCompletions,
            ZHIPU,
            "glm-4.5",
            "GLM-4.5",
            true,
            false,
            131_072,
            32_768,
            [0.6, 2.2, 0.0, 0.0],
        ),
        m(
            "zhipu",
            OpenAiCompletions,
            ZHIPU,
            "glm-4-flash",
            "GLM-4 Flash",
            false,
            false,
            131_072,
            16_384,
            [0.0; 4],
        ),
        // Local servers
        m(
            "ollama",
            OpenAiCompletions,
            OLLAMA,
            "qwen3-coder",
            "Qwen3 Coder (Ollama)",
            false,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "lmstudio",
            OpenAiCompletions,
            LMSTUDIO,
            "local-model",
            "Local Model (LM Studio)",
            false,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        m(
            "vllm",
            OpenAiCompletions,
            VLLM,
            "default",
            "Served Model (vLLM)",
            false,
            false,
            128_000,
            16_384,
            [0.0; 4],
        ),
        // Offline test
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
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFile {
    #[serde(default)]
    providers: BTreeMap<String, ModelsFileProvider>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFileProvider {
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    api: Option<Api>,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    alt_api_key_envs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_header: Option<AuthHeaderStyle>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    models: Vec<ModelsFileModel>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFileModel {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default)]
    reasoning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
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

    /// Persists a custom provider entry into `<agent_dir>/models.json` atomically,
    /// preserving any other custom providers already defined in the file.
    pub fn save_custom_provider(agent_dir: &Path, spec: &CustomProviderSpec) -> Result<()> {
        let name = spec.name.trim().to_ascii_lowercase();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(AgentError::Invalid(format!(
                "invalid provider id '{name}' (use lowercase letters, digits, '-' or '_')"
            )));
        }
        let base_url = spec.base_url.trim().trim_end_matches('/').to_string();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(AgentError::Invalid(format!(
                "invalid baseUrl '{base_url}' (must start with http:// or https://)"
            )));
        }
        std::fs::create_dir_all(agent_dir)?;
        let path = agent_dir.join("models.json");
        let mut file: ModelsFile = if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            serde_json::from_str(&text)
                .map_err(|e| AgentError::Config(format!("{}: {e}", path.display())))?
        } else {
            ModelsFile::default()
        };

        let mut models = Vec::new();
        if let Some(model_id) = spec
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            models.push(ModelsFileModel {
                id: model_id.to_string(),
                name: Some(format!("{model_id} ({name})")),
                reasoning: false,
                input: Some(default_input()),
                context_window: Some(spec.context_window.unwrap_or(128_000)),
                max_tokens: Some(spec.max_tokens.unwrap_or(16_384)),
                cost: ModelCost::default(),
            });
        }
        file.providers.insert(
            name.clone(),
            ModelsFileProvider {
                display_name: spec
                    .display_name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or(Some(name)),
                base_url: Some(base_url),
                api: Some(spec.api),
                api_key_env: spec.api_key_env.clone().filter(|s| !s.trim().is_empty()),
                alt_api_key_envs: Vec::new(),
                aliases: Vec::new(),
                key_url: None,
                auth_header: if spec.auth_header == AuthHeaderStyle::Default {
                    None
                } else {
                    Some(spec.auth_header)
                },
                headers: spec.headers.clone(),
                models,
            },
        );

        let serialized = serde_json::to_string_pretty(&file)? + "\n";
        let tmp = path.with_file_name(format!(
            "models.json.{}.{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&tmp, serialized)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn merge_json(&mut self, text: &str) -> Result<()> {
        let file: ModelsFile = serde_json::from_str(text)?;
        for (name, p) in file.providers {
            let existing = self.providers.iter().position(|x| x.name == name);
            let base = existing.map(|i| self.providers[i].clone());
            let mut extra_headers = base
                .as_ref()
                .map(|b| b.extra_headers.clone())
                .unwrap_or_default();
            for (k, v) in p.headers {
                extra_headers.insert(k, v);
            }
            let base_url = p
                .base_url
                .or_else(|| base.as_ref().map(|b| b.base_url.clone()))
                .ok_or_else(|| AgentError::Config(format!("provider '{name}' needs a baseUrl")))?;
            let login_methods = base
                .as_ref()
                .map(|b| b.login_methods.clone())
                .unwrap_or_else(|| {
                    if is_local_url(&base_url) {
                        vec![LoginMethod::LocalNoAuth, LoginMethod::ApiKey]
                    } else {
                        vec![LoginMethod::ApiKey]
                    }
                });
            let info = ProviderInfo {
                name: name.clone(),
                display_name: p
                    .display_name
                    .or_else(|| base.as_ref().map(|b| b.display_name.clone()))
                    .unwrap_or_else(|| name.clone()),
                category: base.as_ref().map(|b| b.category).unwrap_or_else(|| {
                    if is_local_url(&base_url) {
                        ProviderCategory::Local
                    } else {
                        ProviderCategory::Custom
                    }
                }),
                api: p
                    .api
                    .or_else(|| base.as_ref().map(|b| b.api))
                    .unwrap_or(Api::OpenAiCompletions),
                base_url,
                api_key_env: p
                    .api_key_env
                    .or_else(|| base.as_ref().and_then(|b| b.api_key_env.clone())),
                alt_api_key_envs: if !p.alt_api_key_envs.is_empty() {
                    p.alt_api_key_envs
                } else {
                    base.as_ref()
                        .map(|b| b.alt_api_key_envs.clone())
                        .unwrap_or_default()
                },
                aliases: if !p.aliases.is_empty() {
                    p.aliases
                } else {
                    base.as_ref().map(|b| b.aliases.clone()).unwrap_or_default()
                },
                key_url: p
                    .key_url
                    .or_else(|| base.as_ref().and_then(|b| b.key_url.clone())),
                auth_header: p
                    .auth_header
                    .or_else(|| base.as_ref().map(|b| b.auth_header))
                    .unwrap_or(AuthHeaderStyle::Default),
                extra_headers,
                login_methods,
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

    /// Looks up a provider by canonical name or case-insensitive alias.
    pub fn provider(&self, name_or_alias: &str) -> Option<&ProviderInfo> {
        let q = name_or_alias.trim();
        self.providers
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(q))
            .or_else(|| {
                self.providers
                    .iter()
                    .find(|p| p.aliases.iter().any(|a| a.eq_ignore_ascii_case(q)))
            })
    }

    pub fn canonical_provider_name(&self, name_or_alias: &str) -> Option<&str> {
        self.provider(name_or_alias).map(|p| p.name.as_str())
    }

    pub fn default_model_for_provider(&self, name_or_alias: &str) -> Option<ModelInfo> {
        let p = self.provider(name_or_alias)?;
        self.models
            .iter()
            .find(|m| m.provider == p.name)
            .cloned()
            .or_else(|| {
                Some(ModelInfo {
                    id: "default".into(),
                    name: format!("{} (default)", p.display()),
                    api: p.api,
                    provider: p.name.clone(),
                    base_url: p.base_url.clone(),
                    reasoning: false,
                    input: default_input(),
                    context_window: 128_000,
                    max_tokens: 16_384,
                    cost: ModelCost::default(),
                })
            })
    }

    /// Resolves `provider` (or alias) + `model_id`. Unknown ids on a known provider get
    /// generic limits so new models work before they are added here.
    pub fn resolve(&self, provider: &str, model_id: &str) -> Result<ModelInfo> {
        let p = self.provider(provider).ok_or_else(|| {
            let names: Vec<_> = self.providers.iter().map(|p| p.name.as_str()).collect();
            AgentError::Config(format!(
                "unknown provider '{provider}' (known: {})",
                names.join(", ")
            ))
        })?;
        if let Some(found) = self
            .models
            .iter()
            .find(|m| m.provider == p.name && m.id == model_id)
        {
            return Ok(found.clone());
        }
        Ok(ModelInfo {
            id: model_id.into(),
            name: model_id.into(),
            api: p.api,
            provider: p.name.clone(),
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
    fn resolves_all_builtin_providers_and_aliases() {
        let r = ModelRegistry::default();
        assert!(r.providers().len() >= 27, "26+ providers plus scripted");
        for (alias, expected) in [
            ("claude", "anthropic"),
            ("gemini", "google"),
            ("google-gemini", "google"),
            ("codex", "openai-codex"),
            ("chatgpt", "openai-codex"),
            ("zen", "opencode"),
            ("opencode-zen", "opencode"),
            ("cmd", "commandcode"),
            ("command-code", "commandcode"),
            ("copilot", "github-copilot"),
            ("gh-models", "github-models"),
            ("or", "openrouter"),
            ("grok", "xai"),
            ("vercel", "vercel-ai-gateway"),
            ("hf", "huggingface"),
            ("nim", "nvidia"),
            ("kimi", "moonshot"),
            ("dashscope", "qwen"),
            ("glm", "zhipu"),
            ("pplx", "perplexity"),
            ("togetherai", "together"),
            ("fireworks-ai", "fireworks"),
        ] {
            let p = r
                .provider(alias)
                .unwrap_or_else(|| panic!("missing alias {alias}"));
            assert_eq!(p.name, expected);
        }
        assert_eq!(
            r.find("gemini/gemini-2.5-flash").unwrap().provider,
            "google"
        );
        assert_eq!(
            r.find("cmd/claude-sonnet-4-5").unwrap().api,
            Api::AnthropicMessages
        );
        assert_eq!(
            r.find("cmd/claude-sonnet-4-5").unwrap().base_url,
            COMMANDCODE_ANTHROPIC
        );
        assert_eq!(r.find("cmd/gpt-5").unwrap().api, Api::OpenAiCompletions);
        assert_eq!(r.find("zen/big-pickle").unwrap().provider, "opencode");
        assert_eq!(
            r.provider("commandcode").unwrap().auth_header,
            AuthHeaderStyle::Both
        );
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
    fn save_custom_provider_round_trips_and_preserves_existing() {
        let dir = std::env::temp_dir().join(format!(
            "ohmyfave-models-custom-{}",
            uuid::Uuid::new_v4().simple()
        ));
        ModelRegistry::save_custom_provider(
            &dir,
            &CustomProviderSpec {
                name: "my-proxy".into(),
                display_name: Some("My Proxy".into()),
                base_url: "https://proxy.example.com/v1/".into(),
                api: Api::OpenAiCompletions,
                api_key_env: Some("MY_PROXY_KEY".into()),
                default_model: Some("coder-v1".into()),
                auth_header: AuthHeaderStyle::Bearer,
                headers: BTreeMap::from([("X-Env".into(), "dev".into())]),
                context_window: Some(65_536),
                max_tokens: Some(8_192),
            },
        )
        .unwrap();
        ModelRegistry::save_custom_provider(
            &dir,
            &CustomProviderSpec {
                name: "local-box".into(),
                display_name: None,
                base_url: "http://127.0.0.1:9000/v1".into(),
                api: Api::OpenAiCompletions,
                api_key_env: None,
                default_model: Some("llama".into()),
                auth_header: AuthHeaderStyle::Default,
                headers: BTreeMap::new(),
                context_window: None,
                max_tokens: None,
            },
        )
        .unwrap();
        let reg = ModelRegistry::load(&dir).unwrap();
        let p = reg.find("my-proxy/coder-v1").unwrap();
        assert_eq!(p.base_url, "https://proxy.example.com/v1");
        assert_eq!(p.context_window, 65_536);
        assert_eq!(
            reg.provider("my-proxy")
                .unwrap()
                .extra_headers
                .get("X-Env")
                .map(String::as_str),
            Some("dev")
        );
        assert!(reg.find("local-box/llama").is_ok());
        assert!(reg.provider("local-box").unwrap().is_local());
        let _ = std::fs::remove_dir_all(dir);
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
