//! Multi-provider authentication store, credential resolution, OAuth 2.0
//! Device Code / PKCE browser flows, external CLI credential import, and
//! live connection testing.
//!
//! Credentials live in `<agent_dir>/auth.json` (mode `0600` on Unix) using a
//! Pi-compatible shape:
//! - `"provider": "sk-..."` (legacy raw string)
//! - `"provider": {"type": "api_key", "key": "sk-..."}`
//! - `"provider": {"type": "oauth", "access": "...", "refresh": "...", "expires": ...}`

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::abort::AbortSignal;
use crate::error::{AgentError, ProviderErrorKind, Result};
use crate::model::{
    Api, AuthHeaderStyle, LoginMethod, ModelRegistry, ProviderCategory, ProviderInfo,
};

pub const GITHUB_COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
pub const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
pub const GITHUB_DEVICE_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
pub const GITHUB_COPILOT_TOKEN_EXCHANGE_URL: &str =
    "https://api.github.com/copilot_internal/v2/token";

pub const OPENAI_CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const OPENAI_CODEX_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
pub const OPENAI_CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

fn now_epoch_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Masks a secret for display: never returns the full secret.
pub fn mask_secret(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.eq_ignore_ascii_case("public") {
        return "public".to_string();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let prefix_len = if trimmed.starts_with("sk-ant-") {
        7
    } else if trimmed.starts_with("sk-or-") || trimmed.starts_with("oc_sk_") {
        6
    } else if trimmed.starts_with("gho_")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("ghu_")
        || trimmed.starts_with("cmd_")
    {
        4
    } else {
        3
    };
    let prefix: String = chars.iter().take(prefix_len).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

/// One stored credential entry in `<agent_dir>/auth.json`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthEntry {
    ApiKey {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<i64>,
    },
    OAuth {
        access: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh: Option<String>,
        /// Unix timestamp (seconds) when `access` expires, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        /// Exchanged short-lived API session token (e.g. GitHub Copilot token).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_expires: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<i64>,
    },
}

impl fmt::Debug for AuthEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey {
                key,
                label,
                updated_at,
            } => f
                .debug_struct("ApiKey")
                .field("key", &mask_secret(key))
                .field("label", label)
                .field("updated_at", updated_at)
                .finish(),
            Self::OAuth {
                access,
                refresh,
                expires,
                token_url,
                client_id,
                account_id,
                session_token,
                session_expires,
                updated_at,
            } => f
                .debug_struct("OAuth")
                .field("access", &mask_secret(access))
                .field("has_refresh", &refresh.is_some())
                .field("expires", expires)
                .field("token_url", token_url)
                .field("client_id", client_id)
                .field("account_id", account_id)
                .field("has_session_token", &session_token.is_some())
                .field("session_expires", session_expires)
                .field("updated_at", updated_at)
                .finish(),
        }
    }
}

impl AuthEntry {
    pub fn api_key(key: impl Into<String>, label: Option<String>) -> Self {
        Self::ApiKey {
            key: key.into().trim().to_string(),
            label,
            updated_at: Some(now_epoch_secs()),
        }
    }

    pub fn is_oauth(&self) -> bool {
        matches!(self, Self::OAuth { .. })
    }

    pub fn is_expired(&self) -> bool {
        match self {
            Self::ApiKey { .. } => false,
            Self::OAuth { expires, .. } => expires.is_some_and(|exp| exp <= now_epoch_secs() + 60),
        }
    }

    pub fn effective_secret(&self) -> Option<&str> {
        match self {
            Self::ApiKey { key, .. } => (!key.trim().is_empty()).then_some(key.as_str()),
            Self::OAuth {
                access,
                session_token,
                session_expires,
                ..
            } => {
                if let Some(st) = session_token.as_deref()
                    && !st.trim().is_empty()
                    && session_expires.is_none_or(|exp| exp > now_epoch_secs() + 30)
                {
                    return Some(st);
                }
                (!access.trim().is_empty()).then_some(access.as_str())
            }
        }
    }

