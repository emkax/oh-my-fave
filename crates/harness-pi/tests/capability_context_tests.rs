use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use harness_context::{
    ContextLayerEntry, ContextLayerKind, ManifestBuildRequest, SkillRegistry, TaskContextManifest,
};
use harness_core::{
    AcceptanceId, CURRENT_SCHEMA_VERSION, GitSha, HarnessError, PlanId, Priority, ProjectId,
    RequirementId, Result, Role, RunId, SessionId, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_mcp::{McpBackend, McpGateway, McpRegistry};
use harness_pi::{
    GatewayHttpServer, LiveRuntimeHooks, PINNED_PI_VERSION, PiRpcClient, RUNTIME_PROTOCOL_VERSION,
    RoleSessionFactory, RuntimeGatewayHooks, RuntimeSessionMetadata,
};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use serde_json::{Value, json};
use uuid::Uuid;

struct EchoBackend;
impl McpBackend for EchoBackend {
    fn call_tool(&self, server_id: &str, tool_name: &str, arguments: &Value) -> Result<Value> {
        Ok(json!({
            "server": server_id,
            "tool": tool_name,
            "args": arguments,
            "ok": true
        }))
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

fn sample_manifest_and_hooks(root: &Path) -> (Arc<McpRegistry>, Arc<LiveRuntimeHooks>) {
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let backend_profile = profiles.get(&Role::BackEnd).unwrap().clone();
    let skills = SkillRegistry::load_from_dir(&root.join("skills")).unwrap();
    let mcp_reg = Arc::new(McpRegistry::load_embedded_defaults().unwrap());
    let redactor = Redactor::default();

    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-501").unwrap(),
        plan_id: PlanId::new("plan-5").unwrap(),
        revision: 3,
        title: "Implement dynamic capability search".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-501").unwrap()],
        acceptance_ids: vec![
            AcceptanceId::new("AC-001").unwrap(),
            AcceptanceId::new("AC-002").unwrap(),
        ],
        description: "Verify mid-turn activation and context pinning".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![],
            read_paths: vec![],
        },
        contract_refs: vec!["contracts/api.json@sha256:cafe".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Integration,
            expected: "real pi dynamic tools".into(),
        }],
        deliverables: vec!["runtime hooks".into()],
        out_of_scope: vec![],
        status: TicketStatus::Running,
    };

    let manifest = TaskContextManifest::build(ManifestBuildRequest {
        role: Role::BackEnd,
        project_id: ProjectId::new("proj-rt").unwrap(),
        ticket: Some(ticket),
        base_sha: GitSha::new("abcdef1234").unwrap(),
        policy_revision: 5,
        contract_refs: vec!["contracts/api.json@sha256:cafe".into()],
        context_window_tokens: 32000,
        reserved_completion_tokens: 2048,
        layers: vec![
            ContextLayerEntry::new(
                ContextLayerKind::WorkspaceInvariant,
                "Harness Invariant",
                "Never bypass Rust MCP gateway.",
            ),
            ContextLayerEntry::new(
                ContextLayerKind::ContractSnapshot,
                "API Contract",
                "GET /health returns 200 OK.",
            ),
        ],
    })
    .unwrap();

    let session_meta = RuntimeSessionMetadata {
        schema_version: RUNTIME_PROTOCOL_VERSION,
        project_id: ProjectId::new("proj-rt").unwrap(),
        run_id: RunId::new("run-cap-1").unwrap(),
        task_id: Some(TicketId::new("TKT-501").unwrap()),
        ticket_revision: Some(3),
        role: Role::BackEnd,
        session_id: SessionId::new("sess-cap-1").unwrap(),
        attempt_id: "att-1".into(),
        base_sha: GitSha::new("abcdef1234").unwrap(),
        worktree_path: root.to_string_lossy().into_owned(),
        policy_revision: 5,
        skill_revision: "skills-v1".into(),
        runtime_version: PINNED_PI_VERSION.into(),
        budget_usd_cents: Some(500),
        allowed_resource_handles: Vec::new(),
    };

    let initial_direct: BTreeSet<String> = ["read_file", "list_dir"]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();

    let hooks = Arc::new(
        LiveRuntimeHooks::new(
            session_meta,
            backend_profile,
            &mcp_reg,
            skills,
            manifest,
            Some(&initial_direct),
            redactor,
        )
        .unwrap(),
    );
    hooks.set_verification_commands(vec!["cargo test --workspace".into()]);
    (mcp_reg, hooks)
}

