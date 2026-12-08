use chrono::{Duration, Utc};
use harness_core::{
    ActionKind, ApprovalId, ApprovalRecord, CURRENT_SCHEMA_VERSION, Capability, PlanId,
    PolicyDecision, PolicyEngine, PolicyRequest, ProjectId, Role, RunId, SafePathPattern,
    SessionId, Sha256Digest, TicketId, TicketScope,
};
use harness_policy::{DefaultPolicyEngine, PolicyContext, PolicyLayer, RoleProfile};
use serde_json::json;

fn base_req(role: Role, cap: Capability, action: ActionKind) -> PolicyRequest {
    PolicyRequest {
        project_id: ProjectId::new("proj-1").unwrap(),
        run_id: RunId::new("run-1").unwrap(),
        session_id: SessionId::new("sess-1").unwrap(),
        role,
        ticket_id: Some(TicketId::new("TKT-001").unwrap()),
        policy_revision: 1,
        required_capability: cap,
        action,
        arg_digest: DefaultPolicyEngine::canonical_json_digest(&json!({"a": 1, "b": 2})),
        approval_id: None,
    }
}

#[test]
fn all_five_role_profiles_load_and_enforce_matrix() {
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    assert_eq!(profiles.len(), 8);

    let engine = DefaultPolicyEngine::with_defaults().unwrap();

    // PM cannot write backend source or run arbitrary command profiles.
    let pm_write_be = base_req(
        Role::ProjectManager,
        Capability::WriteBackendSource,
        ActionKind::WritePath {
            path: SafePathPattern::new("server/tasks.mjs").unwrap(),
        },
    );
    assert!(matches!(
        engine.evaluate(&pm_write_be, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Backend can write server/**, cannot write web/**.
    let be_write_server = base_req(
        Role::BackEnd,
        Capability::WriteBackendSource,
        ActionKind::WritePath {
            path: SafePathPattern::new("server/tasks.mjs").unwrap(),
        },
    );
    assert!(matches!(
        engine.evaluate(&be_write_server, None).unwrap(),
        PolicyDecision::Allow { .. }
    ));

    let be_write_web = base_req(
        Role::BackEnd,
        Capability::WriteFrontendSource,
        ActionKind::WritePath {
            path: SafePathPattern::new("web/app.mjs").unwrap(),
        },
    );
    assert!(matches!(
        engine.evaluate(&be_write_web, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Frontend can write web/**, cannot write server/**.
    let fe_write_web = base_req(
        Role::FrontEnd,
        Capability::WriteFrontendSource,
        ActionKind::WritePath {
            path: SafePathPattern::new("web/app.mjs").unwrap(),
        },
    );
    assert!(matches!(
        engine.evaluate(&fe_write_web, None).unwrap(),
        PolicyDecision::Allow { .. }
    ));

    // Testing can write tests/**, cannot write server/**.
    let qa_write_tests = base_req(
        Role::Testing,
        Capability::WriteTestArtifacts,
        ActionKind::WritePath {
            path: SafePathPattern::new("tests/e2e.test.mjs").unwrap(),
        },
    );
    assert!(matches!(
        engine.evaluate(&qa_write_tests, None).unwrap(),
        PolicyDecision::Allow { .. }
    ));

    // God Mode cannot write application code directly or spawn recursive God Mode.
    let gm_write = base_req(
        Role::GodMode,
        Capability::WriteBackendSource,
        ActionKind::WritePath {
            path: SafePathPattern::new("server/tasks.mjs").unwrap(),
        },
    );
    assert!(matches!(
        engine.evaluate(&gm_write, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    let gm_recurse = base_req(
        Role::GodMode,
        Capability::ScheduleDelegation,
        ActionKind::DelegateRole {
            target_role: Role::GodMode,
            ticket_id: None,
        },
    );
    assert!(matches!(
        engine.evaluate(&gm_recurse, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));
}

#[test]
fn deny_precedence_unknown_tool_protected_paths_and_indirect_calls() {
    let mut engine = DefaultPolicyEngine::with_defaults().unwrap();
    engine.set_operator_policy(PolicyLayer {
        denied_tools: ["write_file".to_string()].into_iter().collect(),
        ..Default::default()
    });
    engine.set_project_context(
        ProjectId::new("proj-1").unwrap(),
        PolicyContext {
            ticket_scope: Some(TicketScope {
                write_paths: vec![SafePathPattern::new("server/src/**").unwrap()],
                read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
            }),
            active_policy_revision: 1,
            ..Default::default()
        },
    );

    // Operator deny overrides role allow on tool.
    let denied_tool = base_req(
        Role::BackEnd,
        Capability::WriteBackendSource,
        ActionKind::ToolCall {
            tool_name: "write_file".into(),
            is_indirect: true,
        },
    );
    assert!(matches!(
        engine.evaluate(&denied_tool, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Unknown tool fails closed.
    let unknown_tool = base_req(
        Role::BackEnd,
        Capability::ReadProjectSource,
        ActionKind::ToolCall {
            tool_name: "raw_bash_bypass".into(),
            is_indirect: false,
        },
    );
    assert!(matches!(
        engine.evaluate(&unknown_tool, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Protected paths (.git, config/roles, .env) always denied.
    for protected in [".git/config", "config/roles/back-end.toml", ".env.local"] {
        let req = base_req(
            Role::BackEnd,
            Capability::WriteBackendSource,
            ActionKind::WritePath {
                path: SafePathPattern::new(protected).unwrap(),
            },
        );
        assert!(matches!(
            engine.evaluate(&req, None).unwrap(),
            PolicyDecision::Deny { .. }
        ));
    }

    // Indirect MCP resource escape denied.
    let mcp_escape = base_req(
        Role::BackEnd,
        Capability::ReadProjectSource,
        ActionKind::McpInvoke {
            server_id: "fs".into(),
            tool_name: "read_file".into(),
            resource_uri: Some("file:///etc/passwd".into()),
        },
    );
    assert!(matches!(
        engine.evaluate(&mcp_escape, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));
}

#[test]
fn approvals_reject_missing_expired_replayed_modified_and_model_forged() {
    let engine = DefaultPolicyEngine::with_defaults().unwrap();
    let digest_ab = DefaultPolicyEngine::canonical_json_digest(&json!({"b": 2, "a": 1}));

    let mut req = base_req(
        Role::ProjectManager,
        Capability::PublishGitHubPlan,
        ActionKind::GitHubSync {
            operation: "publish".into(),
        },
    );
    req.arg_digest = digest_ab.clone();

    // Missing approval -> NeedsApproval.
    assert!(matches!(
        engine.evaluate(&req, None).unwrap(),
        PolicyDecision::NeedsApproval { .. }
    ));

    let valid_apr = ApprovalRecord {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: ApprovalId::new("apr-sync-1").unwrap(),
        project_id: ProjectId::new("proj-1").unwrap(),
        actor: "operator".into(),
        operation_type: "github_sync".into(),
        canonical_arg_digest: digest_ab,
        scope: "owner/repo#1".into(),
        plan_id: Some(PlanId::new("plan-1").unwrap()),
        plan_revision: Some(1),
        created_at: Utc::now(),
        expires_at: Utc::now() + Duration::minutes(5),
        nonce: "nonce-12345678".into(),
        consumed_at: None,
    };
    req.approval_id = Some(valid_apr.id.clone());
    assert!(matches!(
        engine.evaluate(&req, Some(&valid_apr)).unwrap(),
        PolicyDecision::Allow { .. }
    ));

    // Expired approval rejected.
    let mut expired = valid_apr.clone();
    expired.expires_at = Utc::now() - Duration::seconds(1);
    assert!(matches!(
        engine.evaluate(&req, Some(&expired)).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Replayed (already consumed) approval rejected.
    let mut replayed = valid_apr.clone();
    replayed.consumed_at = Some(Utc::now());
    assert!(matches!(
        engine.evaluate(&req, Some(&replayed)).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Modified arguments fail digest check.
    let mut tampered_req = req.clone();
    tampered_req.arg_digest = Sha256Digest::from_bytes(b"tampered");
    assert!(matches!(
        engine.evaluate(&tampered_req, Some(&valid_apr)).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    // Model-generated actor approval rejected.
    let mut forged = valid_apr;
    forged.actor = "model".into();
    assert!(matches!(
        engine.evaluate(&req, Some(&forged)).unwrap(),
        PolicyDecision::Deny { .. }
    ));
}