    pub fn from_json_value(v: &Value) -> Option<Self> {
        match v {
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| Self::api_key(t, None))
            }
            Value::Object(o) => {
                let kind = o
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("api_key")
                    .to_ascii_lowercase();
                if kind == "oauth" || (o.contains_key("access") && !o.contains_key("key")) {
                    let access = o
                        .get("access")
                        .or_else(|| o.get("access_token"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?
                        .to_string();
                    let refresh = o
                        .get("refresh")
                        .or_else(|| o.get("refresh_token"))
                        .and_then(Value::as_str)
                        .map(String::from);
                    let expires = o
                        .get("expires")
                        .or_else(|| o.get("expires_at"))
                        .and_then(Value::as_i64)
                        // Normalize millisecond timestamps (some Pi builds store ms)
                        .map(|ts| if ts > 10_000_000_000 { ts / 1000 } else { ts });
                    let token_url = o.get("token_url").and_then(Value::as_str).map(String::from);
                    let client_id = o.get("client_id").and_then(Value::as_str).map(String::from);
                    let account_id = o
                        .get("account_id")
                        .or_else(|| o.get("accountId"))
                        .and_then(Value::as_str)
                        .map(String::from);
                    let session_token = o
                        .get("session_token")
                        .and_then(Value::as_str)
                        .map(String::from);
                    let session_expires = o.get("session_expires").and_then(Value::as_i64);
                    let updated_at = o.get("updated_at").and_then(Value::as_i64);
                    Some(Self::OAuth {
                        access,
                        refresh,
                        expires,
                        token_url,
                        client_id,
                        account_id,
                        session_token,
                        session_expires,
                        updated_at,
                    })
                } else {
                    let key = o
                        .get("key")
                        .or_else(|| o.get("api_key"))
                        .or_else(|| o.get("apiKey"))
                        .or_else(|| o.get("token"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?
                        .to_string();
                    let label = o.get("label").and_then(Value::as_str).map(String::from);
                    let updated_at = o.get("updated_at").and_then(Value::as_i64);
                    Some(Self::ApiKey {
                        key,
                        label,
                        updated_at,
                    })
                }
            }
            _ => None,
        }
    }
}

/// Persistent store backed by `<agent_dir>/auth.json`.
#[derive(Debug, Clone, Default)]
pub struct AuthStore {
    pub entries: BTreeMap<String, AuthEntry>,
}

impl AuthStore {
    pub fn path(agent_dir: &Path) -> PathBuf {
        agent_dir.join("auth.json")
    }

    pub fn load(agent_dir: &Path) -> Result<Self> {
        let path = Self::path(agent_dir);
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)?;
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let raw: Value = serde_json::from_str(&text)
            .map_err(|e| AgentError::Config(format!("{}: {e}", path.display())))?;
        let mut entries = BTreeMap::new();
        if let Value::Object(map) = raw {
            for (k, v) in map {
                if let Some(entry) = AuthEntry::from_json_value(&v) {
                    entries.insert(k, entry);
                }
            }
        }
        Ok(Self { entries })
    }

    /// Writes `auth.json` atomically via temp file + rename, restricting mode to `0600` on Unix.
    pub fn save(&self, agent_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(agent_dir)?;
        let path = Self::path(agent_dir);
        let serialized = serde_json::to_string_pretty(&self.entries)? + "\n";
        let tmp = path.with_file_name(format!(
            "auth.json.{}.{}.tmp",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&tmp, serialized)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn get(&self, provider: &str) -> Option<&AuthEntry> {
        self.entries.get(provider)
    }

    pub fn set_api_key(
        &mut self,
        provider: impl Into<String>,
        key: impl Into<String>,
        label: Option<String>,
    ) {
        self.entries
            .insert(provider.into(), AuthEntry::api_key(key, label));
    }

    pub fn set_oauth(&mut self, provider: impl Into<String>, entry: AuthEntry) {
        self.entries.insert(provider.into(), entry);
    }

    pub fn remove(&mut self, provider: &str) -> bool {
        self.entries.remove(provider).is_some()
    }

    pub fn clear_all(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        n
    }

    /// Returns all stored secret strings so the redactor can scrub them from logs/output.
    pub fn stored_secrets(&self) -> Vec<String> {
        let mut out = Vec::new();
        for entry in self.entries.values() {
            match entry {
                AuthEntry::ApiKey { key, .. } => {
                    if key.len() >= 8 && !key.eq_ignore_ascii_case("public") {
                        out.push(key.clone());
                    }
                }
                AuthEntry::OAuth {
                    access,
                    refresh,
                    session_token,
                    ..
                } => {
                    for s in [
                        Some(access.as_str()),
                        refresh.as_deref(),
                        session_token.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if s.len() >= 8 {
                            out.push(s.to_string());
                        }
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum AuthSource {
    Env(String),
    AuthFileApiKey,
    AuthFileOAuth { expired: bool },
    LocalNoAuth,
    None,
}

impl AuthSource {
    pub fn label(&self) -> String {
        match self {
            Self::Env(var) => format!("env:{var}"),
            Self::AuthFileApiKey => "auth.json (api_key)".into(),
            Self::AuthFileOAuth { expired: false } => "auth.json (oauth)".into(),
            Self::AuthFileOAuth { expired: true } => "auth.json (oauth expired)".into(),
            Self::LocalNoAuth => "local (no auth)".into(),
            Self::None => "not connected".into(),
        }
    }

    pub fn is_connected(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone)]
pub struct ResolvedAuth {
    pub provider: String,
    pub secret: Option<String>,
    pub is_oauth: bool,
    pub source: AuthSource,
}

impl fmt::Debug for ResolvedAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedAuth")
            .field("provider", &self.provider)
            .field("secret", &self.secret.as_deref().map(mask_secret))
            .field("is_oauth", &self.is_oauth)
            .field("source", &self.source)
            .finish()
    }
}

impl ResolvedAuth {
    pub fn has_credentials(&self) -> bool {
        self.secret.is_some()
    }
}

/// Resolves credentials for `provider` (or alias): primary env var -> alt env vars -> `auth.json` -> local no-auth.
pub fn resolve_auth(registry: &ModelRegistry, provider: &str, agent_dir: &Path) -> ResolvedAuth {
    resolve_auth_with_env(registry, provider, agent_dir, |k| std::env::var(k).ok())
}

pub fn resolve_auth_with_env(
    registry: &ModelRegistry,
    provider: &str,
    agent_dir: &Path,
    get_env: impl Fn(&str) -> Option<String>,
) -> ResolvedAuth {
    let p_info = registry.provider(provider);
    let canonical = p_info.map(|p| p.name.as_str()).unwrap_or(provider);

    if let Some(info) = p_info {
        for var in info.all_api_key_envs() {
            if let Some(v) = get_env(var) {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return ResolvedAuth {
                        provider: canonical.to_string(),
                        secret: Some(trimmed.to_string()),
                        is_oauth: false,
                        source: AuthSource::Env(var.to_string()),
                    };
                }
            }
        }
    }

    if let Ok(store) = AuthStore::load(agent_dir) {
        let entry = store
            .get(canonical)
            .or_else(|| p_info.and_then(|info| info.aliases.iter().find_map(|a| store.get(a))));
        if let Some(entry) = entry {
            let expired = entry.is_expired();
            let is_oauth = entry.is_oauth();
            if let Some(secret) = entry.effective_secret() {
                return ResolvedAuth {
                    provider: canonical.to_string(),
                    secret: Some(secret.to_string()),
                    is_oauth,
                    source: if is_oauth {
                        AuthSource::AuthFileOAuth { expired }
                    } else {
                        AuthSource::AuthFileApiKey
                    },
                };
            }
        }
    }

    if p_info.is_some_and(|p| p.is_local() && p.api != Api::Scripted) {
        return ResolvedAuth {
            provider: canonical.to_string(),
            secret: None,
            is_oauth: false,
            source: AuthSource::LocalNoAuth,
        };
    }

    ResolvedAuth {
        provider: canonical.to_string(),
        secret: None,
        is_oauth: false,
        source: AuthSource::None,
    }
}

/// Safe, secret-free summary of a provider's connection state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatus {
    pub provider: String,
    pub display_name: String,
    pub category: ProviderCategory,
    pub api: Api,
    pub base_url: String,
    pub connected: bool,
    pub source: AuthSource,
    pub source_label: String,
    pub masked_key: Option<String>,
    pub env_var: Option<String>,
    pub alt_env_vars: Vec<String>,
    pub aliases: Vec<String>,
    pub key_url: Option<String>,
    pub auth_header: AuthHeaderStyle,
    pub login_methods: Vec<LoginMethod>,
    pub model_count: usize,
    pub default_model: Option<String>,
    pub is_local: bool,
}

pub fn provider_statuses(registry: &ModelRegistry, agent_dir: &Path) -> Vec<ProviderStatus> {
    provider_statuses_with_env(registry, agent_dir, |k| std::env::var(k).ok())
}

pub fn provider_statuses_with_env(
    registry: &ModelRegistry,
    agent_dir: &Path,
    get_env: impl Fn(&str) -> Option<String>,
) -> Vec<ProviderStatus> {
    let mut out = Vec::new();
    for p in registry.providers() {
        if p.api == Api::Scripted {
            continue;
        }
        let resolved = resolve_auth_with_env(registry, &p.name, agent_dir, &get_env);
        let model_count = registry
            .models()
            .iter()
            .filter(|m| m.provider == p.name)
            .count();
        let default_model = registry
            .models()
            .iter()
            .find(|m| m.provider == p.name)
            .map(|m| format!("{}/{}", m.provider, m.id));
        let masked_key = resolved.secret.as_deref().map(mask_secret);
        out.push(ProviderStatus {
            provider: p.name.clone(),
            display_name: p.display().to_string(),
            category: p.category,
            api: p.api,
            base_url: p.base_url.clone(),
            connected: resolved.source.is_connected(),
            source_label: resolved.source.label(),
            source: resolved.source,
            masked_key,
            env_var: p.api_key_env.clone(),
            alt_env_vars: p.alt_api_key_envs.clone(),
            aliases: p.aliases.clone(),
            key_url: p.key_url.clone(),
            auth_header: p.auth_header,
            login_methods: p.login_methods.clone(),
            model_count,
            default_model,
            is_local: p.is_local(),
        });
    }
    out
}

/// Connected non-local providers (i.e. providers with real API keys or OAuth tokens).
pub fn connected_remote_providers(
    registry: &ModelRegistry,
    agent_dir: &Path,
) -> Vec<ProviderStatus> {
    provider_statuses(registry, agent_dir)
        .into_iter()
        .filter(|s| s.connected && !matches!(s.source, AuthSource::LocalNoAuth))
        .collect()
}

// ---------------------------------------------------------------------------
// OAuth 2.0 Device Code Flow (RFC 8628 — GitHub Copilot & extensible)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DeviceFlowConfig {
    pub client_id: String,
    pub device_code_url: String,
    pub token_url: String,
    pub scope: String,
}

impl DeviceFlowConfig {
    pub fn github_copilot() -> Self {
        Self {
            client_id: GITHUB_COPILOT_CLIENT_ID.to_string(),
            device_code_url: GITHUB_DEVICE_CODE_URL.to_string(),
            token_url: GITHUB_DEVICE_TOKEN_URL.to_string(),
            scope: "read:user".to_string(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default = "default_device_expires")]
    pub expires_in: u64,
    #[serde(default = "default_device_interval")]
    pub interval: u64,
}

fn default_device_expires() -> u64 {
    900
}

fn default_device_interval() -> u64 {
    5
}

pub async fn start_device_flow(
    client: &reqwest::Client,
    config: &DeviceFlowConfig,
) -> Result<DeviceAuthorization> {
    let resp = client
        .post(&config.device_code_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(format!(
            "client_id={}&scope={}",
            url_encode(&config.client_id),
            url_encode(&config.scope)
        ))
        .send()
        .await
        .map_err(|e| {
            AgentError::provider(
                ProviderErrorKind::Network,
                format!("device flow start: {e}"),
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(AgentError::Provider {
            kind: ProviderErrorKind::Auth,
            message: format!(
                "device flow rejected: {}",
                body.chars().take(240).collect::<String>()
            ),
            status: Some(status),
            retry_after: None,
        });
    }
    resp.json::<DeviceAuthorization>().await.map_err(|e| {
        AgentError::provider(
            ProviderErrorKind::Protocol,
            format!("invalid device auth response: {e}"),
        )
    })
}

pub async fn poll_device_flow(
    client: &reqwest::Client,
    config: &DeviceFlowConfig,
    auth: &DeviceAuthorization,
    abort: &AbortSignal,
) -> Result<AuthEntry> {
    let deadline = Instant::now() + Duration::from_secs(auth.expires_in.max(10));
    let mut interval = Duration::from_secs(auth.interval.max(1));

    loop {
        if Instant::now() >= deadline {
            return Err(AgentError::provider(
                ProviderErrorKind::Auth,
                "device login expired before authorization completed",
            ));
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            () = abort.cancelled() => return Err(AgentError::Aborted),
        }
        let body = format!(
            "client_id={}&device_code={}&grant_type={}",
            url_encode(&config.client_id),
            url_encode(&auth.device_code),
            url_encode("urn:ietf:params:oauth:grant-type:device_code")
        );
        let resp = client
            .post(&config.token_url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| {
                AgentError::provider(
                    ProviderErrorKind::Network,
                    format!("device token poll: {e}"),
                )
            })?;
        let data: Value = resp.json().await.map_err(|e| {
            AgentError::provider(
                ProviderErrorKind::Protocol,
                format!("invalid token response: {e}"),
            )
        })?;
        if let Some(access) = data["access_token"].as_str().filter(|s| !s.is_empty()) {
            let refresh = data["refresh_token"].as_str().map(String::from);
            let expires = data["expires_in"].as_i64().map(|s| now_epoch_secs() + s);
            return Ok(AuthEntry::OAuth {
                access: access.to_string(),
                refresh,
                expires,
                token_url: Some(config.token_url.clone()),
                client_id: Some(config.client_id.clone()),
                account_id: None,
                session_token: None,
                session_expires: None,
                updated_at: Some(now_epoch_secs()),
            });
        }
        match data["error"].as_str().unwrap_or("") {
            "authorization_pending" => continue,
            "slow_down" => {
                interval += Duration::from_secs(5);
                continue;
            }
            "expired_token" => {
                return Err(AgentError::provider(
                    ProviderErrorKind::Auth,
                    "device code expired; please run /login again",
                ));
            }
            "access_denied" => {
                return Err(AgentError::provider(
                    ProviderErrorKind::Auth,
                    "authorization was denied in browser",
                ));
            }
            other => {
                let desc = data["error_description"]
                    .as_str()
                    .unwrap_or("unknown OAuth error");
                return Err(AgentError::provider(
                    ProviderErrorKind::Auth,
                    format!("device login failed ({other}): {desc}"),
                ));
            }
        }
    }
}

/// Exchanges a GitHub OAuth token (`gho_`/`ghu_`) for a short-lived Copilot API token.
pub async fn exchange_github_copilot_token(
    client: &reqwest::Client,
    github_token: &str,
    exchange_url: &str,
) -> Result<(String, i64)> {
    let resp = client
        .get(exchange_url)
        .header("Authorization", format!("token {github_token}"))
        .header("Accept", "application/json")
        .header("Editor-Version", "vscode/1.99.0")
        .header("Editor-Plugin-Version", "copilot-chat/0.26.0")
        .header("Copilot-Integration-Id", "vscode-chat")
        .send()
        .await
        .map_err(|e| {
            AgentError::provider(
                ProviderErrorKind::Network,
                format!("copilot token exchange: {e}"),
            )
        })?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(AgentError::Provider {
            kind: ProviderErrorKind::Auth,
            message: format!(
                "copilot token exchange failed: {}",
                body.chars().take(240).collect::<String>()
            ),
            status: Some(status),
            retry_after: None,
        });
    }
    let data: Value = resp.json().await.map_err(|e| {
        AgentError::provider(
            ProviderErrorKind::Protocol,
            format!("invalid copilot token payload: {e}"),
        )
    })?;
    let token = data["token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::provider(
                ProviderErrorKind::Protocol,
                "copilot token exchange missing 'token' field",
            )
        })?
        .to_string();
    let expires_at = data["expires_at"]
        .as_i64()
        .unwrap_or_else(|| now_epoch_secs() + 1500);
    Ok((token, expires_at))
}

// ---------------------------------------------------------------------------
// OAuth 2.0 PKCE Browser Flow (RFC 7636 — OpenAI Codex & extensible)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PkceFlowConfig {
    pub client_id: String,
    pub authorize_url: String,
    pub token_url: String,
    pub scope: String,
    pub redirect_path: String,
}

impl PkceFlowConfig {
    pub fn openai_codex() -> Self {
        Self {
            client_id: OPENAI_CODEX_CLIENT_ID.to_string(),
            authorize_url: OPENAI_CODEX_AUTHORIZE_URL.to_string(),
            token_url: OPENAI_CODEX_TOKEN_URL.to_string(),
            scope: "openid profile email offline_access".to_string(),
            redirect_path: "/auth/callback".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceChallenge {
    /// Generates a fresh CSPRNG-backed PKCE verifier, S256 challenge, and CSRF state.
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        raw[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        raw[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let hash = Sha256::digest(verifier.as_bytes());
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash);
        let state = uuid::Uuid::new_v4().simple().to_string();
        Self {
            verifier,
            challenge,
            state,
        }
    }
}

pub fn build_pkce_authorize_url(
    config: &PkceFlowConfig,
    pkce: &PkceChallenge,
    redirect_uri: &str,
) -> String {
    let sep = if config.authorize_url.contains('?') {
        "&"
    } else {
        "?"
    };
    format!(
        "{}{sep}response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        config.authorize_url,
        url_encode(&config.client_id),
        url_encode(redirect_uri),
        url_encode(&config.scope),
        url_encode(&pkce.challenge),
        url_encode(&pkce.state),
    )
}

/// Binds a loopback-only HTTP listener for the OAuth redirect callback.
pub async fn bind_callback_listener(
    port: Option<u16>,
    redirect_path: &str,
) -> Result<(TcpListener, String)> {
    let bind_port = port.unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", bind_port))
        .await
        .map_err(|e| AgentError::Config(format!("failed to bind OAuth callback listener: {e}")))?;
    let actual_port = listener.local_addr()?.port();
    let path = if redirect_path.starts_with('/') {
        redirect_path.to_string()
    } else {
        format!("/{redirect_path}")
    };
    Ok((listener, format!("http://127.0.0.1:{actual_port}{path}")))
}

/// Waits for a single HTTP GET redirect carrying `?code=...&state=...`.
/// Fails closed if `state` does not match `expected_state` (CSRF protection).
pub async fn wait_for_pkce_callback(
    listener: TcpListener,
    expected_state: &str,
    timeout: Duration,
    abort: &AbortSignal,
) -> Result<String> {
    let (mut sock, _) = tokio::select! {
        res = tokio::time::timeout(timeout, listener.accept()) => match res {
            Err(_) => return Err(AgentError::provider(ProviderErrorKind::Auth, "OAuth login timed out waiting for browser callback")),
            Ok(r) => r?,
        },
        () = abort.cancelled() => return Err(AgentError::Aborted),
    };
    let mut buf = [0u8; 8192];
    let n = sock.read(&mut buf).await.unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let target = req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params = parse_query(query);

    if let Some(err) = params.get("error") {
        let desc = params
            .get("error_description")
            .map(String::as_str)
            .unwrap_or("authorization failed");
        let html = format!(
            "<html><body><h2>OhMyFAVE Login Failed</h2><p>{err}: {desc}</p><p>You may close this tab.</p></body></html>"
        );
        let resp = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
        return Err(AgentError::provider(
            ProviderErrorKind::Auth,
            format!("OAuth error '{err}': {desc}"),
        ));
    }

    let state = params.get("state").map(String::as_str).unwrap_or("");
    if state != expected_state {
        let html = "<html><body><h2>OhMyFAVE Login Rejected</h2><p>Invalid OAuth state parameter.</p></body></html>";
        let resp = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
        return Err(AgentError::provider(
            ProviderErrorKind::Auth,
            "OAuth state mismatch (possible CSRF); login rejected",
        ));
    }

    let code = params
        .get("code")
        .filter(|s| !s.is_empty())
        .cloned()
        .ok_or_else(|| {
            AgentError::provider(
                ProviderErrorKind::Auth,
                "OAuth callback did not contain an authorization code",
            )
        })?;

    let html = "<html><body style=\"font-family:sans-serif;padding:2rem\"><h2>OhMyFAVE Connected</h2><p>Authentication complete. You can close this window and return to your terminal.</p></body></html>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
    Ok(code)
}

/// Parses either a pasted redirect URL (`http://.../?code=...&state=...`) or a bare code.
pub fn parse_manual_code_or_url(input: &str, expected_state: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AgentError::Invalid(
            "authorization code cannot be empty".into(),
        ));
    }
    if let Some((_, query)) = trimmed.split_once('?') {
        let params = parse_query(query.split('#').next().unwrap_or(query));
        if let Some(state) = params.get("state")
            && state != expected_state
        {
            return Err(AgentError::provider(
                ProviderErrorKind::Auth,
                "pasted OAuth URL state mismatch; login rejected",
            ));
        }
        return params
            .get("code")
            .filter(|s| !s.is_empty())
            .cloned()
            .ok_or_else(|| AgentError::Invalid("no 'code' query parameter found in URL".into()));
    }
    Ok(trimmed.to_string())
}

pub async fn exchange_pkce_code(
    client: &reqwest::Client,
    config: &PkceFlowConfig,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<AuthEntry> {
    let body = format!(
        "grant_type=authorization_code&client_id={}&code={}&code_verifier={}&redirect_uri={}",
        url_encode(&config.client_id),
        url_encode(code),
        url_encode(verifier),
        url_encode(redirect_uri),
    );
    let resp = client
        .post(&config.token_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            AgentError::provider(ProviderErrorKind::Network, format!("token exchange: {e}"))
        })?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(AgentError::Provider {
            kind: ProviderErrorKind::Auth,
            message: format!(
                "OAuth token exchange failed: {}",
                text.chars().take(240).collect::<String>()
            ),
            status: Some(status),
            retry_after: None,
        });
    }
    let data: Value = resp.json().await.map_err(|e| {
        AgentError::provider(
            ProviderErrorKind::Protocol,
            format!("invalid token JSON: {e}"),
        )
    })?;
    let access = data["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::provider(
                ProviderErrorKind::Protocol,
                "token response missing access_token",
            )
        })?
        .to_string();
    let refresh = data["refresh_token"].as_str().map(String::from);
    let expires = data["expires_in"].as_i64().map(|s| now_epoch_secs() + s);
    let account_id = data["account_id"].as_str().map(String::from);
    Ok(AuthEntry::OAuth {
        access,
        refresh,
        expires,
        token_url: Some(config.token_url.clone()),
        client_id: Some(config.client_id.clone()),
        account_id,
        session_token: None,
        session_expires: None,
        updated_at: Some(now_epoch_secs()),
    })
}

pub async fn refresh_oauth_token(client: &reqwest::Client, entry: &AuthEntry) -> Result<AuthEntry> {
    let AuthEntry::OAuth {
        refresh: Some(refresh),
        token_url: Some(token_url),
        client_id,
        account_id,
        ..
    } = entry
    else {
        return Err(AgentError::provider(
            ProviderErrorKind::Auth,
            "OAuth entry cannot be refreshed (missing refresh_token or token_url)",
        ));
    };
    let mut body = format!(
        "grant_type=refresh_token&refresh_token={}",
        url_encode(refresh)
    );
    if let Some(cid) = client_id {
        body.push_str(&format!("&client_id={}", url_encode(cid)));
    }
    let resp = client
        .post(token_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            AgentError::provider(ProviderErrorKind::Network, format!("token refresh: {e}"))
        })?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(AgentError::Provider {
            kind: ProviderErrorKind::Auth,
            message: format!(
                "OAuth token refresh failed: {}",
                text.chars().take(240).collect::<String>()
            ),
            status: Some(status),
            retry_after: None,
        });
    }
    let data: Value = resp.json().await.map_err(|e| {
        AgentError::provider(
            ProviderErrorKind::Protocol,
            format!("invalid refresh JSON: {e}"),
        )
    })?;
    let access = data["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AgentError::provider(
                ProviderErrorKind::Protocol,
                "refresh response missing access_token",
            )
        })?
        .to_string();
    let new_refresh = data["refresh_token"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| refresh.clone());
    let expires = data["expires_in"].as_i64().map(|s| now_epoch_secs() + s);
    Ok(AuthEntry::OAuth {
        access,
        refresh: Some(new_refresh),
        expires,
        token_url: Some(token_url.clone()),
        client_id: client_id.clone(),
        account_id: account_id.clone(),
        session_token: None,
        session_expires: None,
        updated_at: Some(now_epoch_secs()),
    })
}

