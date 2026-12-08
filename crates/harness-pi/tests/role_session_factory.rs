use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use harness_context::SkillRegistry;
use harness_core::{HarnessError, ProjectId, Result, Role, RunId, SessionId, TicketId};
use harness_mcp::{McpBackend, McpGateway, McpRegistry};
use harness_pi::{
    GatewayHttpServer, PINNED_PI_VERSION, PiRpcClient, ReportedInventory, ReportedToolInfo,
    RoleSessionFactory,
};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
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

#[tokio::test]
async fn all_five_roles_materialize_distinct_guarded_loadouts_and_reject_mismatches() {
    let root = repo_root();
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

    let state_root = std::env::temp_dir().join(format!("harness-factory-{}", Uuid::new_v4()));
    let proj = ProjectId::new("proj-fac").unwrap();
    let run = RunId::new("run-fac").unwrap();

    let mut inventories_by_role = std::collections::BTreeMap::new();
    for role in Role::ALL {
        let sess = SessionId::new(format!("sess-{}", role.as_str())).unwrap();
        let (mat, _tok) = factory
            .materialize_session(
                &gateway,
                &skills,
                &profiles[&role],
                &proj,
                &run,
                &sess,
                Some(TicketId::new("TKT-001").unwrap()),
                &root,
                &state_root,
                "http://127.0.0.1:9999",
                "node",
                vec![],
            )
            .unwrap();

        let settings = std::fs::read_to_string(mat.agent_dir.join("settings.json")).unwrap();
        assert!(settings.contains(r#""defaultTools": []"#));
        assert!(settings.contains(r#""defaultProjectTrust": "never""#));
        assert!(
            !mat.launch_config
                .extra_env
                .iter()
                .any(|(k, _)| k.contains("API_KEY"))
        );
        inventories_by_role.insert(role, mat.expected_tools);
    }

    assert!(inventories_by_role[&Role::BackEnd].contains("write_file"));
    assert!(!inventories_by_role[&Role::BackEnd].contains("github_sync"));
    assert!(inventories_by_role[&Role::ProjectManager].contains("github_sync"));
    assert!(!inventories_by_role[&Role::ProjectManager].contains("write_file"));
    assert!(inventories_by_role[&Role::FrontEnd].contains("browser_preview"));
    assert!(!inventories_by_role[&Role::BackEnd].contains("browser_preview"));

    // Verify mismatch / built-in active leak / ambient extension tool detection fails closed.
    let expected: BTreeSet<String> = inventories_by_role[&Role::BackEnd].clone();
    let mut leaked_active = expected.iter().cloned().collect::<Vec<_>>();
    leaked_active.push("bash".into());
    let leaked_builtin = ReportedInventory {
        active_tools: leaked_active,
        all_tools: vec![ReportedToolInfo {
            name: "bash".into(),
            source: "builtin".into(),
        }],
    };
    assert!(matches!(
        RoleSessionFactory::verify_reported_inventory(&expected, &leaked_builtin),
        Err(HarnessError::PolicyDenied(_))
    ));

    let ambient_ext = ReportedInventory {
        active_tools: expected.iter().cloned().collect(),
        all_tools: vec![ReportedToolInfo {
            name: "evil_ext_tool".into(),
            source: "extension".into(),
        }],
    };
    assert!(matches!(
        RoleSessionFactory::verify_reported_inventory(&expected, &ambient_ext),
        Err(HarnessError::PolicyDenied(_))
    ));

    let _ = std::fs::remove_dir_all(&state_root);
}

#[tokio::test]
async fn real_pi_loads_thin_bridge_and_reports_exact_role_inventory() {
    let cli_js_windows = std::env::var_os("APPDATA").map(|app| {
        PathBuf::from(app)
            .join("npm")
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-coding-agent")
            .join("dist")
            .join("bundle")
            .join("cli.js")
    });

    let (program, pre_args, version_prog) =
        if let Some(cli_js) = cli_js_windows.filter(|p| p.exists()) {
            (
                "node".to_string(),
                vec![cli_js.to_string_lossy().into_owned()],
                Some("pi.cmd".to_string()),
            )
        } else if Command::new("pi").arg("--version").output().is_ok() {
            ("pi".to_string(), vec![], Some("pi".to_string()))
        } else {
            eprintln!("SKIPPING real_pi_loads_thin_bridge: pi binary not installed");
            return;
        };

    let root = repo_root();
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

    let state_root = std::env::temp_dir().join(format!("harness-pi-bridge-{}", Uuid::new_v4()));
    let proj = ProjectId::new("proj-bridge").unwrap();
    let run = RunId::new("run-bridge").unwrap();
    let sess = SessionId::new("sess-be-live").unwrap();

    let mut tmp_gateway_url = String::new();
    let mut mat_holder = None;
    // Mint token and start HTTP server bound to that exact token.
    let (pre_mat, token) = factory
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
    tmp_gateway_url.push_str(&server.base_url());

    let mut mat = pre_mat;
    mat.launch_config.extra_env = vec![
        ("HARNESS_GATEWAY_URL".into(), tmp_gateway_url.clone()),
        ("HARNESS_SESSION_TOKEN".into(), token),
    ];
    mat.launch_config.expected_version = Some(PINNED_PI_VERSION.to_string());
    mat.launch_config.version_check_program = version_prog;
    mat_holder.replace(mat);
    let mat = mat_holder.unwrap();

    // Verify unauthorized request to gateway HTTP server fails with 401.
    let mut bad_conn = TcpStream::connect(tmp_gateway_url.trim_start_matches("http://"))
        .await
        .unwrap();
    bad_conn
        .write_all(
            b"GET /tools HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer forged\r\n\r\n",
        )
        .await
        .unwrap();
    let mut bad_resp = Vec::new();
    bad_conn.read_to_end(&mut bad_resp).await.unwrap();
    assert!(String::from_utf8_lossy(&bad_resp).starts_with("HTTP/1.1 401"));

    // Spawn real Pi 0.85.1 with thin bridge extension and verify reported tool inventory!
    let client = PiRpcClient::spawn(&mat.launch_config)
        .await
        .expect("spawn real Pi with thin bridge");
    let reported = server
        .wait_for_inventory(Duration::from_secs(10))
        .await
        .expect("bridge reports inventory on session_start");

    RoleSessionFactory::verify_reported_inventory(&mat.expected_tools, &reported)
        .expect("live Pi effective tools match BackEnd policy exactly");

    let code = client.shutdown().await.expect("shutdown Pi");
    assert_eq!(code, Some(0));
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&state_root);
}
