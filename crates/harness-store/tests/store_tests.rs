use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use chrono::{Duration, Utc};
use harness_core::{
    AcceptanceId, ApprovalId, ApprovalRecord, ArtifactStore, CURRENT_SCHEMA_VERSION, HarnessError,
    PlanId, PlanRevision, PlanStatus, Priority, ProjectId, PutArtifactRequest, RequirementId, Role,
    RunId, RunStatus, SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use uuid::Uuid;

fn block_on_ready<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = Box::pin(fut);
    match Pin::as_mut(&mut fut).poll(&mut cx) {
        Poll::Ready(val) => val,
        Poll::Pending => panic!("unexpected pending future"),
    }
}

struct TempDir(std::path::PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("harness-store-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_plan(project_id: &ProjectId) -> PlanRevision {
    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: PlanId::new("plan-1").unwrap(),
        revision: 1,
        title: "Store test ticket".into(),
        role: Role::BackEnd,
        priority: Priority::P0,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Test persistence".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "ok".into(),
        }],
        deliverables: vec!["code".into()],
        out_of_scope: vec![],
        status: TicketStatus::Draft,
    };

    PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: PlanId::new("plan-1").unwrap(),
        project_id: project_id.clone(),
        revision: 1,
        digest: Sha256Digest::from_bytes(b"plan-1"),
        requirements: vec![],
        acceptance_criteria: vec![],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    }
}

#[test]
fn migration_restart_cas_cross_project_and_artifact_integrity() {
    let tmp = TempDir::new();
    let proj_a = ProjectId::new("proj-a").unwrap();
    let proj_b = ProjectId::new("proj-b").unwrap();

    // Open fresh SQLite store, run migration, insert data.
    {
        let store = SqliteStore::open(&tmp.0).unwrap();
        assert_eq!(store.schema_version().unwrap(), 2);

        store
            .create_or_get_project(&ProjectRecord {
                id: proj_a.clone(),
                name: "Project A".into(),
                repo_path: "/tmp/a".into(),
                created_at: Utc::now(),
            })
            .unwrap();
        store
            .create_or_get_project(&ProjectRecord {
                id: proj_b.clone(),
                name: "Project B".into(),
                repo_path: "/tmp/b".into(),
                created_at: Utc::now(),
            })
            .unwrap();

        let plan = sample_plan(&proj_a);
        store.save_plan_revision(&plan).unwrap();
        store
            .approve_plan_revision_cas(&proj_a, &plan.plan_id, 1)
            .unwrap();

        store
            .create_run(&RunRecord {
                id: RunId::new("run-a1").unwrap(),
                project_id: proj_a.clone(),
                plan_id: Some(plan.plan_id.clone()),
                role: Role::GodMode,
                status: RunStatus::Running,
                revision: 1,
                policy_revision: 1,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .unwrap();
    }

    // Reopen store (simulates process restart) and verify state + CAS + cross-project denial.
    let store = SqliteStore::open(&tmp.0).unwrap();
    let tkt = store
        .get_ticket(&proj_a, &TicketId::new("TKT-001").unwrap())
        .unwrap();
    assert_eq!(tkt.status, TicketStatus::Approved);

    // CAS update succeeds on matching revision, rejects stale revision.
    let updated = store
        .transition_ticket_cas(&proj_a, &tkt.id, 1, TicketStatus::Queued)
        .unwrap();
    assert_eq!(updated.revision, 2);
    let stale_err = store
        .transition_ticket_cas(&proj_a, &tkt.id, 1, TicketStatus::Blocked)
        .unwrap_err();
    assert!(matches!(stale_err, HarnessError::StateConflict(_)));

    // Cross-project reads must fail closed with PolicyDenied.
    let cross_plan = store.get_plan_revision(&proj_b, &PlanId::new("plan-1").unwrap(), 1);
    assert!(matches!(cross_plan, Err(HarnessError::PolicyDenied(_))));
    let cross_run = store.get_run(&proj_b, &RunId::new("run-a1").unwrap());
    assert!(matches!(cross_run, Err(HarnessError::PolicyDenied(_))));

    // Approval atomic consume prevents replay.
    let apr = ApprovalRecord {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: ApprovalId::new("apr-1").unwrap(),
        project_id: proj_a.clone(),
        actor: "operator".into(),
        operation_type: "github_sync".into(),
        canonical_arg_digest: Sha256Digest::from_bytes(b"args"),
        scope: "repo#1".into(),
        plan_id: Some(PlanId::new("plan-1").unwrap()),
        plan_revision: Some(1),
        created_at: Utc::now(),
        expires_at: Utc::now() + Duration::minutes(10),
        nonce: "nonce-12345678".into(),
        consumed_at: None,
    };
    store.save_approval(&apr).unwrap();
    assert!(matches!(
        store.consume_approval(&proj_b, &apr.id),
        Err(HarnessError::PolicyDenied(_))
    ));
    let consumed = store.consume_approval(&proj_a, &apr.id).unwrap();
    assert!(consumed.consumed_at.is_some());
    assert!(matches!(
        store.consume_approval(&proj_a, &apr.id),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Content-addressed artifact store verifies SHA-256 and detects tampering.
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let art = block_on_ready(artifacts.put_bytes(PutArtifactRequest {
        project_id: &proj_a,
        owner_role: Role::Testing,
        run_id: &RunId::new("run-a1").unwrap(),
        relative_path: "logs/gate.log",
        media_type: "text/plain",
        provenance: "unit-test",
        bytes: b"all tests passed\n",
    }))
    .unwrap();
    let loaded = block_on_ready(artifacts.get_bytes(&proj_a, &art.id)).unwrap();
    assert_eq!(loaded, b"all tests passed\n");

    // Cross-project artifact read denied.
    assert!(matches!(
        block_on_ready(artifacts.get_bytes(&proj_b, &art.id)),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Corrupt blob on disk and verify integrity error.
    let blob_path = tmp
        .0
        .join("projects")
        .join("proj-a")
        .join("artifacts")
        .join(art.sha256.as_str());
    fs::write(&blob_path, b"tampered!").unwrap();
    assert!(matches!(
        block_on_ready(artifacts.get_bytes(&proj_a, &art.id)),
        Err(HarnessError::StateConflict(_))
    ));
}