/// Resolves credentials and refreshes an expired OAuth token in `auth.json` when possible.
pub async fn resolve_fresh_auth(
    client: &reqwest::Client,
    registry: &ModelRegistry,
    provider: &str,
    agent_dir: &Path,
) -> ResolvedAuth {
    let resolved = resolve_auth(registry, provider, agent_dir);
    if !matches!(resolved.source, AuthSource::AuthFileOAuth { expired: true }) {
        return resolved;
    }
    let canonical = registry
        .canonical_provider_name(provider)
        .unwrap_or(provider);
    if let Ok(mut store) = AuthStore::load(agent_dir)
        && let Some(entry) = store.get(canonical).cloned()
        && let Ok(refreshed) = refresh_oauth_token(client, &entry).await
    {
        store.set_oauth(canonical, refreshed);
        let _ = store.save(agent_dir);
        return resolve_auth(registry, canonical, agent_dir);
    }
    resolved
}

/// Best-effort browser opener for OAuth flows. Never fails login if unavailable.
pub fn open_browser(url: &str) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://127.0.0.1")) {
        return false;
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }
}

// ---------------------------------------------------------------------------
// External CLI Credential Import
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalImportCandidate {
    pub provider: String,
    pub source_name: String,
    pub source_path: PathBuf,
    pub is_oauth: bool,
    pub masked_key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub imported: Vec<ExternalImportCandidate>,
    pub skipped: Vec<String>,
}

