use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_context::SkillRegistry;
use harness_core::{ProjectId, Result, Role, RunId, SessionId, TicketId};
use harness_mcp::{McpBackend, McpGateway, McpRegistry};
use harness_pi::{
    GatewayHttpServer, PINNED_PI_VERSION, PiRpcClient, RoleSessionFactory, WorkflowGatewayHooks,
};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use serde_json::{Value, json};
use uuid::Uuid;

struct EchoBackend;
impl McpBackend for EchoBackend {
    fn call_tool(&self, server_id: &str, tool_name: &str, arguments: &Value) -> Result<Value> {
        Ok(json!({ "server": server_id, "tool": tool_name, "args": arguments }))
    }

    fn read_resource(&self, server_id: &str, uri: &str) -> Result<Value> {
        Ok(json!({ "server": server_id, "uri": uri }))
    }
}

#[derive(Default)]
struct SpyWorkflowHooks {
    dispatched: Mutex<Vec<(String, String, String)>>,
}

impl WorkflowGatewayHooks for SpyWorkflowHooks {
    fn catalog_json(&self) -> Value {
        json!({
            "schema_version": 1,
            "role": "project-manager",
            "workflows": [
                {
                    "id": "onboard",
                    "wf_id": "WF-01",
                    "command": "onboard",
                    "resolved_command": "onboard",
                    "resolved_aliases": [],
                    "priority": "P0",
                    "mutation_class": "read_only",
                    "available_for_role": true,
                    "argument_hint": "[scope]",
                    "summary": "Build repository context map"
                },
                {
                    "id": "plan",
                    "wf_id": "WF-02",
                    "command": "plan",
                    "resolved_command": "plan",
                    "resolved_aliases": [],
                    "priority": "P0",
                    "mutation_class": "scoped_local_write",
                    "available_for_role": true,
                    "argument_hint": "<brief-or-path>",
                    "summary": "Convert brief into validated requirements and tickets"
                },
                {
                    "id": "feature",
                    "wf_id": "WF-03",
                    "command": "feature",
                    "resolved_command": "feature",
                    "resolved_aliases": [],
                    "priority": "P0",
                    "mutation_class": "scoped_local_write",
                    "available_for_role": false,
                    "argument_hint": "<request-or-ticket>",
                    "summary": "Deliver end-to-end feature"
                }
            ]
        })
    }

    fn completions_json(&self, command: &str, prefix: &str) -> Value {
        json!({
            "command": command,
            "items": [{ "value": format!("{prefix}TKT-001"), "label": "Cached ticket" }]
        })
    }

    fn request_run(&self, command: &str, args: &str, request_id: &str) -> Result<Value> {
        self.dispatched.lock().unwrap().push((
            command.to_string(),
            args.to_string(),
            request_id.to_string(),
        ));
        Ok(json!({
            "run_id": "wf-plan-test01",
            "resolved_command": command,
            "normalized_args": args,
            "state": "waiting_approval",
            "verdict": "pending",
        }))
    }

    fn run_status(&self, run_id: Option<&str>) -> Result<Value> {
        Ok(json!({ "run_id": run_id.unwrap_or("wf-plan-test01"), "state": "waiting_approval" }))
    }

    fn resume_run(&self, run_id: &str) -> Result<Value> {
        Ok(json!({ "run_id": run_id, "state": "running" }))
    }

    fn cancel_run(&self, run_id: &str, reason: &str) -> Result<Value> {
        Ok(json!({ "run_id": run_id, "state": "cancelled", "reason": reason }))
    }

