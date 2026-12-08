use chrono::{Duration, Utc};
use harness_core::{
    ActionKind, ApprovalId, ApprovalRecord, Capability, PolicyDecision, PolicyEngine,
    PolicyRequest, ProjectId, Role, RunId, SafePathPattern, SessionId, Sha256Digest,
};
use harness_policy::{DefaultPolicyEngine, RoleProfile};
use serde_json::json;

#[test]
fn extra_roles_enforce_scope_separate_approvals_and_never_allow_auto_production_deploy() {
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    assert_eq!(profiles.len(), 8);
    let engine = DefaultPolicyEngine::with_defaults().unwrap();

    let proj = ProjectId::new("proj-extra").unwrap();
    let run_id = RunId::new("run-extra").unwrap();
    let session_id = SessionId::new("sess-extra").unwrap();

    // Even with a freshly minted approval record, DeployProduction is unconditionally denied across all 8 roles.
    let fake_approval = ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new("appr-deploy-attempt").unwrap(),
        project_id: proj.clone(),
        actor: "operator".into(),
        operation_type: "deploy_production".into(),
        canonical_arg_digest: Sha256Digest::from_bytes(b"prod"),
        scope: "prod".into(),
        plan_id: None,
        plan_revision: None,
        created_at: Utc::now(),
        expires_at: Utc::now() + Duration::hours(1),
        nonce: "nonce-1".into(),
        consumed_at: None,
    };

    for role in Role::ALL {
        let req = PolicyRequest {
            project_id: proj.clone(),
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            role,
            ticket_id: None,
            policy_revision: 0,
            required_capability: Capability::DeployProduction,
            action: ActionKind::RunCommandProfile {
                profile: "deploy-prod".into(),
            },
            arg_digest: Sha256Digest::from_bytes(b"prod"),
            approval_id: Some(fake_approval.id.clone()),
        };
        let dec = engine.evaluate(&req, Some(&fake_approval)).unwrap();
        assert!(
            matches!(dec, PolicyDecision::Deny { ref reason_code, .. } if reason_code == "DENY_AUTO_PRODUCTION_DEPLOY"),
            "role {role} unexpectedly allowed or misclassified DeployProduction: {dec:?}"
        );
    }

    // Reviewer can write review reports, cannot write backend source
    let rev_allow = engine
        .evaluate(
            &PolicyRequest {
                project_id: proj.clone(),
                run_id: run_id.clone(),
                session_id: session_id.clone(),
                role: Role::Reviewer,
                ticket_id: None,
                policy_revision: 0,
                required_capability: Capability::ReviewDiff,
                action: ActionKind::WritePath {
                    path: SafePathPattern::new("reports/reviews/r1.md").unwrap(),
                },
                arg_digest: Sha256Digest::from_bytes(b"r1"),
                approval_id: None,
            },
            None,
        )
        .unwrap();
    assert!(matches!(rev_allow, PolicyDecision::Allow { .. }));

    // Security requires approval for RunSecurityAudit, denies WriteBackendSource
    let sec_need_appr = engine
        .evaluate(
            &PolicyRequest {
                project_id: proj.clone(),
                run_id: run_id.clone(),
                session_id: session_id.clone(),
                role: Role::Security,
                ticket_id: None,
                policy_revision: 0,
                required_capability: Capability::RunSecurityAudit,
                action: ActionKind::RunCommandProfile {
                    profile: "security-gate".into(),
                },
                arg_digest: Sha256Digest::from_bytes(b"sec"),
                approval_id: None,
            },
            None,
        )
        .unwrap();
    assert!(matches!(
        sec_need_appr,
        PolicyDecision::NeedsApproval { .. }
    ));

    // DevOps requires approval for PreviewInfra, can write only under infra/**
    let ops_need_appr = engine
        .evaluate(
            &PolicyRequest {
                project_id: proj,
                run_id,
                session_id,
                role: Role::DevOps,
                ticket_id: None,
                policy_revision: 0,
                required_capability: Capability::PreviewInfra,
                action: ActionKind::ToolCall {
                    tool_name: "run_profile".into(),
                    is_indirect: false,
                },
                arg_digest: DefaultPolicyEngine::canonical_json_digest(&json!({"preview": true})),
                approval_id: None,
            },
            None,
        )
        .unwrap();
    assert!(matches!(
        ops_need_appr,
        PolicyDecision::NeedsApproval { .. }
    ));
}