struct DiscoveredSecret {
    candidate: ExternalImportCandidate,
    entry: AuthEntry,
}

fn scan_external_secrets(home_dir: &Path, registry: &ModelRegistry) -> Vec<DiscoveredSecret> {
    let mut found = Vec::new();
    let mut push_entry = |provider_raw: &str, source_name: &str, path: &Path, entry: AuthEntry| {
        let Some(canonical) = registry.canonical_provider_name(provider_raw) else {
            return;
        };
        let Some(secret) = entry.effective_secret() else {
            return;
        };
        found.push(DiscoveredSecret {
            candidate: ExternalImportCandidate {
                provider: canonical.to_string(),
                source_name: source_name.to_string(),
                source_path: path.to_path_buf(),
                is_oauth: entry.is_oauth(),
                masked_key: mask_secret(secret),
            },
            entry,
        });
    };

    // 1. Standard JSON map auth files (Pi, OpenCode, Command Code)
    let mut map_sources = vec![
        ("pi", home_dir.join(".pi/agent/auth.json")),
        ("opencode", home_dir.join(".local/share/opencode/auth.json")),
        ("opencode", home_dir.join(".opencode/auth.json")),
        ("commandcode", home_dir.join(".commandcode/auth.json")),
    ];
    if let Some(appdata) = std::env::var_os("APPDATA") {
        map_sources.push((
            "opencode",
            PathBuf::from(appdata).join("opencode/auth.json"),
        ));
    }
    for (src_name, path) in map_sources {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        // Command Code may store a single top-level token/apiKey object
        if src_name == "commandcode"
            && (map.contains_key("apiKey")
                || map.contains_key("api_key")
                || map.contains_key("token")
                || map.contains_key("accessToken"))
            && let Some(key) = map
                .get("apiKey")
                .or_else(|| map.get("api_key"))
                .or_else(|| map.get("token"))
                .or_else(|| map.get("accessToken"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        {
            push_entry(
                "commandcode",
                src_name,
                &path,
                AuthEntry::api_key(key, Some("imported from commandcode".into())),
            );
            continue;
        }
        for (k, v) in &map {
            if let Some(entry) = AuthEntry::from_json_value(v) {
                push_entry(k, src_name, &path, entry);
            }
        }
    }

    // 2. OpenAI Codex CLI (`~/.codex/auth.json`)
    let codex_path = home_dir.join(".codex/auth.json");
    if let Ok(text) = std::fs::read_to_string(&codex_path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
    {
        if let Some(api_key) = val.get("OPENAI_API_KEY").and_then(Value::as_str)
            && !api_key.trim().is_empty()
        {
            push_entry(
                "openai",
                "codex-cli",
                &codex_path,
                AuthEntry::api_key(api_key, Some("imported from codex".into())),
            );
        }
        if let Some(access) = val.pointer("/tokens/access_token").and_then(Value::as_str)
            && !access.trim().is_empty()
        {
            let refresh = val
                .pointer("/tokens/refresh_token")
                .and_then(Value::as_str)
                .map(String::from);
            let account_id = val
                .pointer("/tokens/account_id")
                .and_then(Value::as_str)
                .map(String::from);
            push_entry(
                "openai-codex",
                "codex-cli",
                &codex_path,
                AuthEntry::OAuth {
                    access: access.to_string(),
                    refresh,
                    expires: None,
                    token_url: Some(OPENAI_CODEX_TOKEN_URL.to_string()),
                    client_id: Some(OPENAI_CODEX_CLIENT_ID.to_string()),
                    account_id,
                    session_token: None,
                    session_expires: None,
                    updated_at: Some(now_epoch_secs()),
                },
            );
        }
    }

    // 3. GitHub Copilot (`~/.config/github-copilot/{hosts,apps}.json`)
    for rel in [
        ".config/github-copilot/hosts.json",
        ".config/github-copilot/apps.json",
    ] {
        let path = home_dir.join(rel);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(token) = map.values().find_map(|v| {
            v.get("oauth_token")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        }) {
            push_entry(
                "github-copilot",
                "github-copilot-cli",
                &path,
                AuthEntry::OAuth {
                    access: token.to_string(),
                    refresh: None,
                    expires: None,
                    token_url: None,
                    client_id: Some(GITHUB_COPILOT_CLIENT_ID.to_string()),
                    account_id: None,
                    session_token: None,
                    session_expires: None,
                    updated_at: Some(now_epoch_secs()),
                },
            );
            break;
        }
    }

    found
}

pub fn discover_external_credentials(
    home_dir: &Path,
    registry: &ModelRegistry,
) -> Vec<ExternalImportCandidate> {
    scan_external_secrets(home_dir, registry)
        .into_iter()
        .map(|d| d.candidate)
        .collect()
}

pub fn import_external_credentials(
    home_dir: &Path,
    agent_dir: &Path,
    registry: &ModelRegistry,
    filter_provider: Option<&str>,
) -> Result<ImportReport> {
    let filter_canon = filter_provider
        .map(|f| {
            registry
                .canonical_provider_name(f)
                .map(str::to_string)
                .ok_or_else(|| AgentError::Invalid(format!("unknown provider '{f}'")))
        })
        .transpose()?;
    let discovered = scan_external_secrets(home_dir, registry);
    let mut store = AuthStore::load(agent_dir)?;
    let mut report = ImportReport::default();
    let mut seen_providers = std::collections::BTreeSet::new();

    for item in discovered {
        if let Some(ref want) = filter_canon
            && &item.candidate.provider != want
        {
            continue;
        }
        if !seen_providers.insert(item.candidate.provider.clone()) {
            report.skipped.push(format!(
                "{} (duplicate from {})",
                item.candidate.provider, item.candidate.source_name
            ));
            continue;
        }
        store
            .entries
            .insert(item.candidate.provider.clone(), item.entry);
        report.imported.push(item.candidate);
    }

    if !report.imported.is_empty() {
        store.save(agent_dir)?;
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Live Connection Test & Model Discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResult {
    pub provider: String,
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub model_count: usize,
    pub sample_models: Vec<String>,
    pub message: String,
}

fn models_url_for_provider(info: &ProviderInfo) -> String {
    let base = info.base_url.trim_end_matches('/');
    match info.api {
        Api::AnthropicMessages => format!("{base}/v1/models"),
        _ => format!("{base}/models"),
    }
}

/// Tests connectivity against a provider's `/models` endpoint (15s timeout).
pub async fn test_provider_connection(
    client: &reqwest::Client,
    registry: &ModelRegistry,
    provider: &str,
    agent_dir: &Path,
) -> Result<ConnectionTestResult> {
    let info = registry
        .provider(provider)
        .ok_or_else(|| AgentError::Config(format!("unknown provider '{provider}'")))?
        .clone();
    if info.api == Api::Scripted {
        return Ok(ConnectionTestResult {
            provider: info.name,
            ok: true,
            status: None,
            latency_ms: 0,
            model_count: 1,
            sample_models: vec!["scripted".into()],
            message: "offline scripted provider ready".into(),
        });
    }
    let auth = resolve_fresh_auth(client, registry, &info.name, agent_dir).await;
    if auth.secret.is_none() && !info.is_local() {
        return Ok(ConnectionTestResult {
            provider: info.name.clone(),
            ok: false,
            status: None,
            latency_ms: 0,
            model_count: 0,
            sample_models: Vec::new(),
            message: format!("no credentials configured (run /login {})", info.name),
        });
    }

    let url = models_url_for_provider(&info);
    let mut req = client.get(&url).timeout(Duration::from_secs(15));
    if let Some(secret) = auth.secret.as_deref() {
        req = apply_auth_headers(req, info.api, info.auth_header, auth.is_oauth, secret);
    }
    if info.api == Api::AnthropicMessages {
        req = req.header("anthropic-version", "2023-06-01");
    }
    for (k, v) in &info.extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }

    let start = Instant::now();
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(ConnectionTestResult {
                provider: info.name,
                ok: false,
                status: None,
                latency_ms: start.elapsed().as_millis() as u64,
                model_count: 0,
                sample_models: Vec::new(),
                message: format!("connection failed: {e}"),
            });
        }
    };
    let latency_ms = start.elapsed().as_millis() as u64;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();

    if status == 401 || status == 403 {
        return Ok(ConnectionTestResult {
            provider: info.name,
            ok: false,
            status: Some(status),
            latency_ms,
            model_count: 0,
            sample_models: Vec::new(),
            message: format!("authentication rejected (HTTP {status})"),
        });
    }
    if !(200..300).contains(&status) {
        return Ok(ConnectionTestResult {
            provider: info.name,
            ok: false,
            status: Some(status),
            latency_ms,
            model_count: 0,
            sample_models: Vec::new(),
            message: format!(
                "HTTP {status}: {}",
                body.chars().take(160).collect::<String>()
            ),
        });
    }
    let mut models = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(&body)
        && let Some(arr) = v
            .get("data")
            .or_else(|| v.get("models"))
            .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
            {
                models.push(id.to_string());
            }
        }
    }
    let sample_models: Vec<String> = models.iter().take(5).cloned().collect();
    let message = if models.is_empty() {
        format!("connected (HTTP {status}, {latency_ms}ms)")
    } else {
        format!("connected ({} models, {latency_ms}ms)", models.len())
    };
    Ok(ConnectionTestResult {
        provider: info.name,
        ok: true,
        status: Some(status),
        latency_ms,
        model_count: models.len(),
        sample_models,
        message,
    })
}

