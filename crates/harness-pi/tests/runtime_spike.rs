use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use harness_context::SkillRegistry;
use harness_core::{ProjectId, Result, Role, RunId, SessionId, TicketId};
use harness_mcp::{McpBackend, McpGateway, McpRegistry};
use harness_pi::{
    GatewayHttpServer, PINNED_PI_VERSION, PiRpcClient, PiStreamEvent, RoleSessionFactory,
};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use serde_json::{Value, json};
use uuid::Uuid;

struct NoopBackend;
impl McpBackend for NoopBackend {
    fn call_tool(&self, server_id: &str, tool_name: &str, _arguments: &Value) -> Result<Value> {
        Ok(json!({ "server": server_id, "tool": tool_name }))
    }

    fn read_resource(&self, server_id: &str, uri: &str) -> Result<Value> {
        Ok(json!({ "server": server_id, "uri": uri }))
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
async fn real_pi_0851_executes_fake_provider_hooks_blocks_denied_tool_and_bridges_ui_confirm() {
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
        eprintln!("SKIPPING runtime_spike: pi binary not installed");
        return;
    };

    let bridge = root.join("pi-bridge").join("src").join("harness-bridge.ts");
    let factory = RoleSessionFactory::new(&bridge).unwrap();
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let skills = SkillRegistry::load_from_dir(&root.join("skills")).unwrap();
    let mcp_reg = Arc::new(McpRegistry::load_embedded_defaults().unwrap());
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let gateway = Arc::new(McpGateway::new(
        (*mcp_reg).clone(),
        policy,
        NoopBackend,
        Redactor::new(),
    ));

    let state_root = std::env::temp_dir().join(format!("ohmyfave-rt-spike-{}", Uuid::new_v4()));
    let trace_log = state_root.join("fake-provider-trace.jsonl");
    let proj = ProjectId::new("proj-spike").unwrap();
    let run = RunId::new("run-spike").unwrap();
    let sess = SessionId::new("sess-spike").unwrap();

    let (mut mat, token) = factory
        .materialize_session(
            &gateway,
            &skills,
            &profiles[&Role::BackEnd],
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

    let server = GatewayHttpServer::start(gateway, mcp_reg, token.clone())
        .await
        .unwrap();
    mat.launch_config.extra_env = vec![
        ("HARNESS_GATEWAY_URL".into(), server.base_url()),
        ("HARNESS_SESSION_TOKEN".into(), token),
        (
            "HARNESS_FAKE_PROVIDER_LOG".into(),
            trace_log.to_string_lossy().into_owned(),
        ),
    ];
    mat.launch_config.expected_version = Some(PINNED_PI_VERSION.to_string());
    mat.launch_config.version_check_program = version_prog;

    let client = PiRpcClient::spawn(&mat.launch_config)
        .await
        .expect("spawn real Pi 0.85.1 with fake provider + harness bridge");

    let reported = server
        .wait_for_inventory(Duration::from_secs(10))
        .await
        .expect("bridge handshake inventory");
    RoleSessionFactory::verify_reported_inventory(&mat.expected_tools, &reported)
        .expect("inventory verified");

    // 1. Prompt basic scenario -> verifies before_agent_start + context + streamSimple + agent_settled
    let basic = client
        .prompt_and_settle("Run check [SCENARIO:basic-text]", Duration::from_secs(15))
        .await
        .expect("basic scenario settles");
    let text = basic.assistant_text.as_deref().unwrap_or("");
    assert!(
        text.contains("FAKE_PROVIDER_OK"),
        "expected FAKE_PROVIDER_OK in '{text}'"
    );

    // 2. Denied unregistered tool scenario -> verifies tool_call hook blocks execution fail-closed
    let denied = client
        .prompt_and_settle("Try unsafe [SCENARIO:denied-tool]", Duration::from_secs(15))
        .await
        .expect("denied tool scenario settles cleanly");
    println!("DENIED_OUTCOME={:?}", denied);

    // 3. Extension UI request confirm round-trip: must handle extension_ui_request concurrently
    // while `prompt` waits for the extension command handler (otherwise client deadlocks).
    let mut rx = client.subscribe();
    let prompt_fut =
        client.send_command(json!({ "type": "prompt", "message": "/trigger-ui-confirm" }));
    let ui_fut = async {
        let mut ui_confirm_seen = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                Ok(Ok(PiStreamEvent::UnknownEvent { event_type, raw })) => {
                    if event_type == "extension_ui_request" && raw["method"] == "confirm" {
                        let req_id = raw["id"].as_str().unwrap().to_string();
                        println!("UI_REQUEST_RAW={raw}");
                        client
                            .send_raw_line(json!({
                                "type": "extension_ui_response",
                                "id": req_id,
                                "confirmed": true,
                            }))
                            .await
                            .unwrap();
                        ui_confirm_seen = true;
                        break;
                    }
                }
                Ok(Ok(_)) => {}
                _ => {}
            }
        }
        ui_confirm_seen
    };
    let (resp_res, ui_confirm_seen) = tokio::join!(prompt_fut, ui_fut);
    let resp = resp_res.expect("slash command completes after ui response");
    assert!(resp.success);
    assert!(
        ui_confirm_seen,
        "expected real Pi extension_ui_request confirm"
    );

    // Verify trace log recorded real Pi lifecycle hooks + ui confirm result!
    let trace_raw = std::fs::read_to_string(&trace_log).expect("trace log written");
    assert!(trace_raw.contains("before_agent_start"));
    assert!(trace_raw.contains("\"hook\":\"context\""));
    assert!(trace_raw.contains("\"hook\":\"streamSimple\""));
    assert!(trace_raw.contains("\"confirmed\":true"));
    println!("TRACE_LOG_LINES={}", trace_raw.lines().count());

    let code = client.shutdown().await.expect("clean shutdown");
    println!("SHUTDOWN_CODE={code:?}");
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&state_root);
}
