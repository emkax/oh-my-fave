use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use harness_cli::workflow_bridge::{LiveWorkflowHooks, WorkspaceFsBackend};
use harness_context::SkillRegistry;
use harness_core::{HarnessError, ProjectId, Role, RunId, SessionId, TicketId};
use harness_mcp::{McpBackend, McpGateway, McpRegistry};
use harness_pi::{
    GatewayHttpServer, PINNED_PI_VERSION, PiRpcClient, RoleSessionFactory, WorkflowGatewayHooks,
};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use harness_workflow::{
    NativeWorkflowEngine, PI_BUILTIN_COMMANDS, WorkflowCatalog, WorkflowRunState,
    capture_workspace_fingerprint,
};
use harness_workspace::SessionIdentity;
use serde_json::{Value, json};
use uuid::Uuid;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn init_git_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("server")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"sec-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("server/app.rs"),
        "pub fn greet() -> &'static str { \"ok\" }\n",
    )
    .unwrap();

    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.email", "test@example.invalid"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name", "Security Parity"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "."])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap();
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
async fn pw014_real_pi_e2e_workflows_plain_chat_parity_and_security_isolation() {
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
        eprintln!("SKIPPING pw014 real Pi check: pi binary not installed on PATH");
        return;
    };

    let tmp = std::env::temp_dir().join(format!("ohmyfave-pw014-{}", Uuid::new_v4().simple()));
    let ws = tmp.join("ws");
    let state_root = tmp.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);
    let fp_before = capture_workspace_fingerprint(&ws);

    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let skills = SkillRegistry::load_from_dir(&root.join("skills")).unwrap();
    let mcp_reg = Arc::new(McpRegistry::load_embedded_defaults().unwrap());
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let proj = ProjectId::new("proj-pw014").unwrap();
    let run = RunId::new("run-pw014").unwrap();
    let sess = SessionId::new("sess-pw014").unwrap();

    let backend = WorkspaceFsBackend::new(
        &ws,
        SessionIdentity {
            project_id: proj.clone(),
            run_id: run.clone(),
            session_id: sess.clone(),
            role: Role::GodMode,
            ticket_id: None,
            policy_revision: 0,
        },
    )
    .unwrap();
    let gateway = Arc::new(McpGateway::new(
        (*mcp_reg).clone(),
        policy,
        backend,
        Redactor::default(),
    ));

    let bridge = root.join("pi-bridge").join("src").join("harness-bridge.ts");
    let factory = RoleSessionFactory::new(&bridge).unwrap();
    let (mut mat, token) = factory
        .materialize_session(
            &gateway,
            &skills,
            &profiles[&Role::GodMode],
            &proj,
            &run,
            &sess,
            Some(TicketId::new("TKT-014").unwrap()),
            &ws,
            &state_root,
            "http://127.0.0.1:0",
            &program,
            pre_args,
        )
        .unwrap();

    let engine = NativeWorkflowEngine::new(proj.clone(), &ws, &state_root, Role::GodMode).unwrap();
    let catalog_path = mat.agent_dir.join("workflow-catalog.json");
    fs::write(
        &catalog_path,
        serde_json::to_vec_pretty(&engine.catalog_json()).unwrap(),
    )
    .unwrap();
    let hooks = Arc::new(LiveWorkflowHooks::new(engine));

    let server = GatewayHttpServer::start_with_extensions(
        gateway,
        mcp_reg,
        token.clone(),
        None,
        Some(hooks.clone() as Arc<dyn WorkflowGatewayHooks>),
    )
    .await
    .unwrap();

    mat.launch_config.extra_env = vec![
        ("HARNESS_GATEWAY_URL".into(), server.base_url()),
        ("HARNESS_SESSION_TOKEN".into(), token),
        (
            "HARNESS_WORKFLOW_CATALOG_PATH".into(),
            catalog_path.to_string_lossy().into_owned(),
        ),
    ];
    mat.launch_config.expected_version = Some(PINNED_PI_VERSION.to_string());
    mat.launch_config.version_check_program = version_prog;

    let client = PiRpcClient::spawn(&mat.launch_config).await.unwrap();
    let _inv = server
        .wait_for_inventory(Duration::from_secs(10))
        .await
        .unwrap();

    // 1. Registered commands contain all 15 workflows, aliases, controls & zero Pi collisions
    let cmds = client.get_commands().await.unwrap();
    let names: Vec<&str> = cmds
        .get("commands")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .collect();
    let bundled = WorkflowCatalog::load_embedded_defaults().unwrap();
    for entry in bundled.entries() {
        assert!(
            names.contains(&entry.resolved_command.as_str()),
            "missing /{} in real Pi commands: {names:?}",
            entry.resolved_command
        );
        assert!(
            !PI_BUILTIN_COMMANDS.contains(&entry.resolved_command.as_str()),
            "collision with Pi built-in: {}",
            entry.resolved_command
        );
    }
    for extra in [
        "fix",
        "ship",
        "workflows",
        "workflow-status",
        "workflow-resume",
        "workflow-cancel",
    ] {
        assert!(names.contains(&extra), "missing /{extra} in Pi commands");
    }

    let server_before = fs::read_to_string(ws.join("server/app.rs")).unwrap();
    let cargo_before = fs::read_to_string(ws.join("Cargo.toml")).unwrap();

    // 2a. Read-only `/onboard` and `/review` leave workspace fingerprint completely untouched
    for prompt in ["/onboard", "/review server"] {
        let resp = client
            .send_command(json!({ "type": "prompt", "message": prompt }))
            .await
            .unwrap();
        assert!(
            resp.success,
            "failed dispatching '{prompt}': {:?}",
            resp.error
        );
    }
    assert_eq!(capture_workspace_fingerprint(&ws), fp_before);

    // 2b. Dispatch `/plan` -> populates `to-create/` + SQLite without modifying product source files
    let plan_resp = client
        .send_command(json!({
            "type": "prompt",
            "message": "/plan Add real Pi workflow verification"
        }))
        .await
        .unwrap();
    assert!(
        plan_resp.success,
        "failed dispatching /plan: {:?}",
        plan_resp.error
    );

    let verifier =
        NativeWorkflowEngine::new(proj.clone(), &ws, &state_root, Role::GodMode).unwrap();
    let runs = verifier.list_runs().unwrap();
    assert!(
        runs.iter()
            .any(|r| r.workflow_id == "onboard" && r.state == WorkflowRunState::Succeeded),
        "expected /onboard run recorded"
    );
    assert!(
        runs.iter()
            .any(|r| r.workflow_id == "plan" && r.state == WorkflowRunState::WaitingApproval),
        "expected /plan run waiting approval"
    );
    assert!(
        runs.iter()
            .any(|r| r.workflow_id == "review" && r.state == WorkflowRunState::Succeeded),
        "expected /review run succeeded"
    );
    assert_eq!(
        fs::read_to_string(ws.join("server/app.rs")).unwrap(),
        server_before
    );
    assert_eq!(
        fs::read_to_string(ws.join("Cargo.toml")).unwrap(),
        cargo_before
    );

    // 3. Normal plain chat still works identically alongside native workflows
    let settled = client
        .prompt_and_settle(
            "Plain chat check [SCENARIO:basic-text]",
            Duration::from_secs(15),
        )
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
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn pw014_adversarial_injection_traversal_and_role_escalation_fail_closed() {
    let tmp = std::env::temp_dir().join(format!("ohmyfave-pw014-sec-{}", Uuid::new_v4().simple()));
    let ws = tmp.join("ws");
    let state = tmp.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);
    let fp_before = capture_workspace_fingerprint(&ws);
    let pid = ProjectId::new("proj-sec").unwrap();

    // 1. Prompt injection & path traversal arguments are rejected fail-closed at engine validation
    let god = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::GodMode).unwrap();
    for malicious in [
        "../../etc/passwd",
        "server; rm -rf /",
        "$(whoami) && cat .env",
    ] {
        let res = god.request_run(
            "/review",
            malicious,
            &format!("req-inj-{}", malicious.len()),
        );
        assert!(
            matches!(res, Err(HarnessError::Validation(_))),
            "expected Validation fail-closed for '{malicious}', got {res:?}"
        );
    }

    // 2. Role boundary: Testing cannot run PM `/plan` or `/feature`, and cannot write via FsBroker
    let tester = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::Testing).unwrap();
    let cross_role = tester.request_run("/plan", "Escalate to PM", "req-cross-1");
    assert!(matches!(cross_role, Err(HarnessError::PolicyDenied(_))));

    let tester_fs = WorkspaceFsBackend::new(
        &ws,
        SessionIdentity {
            project_id: pid.clone(),
            run_id: RunId::new("run-sec-fs").unwrap(),
            session_id: SessionId::new("sess-sec-fs").unwrap(),
            role: Role::Testing,
            ticket_id: None,
            policy_revision: 0,
        },
    )
    .unwrap();
    let escape = tester_fs.call_tool(
        "local-workspace",
        "read_file",
        &json!({ "path": "../outside" }),
    );
    assert!(escape.is_err());
    let write_deny = tester_fs.call_tool(
        "local-workspace",
        "write_file",
        &json!({ "path": "server/app.rs", "content": "// injected" }),
    );
    assert!(matches!(write_deny, Err(HarnessError::PolicyDenied(_))));
    assert_eq!(capture_workspace_fingerprint(&ws), fp_before);

    // 3. Stale or invalid approval IDs cannot approve a plan run, and /plan leaves source files intact
    let server_before = fs::read_to_string(ws.join("server/app.rs")).unwrap();
    let pm = NativeWorkflowEngine::new(pid, &ws, &state, Role::ProjectManager).unwrap();
    let plan_run = pm
        .request_run("/plan", "Legitimate plan request", "req-plan-sec")
        .unwrap();
    assert_eq!(plan_run.state, WorkflowRunState::WaitingApproval);
    assert!(pm.approve_run("wf-nonexistent-999").is_err());
    assert_eq!(
        fs::read_to_string(ws.join("server/app.rs")).unwrap(),
        server_before
    );

    let _ = fs::remove_dir_all(&tmp);
}