/// Applies provider authentication headers according to API style and `AuthHeaderStyle`.
pub(crate) fn apply_auth_headers(
    req: reqwest::RequestBuilder,
    api: Api,
    style: AuthHeaderStyle,
    is_oauth: bool,
    secret: &str,
) -> reqwest::RequestBuilder {
    match style {
        AuthHeaderStyle::Bearer => req.bearer_auth(secret),
        AuthHeaderStyle::XApiKey => req.header("x-api-key", secret),
        AuthHeaderStyle::Both => req.header("x-api-key", secret).bearer_auth(secret),
        AuthHeaderStyle::Default => match (api, is_oauth) {
            (Api::AnthropicMessages, false) => req.header("x-api-key", secret),
            _ => req.bearer_auth(secret),
        },
    }
}

// ---------------------------------------------------------------------------
// Minimal RFC 3986 percent-encoding / query decoding (no extra deps)
// ---------------------------------------------------------------------------

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let mut bytes = Vec::with_capacity(s.len());
    let raw = s.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'+' => {
                bytes.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < raw.len() => {
                let hex = std::str::from_utf8(&raw[i + 1..i + 3]).unwrap_or("");
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    bytes.push(val);
                    i += 3;
                } else {
                    bytes.push(raw[i]);
                    i += 1;
                }
            }
            b => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(url_decode(k), url_decode(v));
    }
    map
}

