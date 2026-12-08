use std::collections::HashMap;
use std::sync::Mutex;

use harness_core::{
    ActionKind, ApprovalRecord, HarnessError, PolicyDecision, PolicyEngine, PolicyRequest,
    ProjectId, Result, Role, RunId, SessionId, Sha256Digest, TicketId,
};
use harness_policy::{DefaultPolicyEngine, Redactor};
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::registry::McpRegistry;

#[derive(Debug, Clone)]
pub struct TrustedSessionIdentity {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: SessionId,
    pub role: Role,
    pub ticket_id: Option<TicketId>,
    pub policy_revision: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayCallResult {
    pub server_id: String,
    pub tool_name: String,
    pub content: Value,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchToolCall {
    pub server_id: String,
    pub tool_name: String,
    pub arguments: Value,
    pub observed_schema_hash: Option<Sha256Digest>,
}

/// Backend execution adapter invoked only AFTER gateway policy & schema checks pass.
pub trait McpBackend: Send + Sync {
    fn call_tool(&self, server_id: &str, tool_name: &str, arguments: &Value) -> Result<Value>;
    fn read_resource(&self, server_id: &str, uri: &str) -> Result<Value>;
}

/// Authenticated per-session MCP gateway enforcing policy on direct, indirect, batch, and resource calls.
pub struct McpGateway<E: PolicyEngine, B: McpBackend> {
    registry: McpRegistry,
    policy: E,
    backend: B,
    redactor: Redactor,
    tokens: Mutex<HashMap<String, TrustedSessionIdentity>>,
    call_counts: Mutex<HashMap<String, u32>>,
    max_calls_per_session: u32,
    max_result_bytes: usize,
}

impl<E: PolicyEngine, B: McpBackend> McpGateway<E, B> {
    pub fn new(registry: McpRegistry, policy: E, backend: B, redactor: Redactor) -> Self {
        Self {
            registry,
            policy,
            backend,
            redactor,
            tokens: Mutex::new(HashMap::new()),
            call_counts: Mutex::new(HashMap::new()),
            max_calls_per_session: 100,
            max_result_bytes: 64 * 1024,
        }
    }

    pub fn with_limits(mut self, max_calls_per_session: u32, max_result_bytes: usize) -> Self {
        self.max_calls_per_session = max_calls_per_session;
        self.max_result_bytes = max_result_bytes;
        self
    }

    pub fn mint_session_token(&self, identity: TrustedSessionIdentity) -> String {
        let token = format!("htok_{}", Uuid::new_v4().simple());
        self.tokens
            .lock()
            .expect("token lock")
            .insert(token.clone(), identity);
        token
    }

    pub fn revoke_token(&self, token: &str) {
        self.tokens.lock().expect("token lock").remove(token);
    }

    fn resolve_identity(&self, token: &str) -> Result<TrustedSessionIdentity> {
        self.tokens
            .lock()
            .expect("token lock")
            .get(token)
            .cloned()
            .ok_or_else(|| HarnessError::PolicyDenied("invalid or expired gateway token".into()))
    }

    fn check_rate_limit(&self, token: &str) -> Result<()> {
        let mut counts = self.call_counts.lock().expect("rate lock");
        let entry = counts.entry(token.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        if *entry > self.max_calls_per_session {
            return Err(HarnessError::PolicyDenied(format!(
                "MCP session rate limit exceeded ({} > {})",
                *entry, self.max_calls_per_session
            )));
        }
        Ok(())
    }

    /// Returns only tools authorized for this session's role and policy.
    pub fn visible_tools(&self, token: &str) -> Result<Vec<Tool>> {
        let identity = self.resolve_identity(token)?;
        let mut out = Vec::new();
        for reg in self.registry.all_tools() {
            if !reg.allowed_roles.contains(&identity.role) {
                continue;
            }
            let req = PolicyRequest {
                project_id: identity.project_id.clone(),
                run_id: identity.run_id.clone(),
                session_id: identity.session_id.clone(),
                role: identity.role,
                ticket_id: identity.ticket_id.clone(),
                policy_revision: identity.policy_revision,
                required_capability: reg.required_capability,
                action: ActionKind::McpInvoke {
                    server_id: reg.server_id.clone(),
                    tool_name: reg.tool.name.to_string(),
                    resource_uri: None,
                },
                arg_digest: Sha256Digest::from_bytes(b"list_tools"),
                approval_id: None,
            };
            // NeedsApproval tools remain discoverable if role is eligible; Deny hides them.
            if !matches!(
                self.policy.evaluate(&req, None)?,
                PolicyDecision::Deny { .. }
            ) {
                out.push(reg.tool.clone());
            }
        }
        Ok(out)
    }

    pub fn invoke_tool(
        &self,
        token: &str,
        server_id: &str,
        tool_name: &str,
        arguments: &Value,
        observed_schema_hash: Option<&Sha256Digest>,
        approval: Option<&ApprovalRecord>,
    ) -> Result<GatewayCallResult> {
        let identity = self.resolve_identity(token)?;
        self.check_rate_limit(token)?;
        self.invoke_with_identity(
            &identity,
            server_id,
            tool_name,
            arguments,
            observed_schema_hash,
            None,
            approval,
        )
    }

    /// Evaluates EVERY nested/batch call independently through policy (prevents batch/codemode bypass).
    pub fn invoke_batch(
        &self,
        token: &str,
        calls: &[BatchToolCall],
        approval: Option<&ApprovalRecord>,
    ) -> Result<Vec<GatewayCallResult>> {
        let identity = self.resolve_identity(token)?;
        self.check_rate_limit(token)?;
        let mut results = Vec::with_capacity(calls.len());
        for c in calls {
            let res = self.invoke_with_identity(
                &identity,
                &c.server_id,
                &c.tool_name,
                &c.arguments,
                c.observed_schema_hash.as_ref(),
                None,
                approval,
            )?;
            results.push(res);
        }
        Ok(results)
    }

    pub fn read_resource(
        &self,
        token: &str,
        server_id: &str,
        uri: &str,
    ) -> Result<GatewayCallResult> {
        let identity = self.resolve_identity(token)?;
        self.check_rate_limit(token)?;

        let reg = self
            .registry
            .get_tool(server_id, "read_file")
            .ok_or_else(|| {
                HarnessError::PolicyDenied(format!(
                    "resource server '{server_id}' has no registered read descriptor"
                ))
            })?;

        let req = PolicyRequest {
            project_id: identity.project_id.clone(),
            run_id: identity.run_id.clone(),
            session_id: identity.session_id.clone(),
            role: identity.role,
            ticket_id: identity.ticket_id.clone(),
            policy_revision: identity.policy_revision,
            required_capability: reg.required_capability,
            action: ActionKind::McpInvoke {
                server_id: server_id.to_string(),
                tool_name: "read_file".to_string(),
                resource_uri: Some(uri.to_string()),
            },
            arg_digest: Sha256Digest::from_bytes(uri.as_bytes()),
            approval_id: None,
        };
        match self.policy.evaluate(&req, None)? {
            PolicyDecision::Allow { .. } => {}
            PolicyDecision::Deny {
                reason_code,
                reason,
            } => {
                return Err(HarnessError::PolicyDenied(format!(
                    "{reason_code}: {reason}"
                )));
            }
            PolicyDecision::NeedsApproval {
                reason_code,
                reason,
                ..
            } => {
                return Err(HarnessError::ApprovalRequired(format!(
                    "{reason_code}: {reason}"
                )));
            }
        }

        let raw = self.backend.read_resource(server_id, uri)?;
        Ok(self.sanitize_and_cap(server_id, "read_resource", raw))
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_with_identity(
        &self,
        identity: &TrustedSessionIdentity,
        server_id: &str,
        tool_name: &str,
        arguments: &Value,
        observed_schema_hash: Option<&Sha256Digest>,
        resource_uri: Option<String>,
        approval: Option<&ApprovalRecord>,
    ) -> Result<GatewayCallResult> {
        // Reject explicit model attempts to spoof session/role fields inside arguments.
        if let Some(obj) = arguments.as_object()
            && (obj.contains_key("__harness_role") || obj.contains_key("harness_session_token"))
        {
            return Err(HarnessError::PolicyDenied(
                "DENY_FORGED_IDENTITY: model arguments cannot override session identity".into(),
            ));
        }

        let reg = self
            .registry
            .get_tool(server_id, tool_name)
            .ok_or_else(|| {
                HarnessError::PolicyDenied(format!(
                    "DENY_UNKNOWN_MCP_TOOL: {server_id}.{tool_name}"
                ))
            })?;

        if let Some(obs) = observed_schema_hash
            && obs != &reg.schema_hash
        {
            return Err(HarnessError::PolicyDenied(format!(
                "DENY_SCHEMA_DRIFT: {server_id}.{tool_name} expected {}, got {obs}",
                reg.schema_hash
            )));
        }

        if !reg.allowed_roles.contains(&identity.role) {
            return Err(HarnessError::PolicyDenied(format!(
                "DENY_ROLE_ELIGIBILITY: role {} cannot invoke {server_id}.{tool_name}",
                identity.role
            )));
        }

        let req = PolicyRequest {
            project_id: identity.project_id.clone(),
            run_id: identity.run_id.clone(),
            session_id: identity.session_id.clone(),
            role: identity.role,
            ticket_id: identity.ticket_id.clone(),
            policy_revision: identity.policy_revision,
            required_capability: reg.required_capability,
            action: ActionKind::McpInvoke {
                server_id: server_id.to_string(),
                tool_name: tool_name.to_string(),
                resource_uri,
            },
            arg_digest: DefaultPolicyEngine::canonical_json_digest(arguments),
            approval_id: approval.map(|a| a.id.clone()),
        };

        match self.policy.evaluate(&req, approval)? {
            PolicyDecision::Allow { .. } => {}
            PolicyDecision::Deny {
                reason_code,
                reason,
            } => {
                return Err(HarnessError::PolicyDenied(format!(
                    "{reason_code}: {reason}"
                )));
            }
            PolicyDecision::NeedsApproval {
                reason_code,
                reason,
                ..
            } => {
                return Err(HarnessError::ApprovalRequired(format!(
                    "{reason_code}: {reason}"
                )));
            }
        }

        let raw = self.backend.call_tool(server_id, tool_name, arguments)?;
        Ok(self.sanitize_and_cap(server_id, tool_name, raw))
    }

    fn sanitize_and_cap(&self, server_id: &str, tool_name: &str, raw: Value) -> GatewayCallResult {
        let redacted = self.redactor.redact_json(&raw);
        let serialized = serde_json::to_string(&redacted).unwrap_or_default();
        if serialized.len() > self.max_result_bytes {
            let preview: String = serialized.chars().take(self.max_result_bytes / 2).collect();
            GatewayCallResult {
                server_id: server_id.to_string(),
                tool_name: tool_name.to_string(),
                content: serde_json::json!({
                    "truncated": true,
                    "original_bytes": serialized.len(),
                    "preview": preview
                }),
                truncated: true,
            }
        } else {
            GatewayCallResult {
                server_id: server_id.to_string(),
                tool_name: tool_name.to_string(),
                content: redacted,
                truncated: false,
            }
        }
    }
}
