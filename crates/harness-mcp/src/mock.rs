use std::collections::BTreeMap;

use harness_core::{Capability, HarnessError, Result, Sha256Digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockMcpTool {
    pub name: String,
    pub description: String,
    pub required_capability: Capability,
    pub schema_hash: Sha256Digest,
    pub read_only_hint: bool,
}

/// Deterministic mock MCP server for contract & policy tests (schema drift, batch, oversized results).
#[derive(Debug, Clone)]
pub struct MockMcpServer {
    pub server_id: String,
    pub tools: BTreeMap<String, MockMcpTool>,
    pub drift_tool_schema: bool,
    pub emit_oversized_bytes: Option<usize>,
}

impl MockMcpServer {
    pub fn default_catalog(server_id: impl Into<String>) -> Self {
        let mut tools = BTreeMap::new();
        for (name, cap, hint) in [
            ("repo_read", Capability::ReadProjectSource, true),
            ("repo_write", Capability::WriteBackendSource, false),
            ("ui_preview", Capability::WriteFrontendSource, true),
            ("qa_run", Capability::WriteTestArtifacts, false),
        ] {
            tools.insert(
                name.to_string(),
                MockMcpTool {
                    name: name.to_string(),
                    description: format!("Mock tool {name}"),
                    required_capability: cap,
                    schema_hash: Sha256Digest::from_bytes(name.as_bytes()),
                    read_only_hint: hint,
                },
            );
        }
        Self {
            server_id: server_id.into(),
            tools,
            drift_tool_schema: false,
            emit_oversized_bytes: None,
        }
    }

    pub fn invoke(&self, tool_name: &str, args: &Value) -> Result<Value> {
        let tool = self
            .tools
            .get(tool_name)
            .ok_or_else(|| HarnessError::NotFound(format!("unknown mock MCP tool: {tool_name}")))?;

        if self.drift_tool_schema {
            return Err(HarnessError::PolicyDenied(format!(
                "schema drift detected for {} (expected {})",
                tool.name, tool.schema_hash
            )));
        }

        if let Some(size) = self.emit_oversized_bytes {
            return Ok(json!({ "blob": "x".repeat(size) }));
        }

        Ok(json!({
            "server": self.server_id,
            "tool": tool_name,
            "echo_args": args
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_mcp_simulates_normal_drift_and_oversized_responses() {
        let mut srv = MockMcpServer::default_catalog("mock-fs");
        let ok = srv
            .invoke("repo_read", &json!({"path": "README.md"}))
            .unwrap();
        assert_eq!(ok["tool"], "repo_read");
        assert!(srv.invoke("nonexistent", &json!({})).is_err());

        srv.drift_tool_schema = true;
        assert!(srv.invoke("repo_read", &json!({})).is_err());

        srv.drift_tool_schema = false;
        srv.emit_oversized_bytes = Some(4096);
        let big = srv.invoke("repo_read", &json!({})).unwrap();
        assert_eq!(big["blob"].as_str().unwrap().len(), 4096);
    }
}