pub fn format_provider_status_table(statuses: &[ProviderStatus]) -> String {
    let mut out = String::from(
        "Providers (use /login <provider> to connect, /logout <provider> to remove):\n",
    );
    let mut categories = [
        ProviderCategory::Frontier,
        ProviderCategory::CodingGateway,
        ProviderCategory::Aggregator,
        ProviderCategory::FastInference,
        ProviderCategory::Local,
        ProviderCategory::Custom,
    ];
    categories.sort_by_key(|c| c.sort_order());
    for cat in categories {
        let rows: Vec<&ProviderStatus> = statuses.iter().filter(|s| s.category == cat).collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("\n[{}]\n", cat.label()));
        for s in rows {
            let dot = if s.connected { "●" } else { "○" };
            let aliases = if s.aliases.is_empty() {
                String::new()
            } else {
                format!(" ({})", s.aliases.join(", "))
            };
            let detail = match (&s.masked_key, &s.source) {
                (Some(masked), AuthSource::Env(v)) => format!("connected via env:{v} ({masked})"),
                (Some(masked), AuthSource::AuthFileApiKey) => {
                    format!("connected via auth.json ({masked})")
                }
                (Some(masked), AuthSource::AuthFileOAuth { expired: false }) => {
                    format!("connected via oauth ({masked})")
                }
                (Some(masked), AuthSource::AuthFileOAuth { expired: true }) => {
                    format!("oauth expired ({masked})")
                }
                (_, AuthSource::LocalNoAuth) => format!("local {}", s.base_url),
                _ => match &s.env_var {
                    Some(v) => format!("set {v} or /login {}", s.provider),
                    None => format!("/login {}", s.provider),
                },
            };
            out.push_str(&format!(
                "  {dot} {:<18} {:<26} {detail}{aliases}\n",
                s.provider, s.display_name
            ));
        }
    }
    let connected = statuses
        .iter()
        .filter(|s| s.connected && !matches!(s.source, AuthSource::LocalNoAuth))
        .count();
    out.push_str(&format!(
        "\n{connected} remote provider(s) connected. ● connected  ○ not configured"
    ));
    out
}

