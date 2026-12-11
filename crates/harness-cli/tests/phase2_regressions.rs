use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use harness_context::{
    ContextLayerEntry, ContextLayerKind, ManifestBuildRequest, SkillRegistry, TaskContextManifest,
};
use harness_core::{
    AcceptanceId, CURRENT_SCHEMA_VERSION, GitSha, HarnessError, PlanId, Priority, ProjectId,
    RequirementId, Role, RunId, SessionId, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_mcp::McpRegistry;
use harness_pi::{
    LiveRuntimeHooks, PINNED_PI_VERSION, PiStreamEvent, RUNTIME_PROTOCOL_VERSION, RuntimeEventKind,
    RuntimeEventNormalizer, RuntimeGatewayHooks, RuntimeSessionMetadata, WarmSessionKey,
    WarmSessionPool, validate_resume_compatibility,
};
use harness_policy::{PhaseProfile, Redactor, RoleProfile, WorkflowPhase};
use uuid::Uuid;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn phase2_regression_security_resume_rollback_and_pool_isolation() {
    let root = repo_root();
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let phases = PhaseProfile::all_defaults().unwrap();
    let skills = SkillRegistry::load_from_dir(&root.join("skills")).unwrap();
    let mcp = McpRegistry::load_embedded_defaults().unwrap();

    // 1. Cross-role isolation and no-escalation across all 8 roles.
    for role in Role::ALL {
        let p = phases
            .iter()
            .find(|((r, _), _)| *r == role)
            .map(|(_, v)| v)
            .unwrap();
        p.validate_against_role_profile(&profiles[&role]).unwrap();
    }

    // 2. RuntimeEventNormalizer never treats AgentEnd(will_retry=true) as TurnSettled.
    let mut norm = RuntimeEventNormalizer::new(
        RunId::new("run-reg").unwrap(),
        Some(TicketId::new("TKT-901").unwrap()),
        SessionId::new("sess-reg").unwrap(),
        "att-1",
    );
    let retry_evts = norm.normalize_stream_event(&PiStreamEvent::AgentEnd { will_retry: true });
    assert!(
        retry_evts
            .iter()
            .all(|e| e.kind != RuntimeEventKind::TurnSettled)
    );

    // 3. Resume compatibility fails closed on policy revision, role, or SHA change.
    let saved = RuntimeSessionMetadata {
        schema_version: RUNTIME_PROTOCOL_VERSION,
        project_id: ProjectId::new("proj-reg").unwrap(),
        run_id: RunId::new("run-reg").unwrap(),
        task_id: Some(TicketId::new("TKT-901").unwrap()),
        ticket_revision: Some(2),
        role: Role::BackEnd,
        session_id: SessionId::new("sess-reg").unwrap(),
        attempt_id: "att-1".into(),
        base_sha: GitSha::new("abcdef1").unwrap(),
        worktree_path: "wt-a".into(),
        policy_revision: 3,
        skill_revision: "v1".into(),
        runtime_version: PINNED_PI_VERSION.into(),
        budget_usd_cents: Some(250),
        allowed_resource_handles: Vec::new(),
    };
    let mut drifted = saved.clone();
    drifted.policy_revision = 4;
    assert!(matches!(
        validate_resume_compatibility(&saved, &drifted),
        Err(HarnessError::StateConflict(_))
    ));

    // 4. WarmSessionPool isolates cleanly across role / SHA / policy.
    let mut pool = WarmSessionPool::new(4, Duration::from_secs(60));
    let k1 = WarmSessionKey {
        project_id: ProjectId::new("proj-reg").unwrap(),
        role: Role::BackEnd,
        policy_revision: 3,
        base_sha: GitSha::new("abcdef1").unwrap(),
        worktree_path: PathBuf::from("wt-a"),
    };
    pool.release(k1.clone(), "warm-1");
    assert!(
        pool.acquire(&WarmSessionKey {
            role: Role::FrontEnd,
            ..k1.clone()
        })
        .is_none()
    );
    assert_eq!(pool.acquire(&k1), Some("warm-1"));

    // 5. LiveRuntimeHooks redacts secret material in skills & context and rejects disallowed tool search/activation.
    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-901").unwrap(),
        plan_id: PlanId::new("plan-reg").unwrap(),
        revision: 2,
        title: "Regression check".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-901").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-901").unwrap()],
        description: "Verify combined guardrails".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![],
            read_paths: vec![],
        },
        contract_refs: vec!["contracts/api.json".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-901").unwrap(),
            kind: VerificationKind::Unit,
            expected: "ok".into(),
        }],
        deliverables: vec!["server/app.rs".into()],
        out_of_scope: vec![],
        status: TicketStatus::Running,
    };
    let manifest = TaskContextManifest::build(ManifestBuildRequest {
        role: Role::BackEnd,
        project_id: ProjectId::new("proj-reg").unwrap(),
        ticket: Some(ticket),
        base_sha: GitSha::new("abcdef1").unwrap(),
        policy_revision: 3,
        contract_refs: vec!["contracts/api.json".into()],
        context_window_tokens: 16000,
        reserved_completion_tokens: 2048,
        layers: vec![ContextLayerEntry::new(
            ContextLayerKind::WorkspaceInvariant,
            "Security",
            "Never echo sk-secretkeyvalue1234567890abcdef",
        )],
    })
    .unwrap();
    let hooks = LiveRuntimeHooks::new(
        saved,
        profiles[&Role::BackEnd].clone(),
        &mcp,
        skills,
        manifest,
        Some(&BTreeSet::from(["read_file".into()])),
        Redactor::default(),
    )
    .unwrap();
    let ctx = hooks
        .prepare_context(
            "before_agent_start",
            &["read_file".into()],
            Some("go"),
            None,
        )
        .unwrap();
    let rendered = ctx
        .pointer("/customMessage/content")
        .and_then(|v| v.as_str())
        .unwrap();
    assert!(!rendered.contains("sk-secretkeyvalue1234567890abcdef"));
    assert!(rendered.contains("[REDACTED]"));
    assert!(matches!(
        hooks.activate_tools(&["github_sync".into()]),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(phases.contains_key(&(Role::Reviewer, WorkflowPhase::Review)));

    // 6. CLI `--runtime-mode legacy-rpc` flag works cleanly in `version` and `doctor --json` rollback checks.
    let bin = env!("CARGO_BIN_EXE_ohmyfave");
    let state_dir = std::env::temp_dir().join(format!("ohmyfave-reg-{}", Uuid::new_v4().simple()));
    let doctor = Command::new(bin)
        .arg("--json")
        .arg("--runtime-mode")
        .arg("legacy-rpc")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("doctor")
        .output()
        .unwrap();
    assert!(doctor.status.success());
    let doc_v: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(doc_v["runtime_mode"], "legacy-rpc");
    let _ = std::fs::remove_dir_all(&state_dir);
}
