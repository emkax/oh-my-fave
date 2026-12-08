use std::path::PathBuf;

use chrono::{Duration, Utc};
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ApprovalId, ApprovalRecord, ArtifactId, DefectId,
    DefectReport, DefectSeverity, EvidenceKind, GitSha, HarnessError, LeaseId, OperationId, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role, RunId,
    RunStatus, SafePathPattern, ScopeLease, Sha256Digest, Ticket, TicketId, TicketScope,
    TicketStatus, VerificationExpectation, VerificationKind, VerificationResult,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{OutboxOperationRecord, OutboxStatus, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    CrashRecoveryReport, MAX_REPAIR_ATTEMPTS, RepairDecision, RepairLoopTracker,
    approve_plan_revision, reconcile_after_crash, store_validated_draft_plan,
    validate_resume_approval,
};
use harness_workspace::TempGitFixture;
use serde_json::json;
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

#[test]
fn repair_loop_caps_at_max_attempts_and_crash_recovery_reconciles_state() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-recovery-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();

    let proj = ProjectId::new("proj-rec").unwrap();
    let plan_id = PlanId::new("plan-rec").unwrap();
    let run_id = RunId::new("run-rec-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Rec Demo".into(),
            repo_path: fixture.path().to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run_id.clone(),
            project_id: proj.clone(),
            plan_id: Some(plan_id.clone()),
            role: Role::GodMode,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    let digest = Sha256Digest::from_bytes(b"rec-plan-v2");
    let ticket = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Repairable BE ticket".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Test bounded rework and crash reconciliation".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "passes".into(),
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
            id: RequirementId::new("REQ-001").unwrap(),
            title: "Recovery".into(),
            motivation: "Resilience".into(),
            priority: Priority::P1,
            actors: vec!["operator".into()],
            preconditions: vec![],
            expected_behavior: "Recovers cleanly".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "Passes cleanly".into(),
            verification_kind: VerificationKind::Unit,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };
    store_validated_draft_plan(&store, &policy, &draft).unwrap();
    let approved = approve_plan_revision(&store, &policy, &proj, &plan_id, 1, &digest).unwrap();

    // 1. Test RepairLoopTracker cap (=2). Attempt 1 & 2 requeue; attempt 3 escalates!
    let t = store
        .get_ticket(&proj, &TicketId::new("TKT-001").unwrap())
        .unwrap();
    let t = store
        .transition_ticket_cas(&proj, &t.id, t.revision, TicketStatus::Queued)
        .unwrap();
    let t = store
        .transition_ticket_cas(&proj, &t.id, t.revision, TicketStatus::Running)
        .unwrap();
    let _t = store
        .transition_ticket_cas(&proj, &t.id, t.revision, TicketStatus::Blocked)
        .unwrap();

    let defect = DefectReport {
        id: DefectId::new("def-001").unwrap(),
        ticket_id: TicketId::new("TKT-001").unwrap(),
        responsible_role: Role::BackEnd,
        severity: DefectSeverity::High,
        summary: "Missing health timestamp".into(),
        reproduction: "node --test".into(),
        acceptance_id: Some(AcceptanceId::new("AC-001").unwrap()),
    };

    let mut tracker = RepairLoopTracker::new();
    let d1 = tracker
        .record_defect_and_decide(&store, &proj, &defect)
        .unwrap();
    assert_eq!(
        d1,
        RepairDecision::RequeuedForOwner {
            ticket_id: defect.ticket_id.clone(),
            owner_role: Role::BackEnd,
            attempt: 1,
            max_attempts: MAX_REPAIR_ATTEMPTS,
        }
    );

    let d2 = tracker
        .record_defect_and_decide(&store, &proj, &defect)
        .unwrap();
    assert!(matches!(
        d2,
        RepairDecision::RequeuedForOwner { attempt: 2, .. }
    ));

    let d3 = tracker
        .record_defect_and_decide(&store, &proj, &defect)
        .unwrap();
    assert!(matches!(
        d3,
        RepairDecision::EscalatedToOperator { attempts: 3, .. }
    ));
    assert_eq!(
        store.get_ticket(&proj, &defect.ticket_id).unwrap().status,
        TicketStatus::Blocked
    );

    // 2. Simulate crash state: expired lease + dead-run lease, in-flight outbox op, old SHA gate, stale approval.
    let expired_lease_id = LeaseId::new("lease-expired").unwrap();
    let active_lease_id = LeaseId::new("lease-alive").unwrap();
    let now = Utc::now();
    store
        .insert_lease(&ScopeLease {
            id: expired_lease_id.clone(),
            project_id: proj.clone(),
            run_id: run_id.clone(),
            ticket_id: defect.ticket_id.clone(),
            role: Role::BackEnd,
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            acquired_at: now - Duration::hours(2),
            expires_at: now - Duration::hours(1),
            released_at: None,
        })
        .unwrap();
    store
        .insert_lease(&ScopeLease {
            id: active_lease_id.clone(),
            project_id: proj.clone(),
            run_id: run_id.clone(),
            ticket_id: defect.ticket_id.clone(),
            role: Role::FrontEnd,
            write_paths: vec![SafePathPattern::new("web/**").unwrap()],
            acquired_at: now,
            expires_at: now + Duration::hours(1),
            released_at: None,
        })
        .unwrap();

    store
        .insert_outbox_op(&OutboxOperationRecord {
            id: OperationId::new("op-crash-001").unwrap(),
            project_id: proj.clone(),
            plan_id: plan_id.clone(),
            ticket_id: defect.ticket_id.clone(),
            kind: "github_ticket_sync".into(),
            status: OutboxStatus::InFlight,
            revision: 0,
            attempts: 1,
            last_error: Some("process killed".into()),
            payload: json!({}),
            updated_at: now,
        })
        .unwrap();

    let old_sha = GitSha::new("0123456789abcdef0123456789abcdef01234567").unwrap();
    let new_sha = fixture.initial_sha().clone();
    store
        .save_gate_result(
            "gate-old",
            &proj,
            &VerificationResult {
                schema_version: 1,
                ticket_id: defect.ticket_id.clone(),
                run_id: run_id.clone(),
                git_sha: old_sha,
                profile: "e2e-gate".into(),
                exit_code: 0,
                log_artifact_id: ArtifactId::new("art-oldlog").unwrap(),
                passed: true,
                evidence_kind: EvidenceKind::Local,
                invalidated_by_sha: None,
                defects: vec![],
                recorded_at: now,
            },
        )
        .unwrap();

    let stale_apr = ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new("APR-STALE").unwrap(),
        project_id: proj.clone(),
        actor: "operator".into(),
        operation_type: "github_sync".into(),
        canonical_arg_digest: Sha256Digest::from_bytes(b"old-digest"),
        scope: "github".into(),
        plan_id: Some(plan_id.clone()),
        plan_revision: Some(1),
        created_at: now - Duration::minutes(10),
        expires_at: now + Duration::minutes(30),
        nonce: "n-stale".into(),
        consumed_at: None,
    };
    store.save_approval(&stale_apr).unwrap();

    let report: CrashRecoveryReport = reconcile_after_crash(
        &store,
        fixture.path(),
        &proj,
        &approved,
        &new_sha,
        2, // policy revision bumped -> detects stale run policy
        std::slice::from_ref(&run_id),
    )
    .unwrap();

    assert!(report.released_leases.contains(&expired_lease_id));
    assert!(report.released_leases.contains(&active_lease_id));
    assert!(report.remaining_active_leases.is_empty());
    assert!(store.list_active_leases(&proj).unwrap().is_empty());
    assert_eq!(report.pending_outbox_ops.len(), 1);
    assert_eq!(report.pending_outbox_ops[0].2, OutboxStatus::InFlight);
    assert_eq!(report.invalidated_gates, 1);
    assert!(report.stale_approvals.contains(&stale_apr.id));
    assert!(report.stale_policy_runs.contains(&run_id));
    assert!(report.worktrees_pruned);

    // Stale approval CANNOT authorize resume!
    let apr_err = validate_resume_approval(&stale_apr, &approved).unwrap_err();
    assert!(matches!(apr_err, HarnessError::ApprovalRequired(_)));

    let _ = std::fs::remove_dir_all(&state_dir);
}