#[test]
fn live_runtime_hooks_enforce_role_scoped_activation_and_revision_checks() {
    let root = repo_root();
    let (_reg, hooks) = sample_manifest_and_hooks(&root);

    let inactive = hooks.inactive_initial_tools();
    assert!(inactive.contains("docs_search"));
    assert!(!inactive.contains("read_file"));

    let found = hooks.search_tools("docs", &[]).unwrap();
    let matches = found.get("matches").and_then(Value::as_array).unwrap();
    assert!(
        matches
            .iter()
            .any(|m| m.get("name").and_then(Value::as_str) == Some("docs_search"))
    );

    // Must never leak or allow tools outside BackEnd policy.
    let gh_search = hooks.search_tools("github_sync", &[]).unwrap();
    assert!(
        gh_search
            .get("matches")
            .and_then(Value::as_array)
            .unwrap()
            .is_empty()
    );
    let deny = hooks.activate_tools(&["github_sync".into()]).unwrap_err();
    assert!(matches!(deny, HarnessError::PolicyDenied(_)));

    // Activating authorized tool updates active list and telemetry.
    let active = hooks.activate_tools(&["docs_search".into()]).unwrap();
    assert!(active.iter().any(|n| n == "docs_search"));
    assert_eq!(hooks.telemetry_snapshot().tool_activations, 1);

    // Revision bump triggers fail-closed StateConflict on prepare_context.
    let ok_ctx = hooks
        .prepare_context("before_agent_start", &active, Some("hi"), None)
        .unwrap();
    let msg_text = ok_ctx
        .pointer("/customMessage/content")
        .and_then(Value::as_str)
        .unwrap();
    assert!(msg_text.contains("AC-001"));
    assert!(msg_text.contains("contracts/api.json@sha256:cafe"));

    hooks.bump_expected_policy_revision(6);
    let err = hooks
        .prepare_context("before_agent_start", &active, Some("hi"), None)
        .unwrap_err();
    assert!(matches!(err, HarnessError::StateConflict(_)));
}