    fn approve_run(&self, run_id: &str) -> Result<Value> {
        Ok(json!({ "run_id": run_id, "state": "succeeded" }))
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn locate_real_pi(cli_extra_args: Vec<String>) -> Option<(String, Vec<String>, Option<String>)> {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let cli_js_windows = appdata.map(|d| {
        d.join("npm")
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-coding-agent")
            .join("dist")
            .join("cli.js")
    });

    if let Some(cli_js) = cli_js_windows.filter(|p| p.exists()) {
        let mut args = vec![cli_js.to_string_lossy().into_owned()];
        args.extend(cli_extra_args);
        Some(("node".to_string(), args, Some("pi.cmd".to_string())))
    } else if Command::new("pi").arg("--version").output().is_ok() {
        Some(("pi".to_string(), cli_extra_args, Some("pi".to_string())))
    } else {
        None
    }
}

#[tokio::test]
async fn real_pi_0851_registers_native_workflow_slash_commands_and_dispatches_plan_once() {
    let root = repo_root();
    let fake_ext = root
        .join("fixtures")
        .join("pi-protocol")
        .join("fake-provider-ext.ts");
    let Some((program, pre_args, version_prog)) = locate_real_pi(vec![
        "-e".to_string(),
        fake_ext.to_string_lossy().into_owned(),
        "--provider".to_string(),
        "harness-fake".to_string(),
        "--model".to_string(),
        "fake-1".to_string(),
    ]) else {
        eprintln!("SKIPPING native_commands_tests: pi binary not installed");
        return;
    };

    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let skills = SkillRegistry::load_from_dir(&root.join("skills")).unwrap();
    let mcp_reg = Arc::new(McpRegistry::load_embedded_defaults().unwrap());
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let gateway = Arc::new(McpGateway::new(
        (*mcp_reg).clone(),
        policy,
        EchoBackend,
        Redactor::default(),
    ));

    let state_root = std::env::temp_dir().join(format!("ohmyfave-wf-cmd-{}", Uuid::new_v4()));
    let proj = ProjectId::new("proj-wf-cmd").unwrap();
    let run = RunId::new("run-wf-cmd").unwrap();
    let sess = SessionId::new("sess-wf-cmd").unwrap();
    let bridge = root.join("pi-bridge").join("src").join("harness-bridge.ts");
    let factory = RoleSessionFactory::new(&bridge).unwrap();

    let (mut mat, token) = factory
        .materialize_session(
            &gateway,
            &skills,
            &profiles[&Role::ProjectManager],
            &proj,
            &run,
            &sess,
            Some(TicketId::new("TKT-001").unwrap()),
            &root,
            &state_root,
            "http://127.0.0.1:0",
            &program,
            pre_args,
        )
        .unwrap();

    let spy_wf = Arc::new(SpyWorkflowHooks::default());
    let server = GatewayHttpServer::start_with_extensions(
        gateway,
        mcp_reg,
        token.clone(),
        None,
        Some(spy_wf.clone()),
    )
    .await
    .unwrap();

    mat.launch_config.extra_env = vec![
        ("HARNESS_GATEWAY_URL".into(), server.base_url()),
        ("HARNESS_SESSION_TOKEN".into(), token),
    ];
    mat.launch_config.expected_version = Some(PINNED_PI_VERSION.to_string());
    mat.launch_config.version_check_program = version_prog;

    let client = PiRpcClient::spawn(&mat.launch_config).await.unwrap();
    let _inv = server
        .wait_for_inventory(Duration::from_secs(10))
        .await
        .unwrap();

    // 1. Native `get_commands` RPC returns registered bundled workflow slash commands without any LLM call!
    let cmds = client.get_commands().await.unwrap();
    let names: Vec<&str> = cmds
        .get("commands")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .collect();
    assert!(names.contains(&"plan"), "missing native /plan in {names:?}");
    assert!(
        names.contains(&"workflows"),
        "missing native /workflows in {names:?}"
    );
    assert!(
        names.contains(&"workflow-status"),
        "missing native /workflow-status in {names:?}"
    );

    // 2. Native `/plan` invocation dispatches `POST /workflows/run` exactly once cleanly.
    let resp = client
        .send_command(json!({ "type": "prompt", "message": "/plan Add password reset" }))
        .await
        .unwrap();
    assert!(resp.success);
    {
        let dispatched = spy_wf.dispatched.lock().unwrap();
        assert_eq!(dispatched.len(), 1);
        assert_eq!(dispatched[0].0, "plan");
        assert_eq!(dispatched[0].1, "Add password reset");
    }

    // 3. Normal plain chat continues to work cleanly alongside workflows.
    let settled = client
        .prompt_and_settle("Plain chat [SCENARIO:basic-text]", Duration::from_secs(15))
        .await
        .unwrap();
    assert!(
        settled
            .assistant_text
            .as_deref()
            .unwrap_or("")
            .contains("FAKE_PROVIDER_OK")
    );

    client.shutdown().await.unwrap();
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&state_root);
}
