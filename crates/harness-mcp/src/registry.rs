use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::Arc;

use harness_core::{Capability, HarnessError, Result, Role, Sha256Digest};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const APPROVED_SERVERS_TOML: &str = include_str!("../../../config/mcp/approved-servers.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Stdio,
    StreamableHttp,
    MockLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpToolConfig {
    pub name: String,
    pub description: String,
    pub required_capability: Capability,
    pub allowed_roles: BTreeSet<Role>,
    pub input_schema_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    pub id: String,
    pub transport: McpTransport,
    pub version: String,
    pub digest: String,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub secret_refs: Vec<String>,
    #[serde(default)]
    pub allow_local_dev: bool,
    pub risk: RiskLevel,
    #[serde(default)]
    pub tools: Vec<McpToolConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedServersFile {
    servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone)]
pub struct RegisteredTool {
    pub server_id: String,
    pub tool: Tool,
    pub required_capability: Capability,
    pub allowed_roles: BTreeSet<Role>,
    pub schema_hash: Sha256Digest,
}

#[derive(Debug, Clone)]
pub struct RegisteredServer {
    pub config: McpServerConfig,
    pub tools: BTreeMap<String, RegisteredTool>,
}

/// Validates HTTP egress URLs against SSRF / private / link-local / metadata destinations.
pub fn validate_egress_url(url: &str, allow_local_dev: bool) -> Result<()> {
    let lower = url.to_ascii_lowercase();
    if lower.contains('@') {
        return Err(HarnessError::PolicyDenied(format!(
            "embedded userinfo forbidden in MCP URL: {url}"
        )));
    }
    let after_scheme = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if allow_local_dev && url.starts_with("http://127.0.0.1") {
        return Ok(());
    } else {
        return Err(HarnessError::PolicyDenied(format!(
            "MCP HTTP URL must use https:// (got {url})"
        )));
    };

    let host_port = after_scheme.split('/').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port
            .trim_start_matches('[')
            .split(']')
            .next()
            .unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    if host.is_empty() {
        return Err(HarnessError::Validation("empty host in MCP URL".into()));
    }
    let host_l = host.to_ascii_lowercase();
    if !allow_local_dev
        && (host_l == "localhost" || host_l.ends_with(".local") || host_l.ends_with(".internal"))
    {
        return Err(HarnessError::PolicyDenied(format!(
            "local/internal hostname rejected for MCP egress: {host}"
        )));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        let is_forbidden = match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_multicast()
            }
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified() || v6.is_unique_local(),
        };
        if is_forbidden && !(allow_local_dev && ip.is_loopback()) {
            return Err(HarnessError::PolicyDenied(format!(
                "private/loopback/metadata IP rejected for MCP egress: {ip}"
            )));
        }
    }
    Ok(())
}

/// Vetted registry of approved MCP servers and pinned tool schemas.
#[derive(Debug, Clone, Default)]
pub struct McpRegistry {
    servers: BTreeMap<String, RegisteredServer>,
}

impl McpRegistry {
    pub fn load_embedded_defaults() -> Result<Self> {
        Self::from_toml_str(APPROVED_SERVERS_TOML)
    }

    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let parsed: ApprovedServersFile = toml::from_str(raw)
            .map_err(|e| HarnessError::Validation(format!("invalid MCP registry TOML: {e}")))?;

        let mut servers = BTreeMap::new();
        for srv in parsed.servers {
            if let Some(url) = &srv.url {
                validate_egress_url(url, srv.allow_local_dev)?;
            }
            for sref in &srv.secret_refs {
                if sref.contains('=') || sref.starts_with("sk-") || sref.starts_with("ghp_") {
                    return Err(HarnessError::Validation(format!(
                        "secret_refs must contain env/key names, not raw secret values: {sref}"
                    )));
                }
            }

            let mut tools = BTreeMap::new();
            for tc in &srv.tools {
                let schema_obj: JsonObject =
                    serde_json::from_str(&tc.input_schema_json).map_err(|e| {
                        HarnessError::Validation(format!(
                            "invalid tool input schema JSON for {}.{}: {e}",
                            srv.id, tc.name
                        ))
                    })?;
                let schema_hash = canonical_schema_hash(&Value::Object(schema_obj.clone()));
                let mut tool = Tool::new(
                    tc.name.clone(),
                    tc.description.clone(),
                    Arc::new(schema_obj),
                );
                // Annotations are untrusted hints only, never used for authorization.
                tool.annotations = Some(ToolAnnotations::default());

                tools.insert(
                    tc.name.clone(),
                    RegisteredTool {
                        server_id: srv.id.clone(),
                        tool,
                        required_capability: tc.required_capability,
                        allowed_roles: tc.allowed_roles.clone(),
                        schema_hash,
                    },
                );
            }
            servers.insert(srv.id.clone(), RegisteredServer { config: srv, tools });
        }
        Ok(Self { servers })
    }

    pub fn list_servers(&self) -> Vec<&McpServerConfig> {
        self.servers.values().map(|s| &s.config).collect()
    }

    pub fn get_tool(&self, server_id: &str, tool_name: &str) -> Option<&RegisteredTool> {
        self.servers.get(server_id)?.tools.get(tool_name)
    }

    pub fn all_tools(&self) -> Vec<&RegisteredTool> {
        self.servers
            .values()
            .flat_map(|s| s.tools.values())
            .collect()
    }
}

pub fn canonical_schema_hash(schema: &Value) -> Sha256Digest {
    let bytes = serde_json::to_vec(schema).unwrap_or_default();
    Sha256Digest::from_bytes(&bytes)
}