/// Ensures `auth.json` entries for `provider` carry a fresh GitHub Copilot session token when needed.
pub async fn ensure_copilot_session_token(
    client: &reqwest::Client,
    agent_dir: &Path,
    exchange_url: &str,
) -> Option<String> {
    let mut store = AuthStore::load(agent_dir).ok()?;
    let entry = store.get("github-copilot")?.clone();
    match entry {
        AuthEntry::OAuth {
            access,
            refresh,
            expires,
            token_url,
            client_id,
            account_id,
            session_token,
            session_expires,
            ..
        } => {
            if let Some(st) = session_token.as_deref()
                && !st.trim().is_empty()
                && session_expires.is_some_and(|exp| exp > now_epoch_secs() + 60)
            {
                return Some(st.to_string());
            }
            if (access.starts_with("gho_")
                || access.starts_with("ghu_")
                || access.starts_with("ghp_"))
                && let Ok((st, exp)) =
                    exchange_github_copilot_token(client, &access, exchange_url).await
            {
                store.set_oauth(
                    "github-copilot",
                    AuthEntry::OAuth {
                        access,
                        refresh,
                        expires,
                        token_url,
                        client_id,
                        account_id,
                        session_token: Some(st.clone()),
                        session_expires: Some(exp),
                        updated_at: Some(now_epoch_secs()),
                    },
                );
                let _ = store.save(agent_dir);
                return Some(st);
            }
            Some(access)
        }
        AuthEntry::ApiKey { key, .. } => Some(key),
    }
}