#[tokio::test]
async fn real_pi_0851_activates_deferred_tool_mid_turn_rehydrates_compaction_and_aborts_stale_revision()
 {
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
        eprintln!("SKIPPING capability_context_tests: pi binary not installed");
        return;
    };

    let (mcp_reg, hooks) = sample_manifest_and_hooks(&root);
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let gateway = Arc::new(McpGateway::new(
        (*mcp_reg).clone(),
        policy,
        EchoBackend,
        Redactor::default(),
    ));
    let state_root = std::env::temp_dir().join(format!("ohmyfave-cap-{}", Uuid::new_v4().simple()));
    let trace_log = state_root.join("provider-trace.jsonl");
    let proj = ProjectId::new("proj-rt").unwrap();
    let run = RunId::new("run-cap-1").unwrap();
    let sess = SessionId::new("sess-cap-1").unwrap();

    let bridge = root.join("pi-bridge").join("src").join("harness-bridge.ts");
    let factory = RoleSessionFactory::new(&bridge).unwrap();
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let skills = SkillRegistry::load_from_dir(&root.join("skills")).unwrap();

    let (mut mat, token) = factory
        .materialize_session(
            &gateway,
            &skills,
            profiles.get(&Role::BackEnd).unwrap(),
            &proj,
            &run,
            &sess,
            Some(TicketId::new("TKT-501").unwrap()),
            &root,
            &state_root,
            "http://127.0.0.1:0",
            &program,
            pre_args,
        )
        .unwrap();

    // Lower keepRecentTokens in isolated test agent settings so real Pi triggers compaction
    // cleanly over a short multi-turn test session.
    let settings_path = mat.agent_dir.join("settings.json");
    let mut settings_v: Value =
        serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings_v["compaction"] = json!({
        "keepRecentTokens": 64,
        "reserveTokens": 256
    });
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&settings_v).unwrap(),
    )
    .unwrap();

    let server =
        GatewayHttpServer::start_with_runtime(gateway, mcp_reg, token.clone(), Some(hooks.clone()))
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

    let client = PiRpcClient::spawn(&mat.launch_config).await.unwrap();
    let inv = server
        .wait_for_inventory(Duration::from_secs(10))
        .await
        .unwrap();
    assert!(!inv.active_tools.iter().any(|t| t == "docs_search"));
    assert!(inv.active_tools.iter().any(|t| t == "search_tools"));

    // Turn 1: dynamic search -> activate -> call docs_search mid-turn.
    let settled = client
        .prompt_and_settle("Execute [SCENARIO:dynamic-tools]", Duration::from_secs(15))
        .await
        .unwrap();
    let text1 = settled.assistant_text.as_deref().unwrap_or("");
    let trace_now = std::fs::read_to_string(&trace_log).unwrap_or_default();
    assert!(
        text1.contains("DYNAMIC_TOOLS_OK") && text1.contains("docs_search"),
        "expected dynamic activation inside same turn, got: {text1:?}\ntrace:\n{trace_now}"
    );
    assert_eq!(hooks.telemetry_snapshot().tool_searches, 1);
    assert_eq!(hooks.telemetry_snapshot().tool_activations, 1);

    // Denied tool activation inside real Pi turn must fail closed without adding github_sync.
    let deny_act = client
        .prompt_and_settle("Try [SCENARIO:denied-activate]", Duration::from_secs(15))
        .await
        .unwrap();
    let deny_text = deny_act.assistant_text.as_deref().unwrap_or("");
    assert!(
        deny_text.contains("DENIED_ACTIVATE_OBSERVED"),
        "expected denied activation turn to finish cleanly, got: {deny_text:?}"
    );
    assert!(
        !hooks
            .current_active_tools()
            .iter()
            .any(|t| t == "github_sync")
    );
    assert_eq!(hooks.telemetry_snapshot().tool_activations, 1);

    // Compact via RPC and verify authoritative checkpoint rehydration on next turn.
    let _compact_resp = client
        .compact(Some("preserve AC and contract"))
        .await
        .unwrap();
    assert_eq!(hooks.telemetry_snapshot().compaction_checkpoints, 1);

    let settled2 = client
        .prompt_and_settle("Verify [CHECK_COMPACTION]", Duration::from_secs(15))
        .await
        .unwrap();
    let text2 = settled2.assistant_text.as_deref().unwrap_or("");
    assert!(
        text2.contains("COMPACTION_CHECK has_checkpoint=true"),
        "expected compacted context to rehydrate checkpoint, got: {text2:?}"
    );

    // Bump policy revision so next turn triggers fail-closed ctx.abort().
    hooks.bump_expected_policy_revision(99);
    let settled3 = client
        .prompt_and_settle(
            "Should fail closed on stale revision",
            Duration::from_secs(10),
        )
        .await;
    if let Ok(out) = settled3 {
        let t3 = out.assistant_text.as_deref().unwrap_or("");
        assert!(
            !t3.contains("FAKE_PROVIDER_OK"),
            "stale revision turn must not complete normal provider inference: {out:?}"
        );
    }

    let trace_raw = std::fs::read_to_string(&trace_log).unwrap();
    assert!(trace_raw.contains("AC-001"));
    assert!(trace_raw.contains("contracts/api.json@sha256:cafe"));

    client.shutdown().await.unwrap();
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&state_root);
}
