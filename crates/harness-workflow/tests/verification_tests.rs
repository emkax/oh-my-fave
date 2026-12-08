use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ActionKind, Capability, EvidenceKind, HarnessError, PlanId,
    PlanRevision, PlanStatus, PolicyDecision, PolicyEngine, PolicyRequest, Priority, ProjectId,
    Requirement, RequirementId, Role, RunId, RunStatus, SafePathPattern, SessionId, Sha256Digest,
    Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation, VerificationKind,
    VerificationRequest,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    TestingRunner, TrustedVerificationConfig, TrustedVerificationRunner, approve_plan_revision,
    store_validated_draft_plan,
};
use harness_workspace::{
    CommandProfile, ExecutionBoundary, FixtureSandboxBackend, TempGitFixture, WorktreeManager,
};
use uuid::Uuid;

fn demo_app_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("demo-app")
}

fn testing_profiles() -> Vec<CommandProfile> {
    vec![CommandProfile {
        name: "e2e-gate".into(),
        program: "node".into(),
        fixed_args: vec!["--test".into(), "tests/e2e.test.mjs".into()],
        allow_extra_args: false,
        timeout_ms: 15_000,
        max_output_bytes: 64 * 1024,
    }]
}

fn setup_testing_fixture(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    repo_root: &Path,
) -> (ProjectId, RunId, Ticket) {
    let proj = ProjectId::new("proj-qa").unwrap();
    let plan_id = PlanId::new("plan-qa").unwrap();
    let run_id = RunId::new("run-qa-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "QA Demo".into(),
            repo_path: repo_root.to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run_id.clone(),
            project_id: proj.clone(),
            plan_id: Some(plan_id.clone()),
            role: Role::Testing,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    let digest = Sha256Digest::from_bytes(b"qa-plan-v1");
    let ticket = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-010").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Backend health verification".into(),
        role: Role::BackEnd,
        priority: Priority::P0,
        requirement_ids: vec![RequirementId::new("REQ-010").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-010").unwrap()],
        description: "Verify integrated demo app passes e2e gate".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-010").unwrap(),
            kind: VerificationKind::E2e,
            expected: "e2e-gate exits 0".into(),
        }],
        deliverables: vec!["server/index.mjs".into()],
        out_of_scope: vec![],
        status: TicketStatus::Draft,
    };

    let draft = PlanRevision {
        schema_version: 1,
        plan_id: plan_id.clone(),
        project_id: proj.clone(),
        revision: 1,
        digest: digest.clone(),
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-010").unwrap(),
            title: "Demo E2E".into(),
            motivation: "Confidence".into(),
            priority: Priority::P0,
            actors: vec!["qa".into()],
            preconditions: vec![],
            expected_behavior: "E2E suite passes".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-010").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-010").unwrap(),
            requirement_id: RequirementId::new("REQ-010").unwrap(),
            description: "e2e.test.mjs exits 0".into(),
            verification_kind: VerificationKind::E2e,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };

    store_validated_draft_plan(store, policy, &draft).unwrap();
    approve_plan_revision(store, policy, &proj, &plan_id, 1, &digest).unwrap();

    // Advance ticket through lifecycle to ImplementationReady.
    let tid = TicketId::new("TKT-010").unwrap();
    let t = store.get_ticket(&proj, &tid).unwrap();
    let t = store
        .transition_ticket_cas(&proj, &tid, t.revision, TicketStatus::Queued)
        .unwrap();
    let t = store
        .transition_ticket_cas(&proj, &tid, t.revision, TicketStatus::Running)
        .unwrap();
    let t = store
        .transition_ticket_cas(&proj, &tid, t.revision, TicketStatus::ImplementationReady)
        .unwrap();
    (proj, run_id, t)
}