/// Suppresses unused-warning on `json!` if not needed in this module.
#[allow(dead_code)]
fn _keep_json_import() -> Value {
    json!({})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(label: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "ohmyfave-auth-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn auth_store_round_trips_api_key_oauth_and_legacy_formats() {
        let dir = tmp("store");
        std::fs::write(
            dir.join("auth.json"),
            r#"{
              "anthropic": "sk-ant-legacy1234567890",
              "opencode": {"type": "api_key", "key": "oc_sk_abcdefghijklmnop"},
              "openai-codex": {"type": "oauth", "access": "eyJhbGciOiJIUzI1NiJ9.payload.sig", "refresh": "rt_1234567890", "expires": 9999999999}
            }"#,
        )
        .unwrap();
        let mut store = AuthStore::load(&dir).unwrap();
        assert_eq!(store.entries.len(), 3);
        let debug_str = format!("{:?}", store.get("opencode").unwrap());
        assert!(
            !debug_str.contains("abcdefghijklmnop"),
            "Debug must redact secrets"
        );
        assert!(debug_str.contains("oc_sk_"));
        assert!(debug_str.contains("mnop"));

        let secrets = store.stored_secrets();
        assert!(secrets.contains(&"oc_sk_abcdefghijklmnop".to_string()));
        assert!(secrets.contains(&"rt_1234567890".to_string()));

        store.set_api_key("commandcode", "cmd_secret_token_9999", None);
        store.save(&dir).unwrap();
        let mut reloaded = AuthStore::load(&dir).unwrap();
        assert_eq!(
            reloaded.get("commandcode").unwrap().effective_secret(),
            Some("cmd_secret_token_9999")
        );
        assert!(reloaded.remove("anthropic"));
        assert!(!reloaded.remove("nonexistent"));
        assert_eq!(reloaded.clear_all(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolution_precedence_env_over_alt_env_over_auth_file() {
        let dir = tmp("precedence");
        let reg = ModelRegistry::default();
        let mut store = AuthStore::default();
        store.set_api_key("google", "file-key-123456789", None);
        store.save(&dir).unwrap();

        let from_file = resolve_auth_with_env(&reg, "gemini", &dir, |_| None);
        assert_eq!(from_file.provider, "google");
        assert_eq!(from_file.source, AuthSource::AuthFileApiKey);
        assert_eq!(from_file.secret.as_deref(), Some("file-key-123456789"));

        let from_alt = resolve_auth_with_env(&reg, "gemini", &dir, |k| {
            (k == "GOOGLE_API_KEY").then(|| "alt-key-123456789".to_string())
        });
        assert_eq!(from_alt.source, AuthSource::Env("GOOGLE_API_KEY".into()));
        assert_eq!(from_alt.secret.as_deref(), Some("alt-key-123456789"));

        let from_primary = resolve_auth_with_env(&reg, "gemini", &dir, |k| match k {
            "GEMINI_API_KEY" => Some("primary-key-123456".to_string()),
            "GOOGLE_API_KEY" => Some("alt-key-123456789".to_string()),
            _ => None,
        });
        assert_eq!(
            from_primary.source,
            AuthSource::Env("GEMINI_API_KEY".into())
        );
        assert_eq!(from_primary.secret.as_deref(), Some("primary-key-123456"));

        let local = resolve_auth_with_env(&reg, "ollama", &dir, |_| None);
        assert_eq!(local.source, AuthSource::LocalNoAuth);
        assert!(local.secret.is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_credentials_from_external_cli_configs() {
        let home = tmp("home");
        let agent = tmp("agent");
        let reg = ModelRegistry::default();

        std::fs::create_dir_all(home.join(".pi/agent")).unwrap();
        std::fs::write(
            home.join(".pi/agent/auth.json"),
            r#"{"anthropic": {"type": "api_key", "key": "sk-ant-pi-1234567890"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".local/share/opencode")).unwrap();
        std::fs::write(
            home.join(".local/share/opencode/auth.json"),
            r#"{"opencode": {"type": "api_key", "key": "oc_sk_opencode_123456"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".commandcode")).unwrap();
        std::fs::write(
            home.join(".commandcode/auth.json"),
            r#"{"apiKey": "cmd_from_cli_123456"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/auth.json"),
            r#"{"tokens": {"access_token": "eyJcodexToken123456789", "refresh_token": "rt_codex_987654"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".config/github-copilot")).unwrap();
        std::fs::write(
            home.join(".config/github-copilot/hosts.json"),
            r#"{"github.com": {"oauth_token": "ghu_copilot_token_12345"}}"#,
        )
        .unwrap();

        let report = import_external_credentials(&home, &agent, &reg, None).unwrap();
        let providers: Vec<&str> = report
            .imported
            .iter()
            .map(|c| c.provider.as_str())
            .collect();
        for want in [
            "anthropic",
            "opencode",
            "commandcode",
            "openai-codex",
            "github-copilot",
        ] {
            assert!(
                providers.contains(&want),
                "missing imported {want}: {providers:?}"
            );
        }
        let store = AuthStore::load(&agent).unwrap();
        assert_eq!(
            store.get("commandcode").unwrap().effective_secret(),
            Some("cmd_from_cli_123456")
        );
        assert!(store.get("openai-codex").unwrap().is_oauth());
        assert!(store.get("github-copilot").unwrap().is_oauth());

        let _ = std::fs::remove_dir_all(home);
        let _ = std::fs::remove_dir_all(agent);
    }

    #[test]
    fn pkce_challenge_and_manual_code_parsing_validate_state() {
        let pkce = PkceChallenge::generate();
        assert!(pkce.verifier.len() >= 43);
        assert!(!pkce.challenge.contains('='));
        let cfg = PkceFlowConfig::openai_codex();
        let url = build_pkce_authorize_url(&cfg, &pkce, "http://127.0.0.1:1455/auth/callback");
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("state={}", pkce.state)));

        let code = parse_manual_code_or_url(
            &format!(
                "http://127.0.0.1:1455/auth/callback?code=abc123&state={}",
                pkce.state
            ),
            &pkce.state,
        )
        .unwrap();
        assert_eq!(code, "abc123");

        let bad = parse_manual_code_or_url(
            "http://127.0.0.1:1455/auth/callback?code=abc123&state=wrong",
            &pkce.state,
        );
        assert!(bad.is_err(), "state mismatch must fail closed");

        assert_eq!(
            parse_manual_code_or_url("raw_code_xyz", &pkce.state).unwrap(),
            "raw_code_xyz"
        );
    }

    #[test]
    fn mask_secret_hides_middle() {
        assert_eq!(mask_secret("sk-ant-1234567890abcd"), "sk-ant-••••abcd");
        assert_eq!(mask_secret("oc_sk_1234567890wxyz"), "oc_sk_••••wxyz");
        assert_eq!(mask_secret("short"), "••••");
        assert_eq!(mask_secret("public"), "public");
        assert_eq!(mask_secret(""), "");
    }
}
