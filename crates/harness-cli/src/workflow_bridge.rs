use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use harness_core::{Capability, HarnessError, Result, Role};
use harness_mcp::McpBackend;
use harness_pi::WorkflowGatewayHooks;
use harness_policy::DefaultPolicyEngine;
use harness_workflow::NativeWorkflowEngine;
use harness_workspace::{FsBroker, SessionIdentity};
use serde_json::{Value, json};

/// Gateway workflow hook implementation backed by the authoritative Rust `NativeWorkflowEngine`.
pub struct LiveWorkflowHooks {
    engine: Arc<Mutex<NativeWorkflowEngine>>,
}

impl LiveWorkflowHooks {
    pub fn new(engine: NativeWorkflowEngine) -> Self {
        Self {
            engine: Arc::new(Mutex::new(engine)),
        }
    }

    pub fn shared_engine(&self) -> Arc<Mutex<NativeWorkflowEngine>> {
        Arc::clone(&self.engine)
    }

    fn with_engine<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&NativeWorkflowEngine) -> Result<T>,
    {
        let guard = self
            .engine
            .lock()
            .map_err(|_| HarnessError::Runtime("workflow engine lock poisoned".into()))?;
        f(&guard)
    }
}

impl WorkflowGatewayHooks for LiveWorkflowHooks {
    fn catalog_json(&self) -> Value {
        self.engine
            .lock()
            .map(|e| e.catalog_json())
            .unwrap_or_else(|_| json!({ "schema_version": 1, "workflows": [], "aliases": {}, "control_commands": [] }))
    }

    fn completions_json(&self, command: &str, prefix: &str) -> Value {
        self.engine
            .lock()
            .map(|e| e.completions_for(command, prefix))
            .unwrap_or_else(|_| json!({ "command": command, "prefix": prefix, "items": [] }))
    }

    fn request_run(&self, command: &str, args: &str, request_id: &str) -> Result<Value> {
        let rec = self.with_engine(|e| e.request_run(command, args, request_id))?;
        serde_json::to_value(rec).map_err(|e| HarnessError::Validation(e.to_string()))
    }

    fn run_status(&self, run_id: Option<&str>) -> Result<Value> {
        self.with_engine(|e| {
            if let Some(id) = run_id {
                let rec = e.get_run(id)?;
                let events = e.read_events(id).unwrap_or_default();
                Ok(json!({ "run": rec, "events": events }))
            } else {
                let runs = e.list_runs()?;
                let latest = runs.first().cloned();
                Ok(json!({ "latest": latest, "runs": runs }))
            }
        })
    }

    fn resume_run(&self, run_id: &str) -> Result<Value> {
        let rec = self.with_engine(|e| e.resume_run(run_id))?;
        serde_json::to_value(rec).map_err(|e| HarnessError::Validation(e.to_string()))
    }

    fn cancel_run(&self, run_id: &str, reason: &str) -> Result<Value> {
        let rec = self.with_engine(|e| e.cancel_run(run_id, reason))?;
        serde_json::to_value(rec).map_err(|e| HarnessError::Validation(e.to_string()))
    }

    fn approve_run(&self, run_id: &str) -> Result<Value> {
        let rec = self.with_engine(|e| e.approve_run(run_id))?;
        serde_json::to_value(rec).map_err(|e| HarnessError::Validation(e.to_string()))
    }
}

/// Real policy-enforced, worktree-confined `McpBackend` delegating file/directory calls to `FsBroker`.
pub struct WorkspaceFsBackend {
    workspace_dir: PathBuf,
    policy: DefaultPolicyEngine,
    identity: SessionIdentity,
}

impl WorkspaceFsBackend {
    pub fn new(workspace_dir: impl AsRef<Path>, identity: SessionIdentity) -> Result<Self> {
        Ok(Self {
            workspace_dir: workspace_dir.as_ref().to_path_buf(),
            policy: DefaultPolicyEngine::with_defaults()?,
            identity,
        })
    }

    fn write_capability_for_role(role: Role) -> Capability {
        match role {
            Role::ProjectManager => Capability::WritePlanningArtifacts,
            Role::FrontEnd => Capability::WriteFrontendSource,
            Role::Testing => Capability::WriteTestArtifacts,
            _ => Capability::WriteBackendSource,
        }
    }

    fn extract_str_arg<'a>(arguments: &'a Value, key: &str, tool: &str) -> Result<&'a str> {
        arguments.get(key).and_then(Value::as_str).ok_or_else(|| {
            HarnessError::Validation(format!("tool '{tool}' requires string argument '{key}'"))
        })
    }
}

impl McpBackend for WorkspaceFsBackend {
    fn call_tool(&self, server_id: &str, tool_name: &str, arguments: &Value) -> Result<Value> {
        let broker = FsBroker::new(&self.workspace_dir, &self.policy, self.identity.clone());
        match (server_id, tool_name) {
            ("local-workspace", "read_file") => {
                let path = Self::extract_str_arg(arguments, "path", tool_name)?;
                let content = broker.read_file(path)?;
                Ok(json!({ "path": path, "content": content }))
            }
            ("local-workspace", "list_dir") => {
                let path = arguments.get("path").and_then(Value::as_str).unwrap_or(".");
                let entries = broker.list_dir(path)?;
                Ok(json!({ "path": path, "entries": entries }))
            }
            ("local-workspace", "write_file") => {
                let path = Self::extract_str_arg(arguments, "path", tool_name)?;
                let content = Self::extract_str_arg(arguments, "content", tool_name)?;
                let cap = Self::write_capability_for_role(self.identity.role);
                broker.write_file(cap, path, content, None)?;
                Ok(json!({ "path": path, "written": true }))
            }
            ("local-workspace", "patch_file") => {
                let path = Self::extract_str_arg(arguments, "path", tool_name)?;
                let target = Self::extract_str_arg(arguments, "target", tool_name)?;
                let replacement = Self::extract_str_arg(arguments, "replacement", tool_name)?;
                let cap = Self::write_capability_for_role(self.identity.role);
                broker.patch_file(cap, path, target, replacement, None)?;
                Ok(json!({ "path": path, "patched": true }))
            }
            _ => Err(HarnessError::PolicyDenied(format!(
                "DENY_UNIMPLEMENTED_OR_DISALLOWED_BACKEND: {server_id}.{tool_name} is not permitted in workspace backend"
            ))),
        }
    }

    fn read_resource(&self, server_id: &str, uri: &str) -> Result<Value> {
        if server_id != "local-workspace" {
            return Err(HarnessError::PolicyDenied(format!(
                "DENY_RESOURCE_SERVER: '{server_id}' cannot be read directly"
            )));
        }
        let rel = uri
            .strip_prefix("workspace://")
            .or_else(|| uri.strip_prefix("file://"))
            .unwrap_or(uri)
            .trim_start_matches('/');
        let broker = FsBroker::new(&self.workspace_dir, &self.policy, self.identity.clone());
        let content = broker.read_file(rel)?;
        Ok(json!({ "server": server_id, "uri": uri, "content": content }))
    }
}