#[test]
fn trusted_verification_passes_rejects_prose_claims_invalidates_sha_and_catches_injected_defect() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-verif-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
    let (proj, run_id, ticket) = setup_testing_fixture(&store, &policy, fixture.path());
    let sha1 = mgr.head_sha().unwrap();

    // 1. Agent prose claim alone MUST NOT certify QA when no gate exists in store.
    let err = TestingRunner::certify_ticket_on_sha(
        &store,
        &artifacts,
        &proj,
        &ticket,
        &sha1,
        Some("All tests look great, I ran them manually and they pass!"),
    )
    .unwrap_err();
    assert!(matches!(err, HarnessError::StateConflict(_)));

    // 2. Run TrustedVerificationRunner in simulated defect mode -> fails gate & creates DefectReport.
    let defect_runner = TrustedVerificationRunner::new(TrustedVerificationConfig {
        repo_root: fixture.path().to_path_buf(),
        state_root: state_dir.clone(),
        store: store.clone(),
        artifacts: artifacts.clone(),
        policy: policy.clone(),
        profiles: testing_profiles(),
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        evidence_kind: EvidenceKind::Local,
        extra_env_allow: vec![("DEMO_INJECT_DEFECT".into(), "1".into())],
        policy_revision: 0,
    });

    let (blocked_tkt, defect_vr) = TestingRunner::verify_and_transition_ticket(
        &defect_runner,
        &store,
        VerificationRequest {
            project_id: proj.clone(),
            run_id: run_id.clone(),
            ticket: ticket.clone(),
            git_sha: sha1.clone(),
            worktree_path: fixture.path().to_string_lossy().into_owned(),
            profiles: vec!["e2e-gate".into()],
            handoff: None,
        },
    )
    .unwrap();
    assert_eq!(blocked_tkt.status, TicketStatus::Blocked);
    assert!(!defect_vr.passed);
    assert_eq!(defect_vr.defects.len(), 1);
    assert_eq!(defect_vr.defects[0].responsible_role, Role::BackEnd);
    assert!(
        TestingRunner::certify_ticket_on_sha(&store, &artifacts, &proj, &blocked_tkt, &sha1, None)
            .is_err()
    );

    // 3. Re-queue ticket and run clean TrustedVerificationRunner on sha1 -> passes & logs stored!
    let requeued = store
        .transition_ticket_cas(
            &proj,
            &ticket.id,
            blocked_tkt.revision,
            TicketStatus::Queued,
        )
        .unwrap();
    let requeued = store
        .transition_ticket_cas(&proj, &ticket.id, requeued.revision, TicketStatus::Running)
        .unwrap();
    let requeued = store
        .transition_ticket_cas(
            &proj,
            &ticket.id,
            requeued.revision,
            TicketStatus::ImplementationReady,
        )
        .unwrap();

    let clean_runner = TrustedVerificationRunner::new(TrustedVerificationConfig {
        repo_root: fixture.path().to_path_buf(),
        state_root: state_dir.clone(),
        store: store.clone(),
        artifacts: artifacts.clone(),
        policy: policy.clone(),
        profiles: testing_profiles(),
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        evidence_kind: EvidenceKind::Local,
        extra_env_allow: vec![],
        policy_revision: 0,
    });

    let (ready_tkt, pass_vr) = TestingRunner::verify_and_transition_ticket(
        &clean_runner,
        &store,
        VerificationRequest {
            project_id: proj.clone(),
            run_id: run_id.clone(),
            ticket: requeued.clone(),
            git_sha: sha1.clone(),
            worktree_path: fixture.path().to_string_lossy().into_owned(),
            profiles: vec!["e2e-gate".into()],
            handoff: None,
        },
    )
    .unwrap();
    assert_eq!(ready_tkt.status, TicketStatus::ReviewReady);
    assert!(pass_vr.passed);

    let matrix = TestingRunner::certify_ticket_on_sha(
        &store,
        &artifacts,
        &proj,
        &ready_tkt,
        &sha1,
        Some("ignored prose"),
    )
    .unwrap();
    assert_eq!(matrix.len(), 1);
    assert_eq!(matrix[0].git_sha, sha1);

    // 4. Advance commit SHA -> sha1 gates become stale & cannot certify sha2!
    std::fs::write(fixture.path().join("README.txt"), "new commit").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "README.txt"])
            .current_dir(fixture.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args([
                "-c",
                "user.name=Dev",
                "-c",
                "user.email=dev@harness.local",
                "commit",
                "-m",
                "new sha"
            ])
            .current_dir(fixture.path())
            .status()
            .unwrap()
            .success()
    );
    let sha2 = mgr.head_sha().unwrap();
    assert_ne!(sha1, sha2);

    let invalidated = store
        .invalidate_gates_for_sha_change(&proj, &ticket.id, &sha2)
        .unwrap();
    assert!(invalidated >= 1);
    assert!(
        TestingRunner::certify_ticket_on_sha(&store, &artifacts, &proj, &ready_tkt, &sha1, None)
            .is_err()
    );
    assert!(
        TestingRunner::certify_ticket_on_sha(&store, &artifacts, &proj, &ready_tkt, &sha2, None)
            .is_err()
    );

    // 5. Missing test profile is explicitly Blocked (never Passed).
    let missing_err = clean_runner
        .verify_sync(VerificationRequest {
            project_id: proj.clone(),
            run_id: run_id.clone(),
            ticket: ready_tkt.clone(),
            git_sha: sha2,
            worktree_path: fixture.path().to_string_lossy().into_owned(),
            profiles: vec![],
            handoff: None,
        })
        .unwrap_err();
    assert!(matches!(missing_err, HarnessError::StateConflict(_)));

    // 6. Testing role cannot write app source code (server/**).
    let dec = policy
        .evaluate(
            &PolicyRequest {
                project_id: proj,
                run_id,
                session_id: SessionId::new("sess-testing-sec").unwrap(),
                role: Role::Testing,
                ticket_id: Some(ticket.id),
                policy_revision: 0,
                required_capability: Capability::WriteBackendSource,
                action: ActionKind::WritePath {
                    path: SafePathPattern::new("server/index.mjs").unwrap(),
                },
                arg_digest: Sha256Digest::from_bytes(b"server/index.mjs"),
                approval_id: None,
            },
            None,
        )
        .unwrap();
    assert!(matches!(dec, PolicyDecision::Deny { .. }));

    let _ = std::fs::remove_dir_all(&state_dir);
}
