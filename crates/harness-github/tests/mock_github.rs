use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use chrono::{Duration, Utc};
use harness_core::{
    AcceptanceId, ApprovalId, ApprovalRecord, CURRENT_SCHEMA_VERSION, GitHubAdapter, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, RequirementId, Role, SafePathPattern,
    Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation,
    VerificationKind,
};
use harness_github::{MockGitHubAdapter, MockGitHubBehavior};

fn block_on_ready<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = Box::pin(fut);
    match Pin::as_mut(&mut fut).poll(&mut cx) {
        Poll::Ready(val) => val,
        Poll::Pending => panic!("unexpected pending future in synchronous mock"),
    }
}

fn sample_plan() -> PlanRevision {
    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: PlanId::new("plan-demo").unwrap(),
        revision: 1,
        title: "Implement task store".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Create task store".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "passes".into(),
        }],
        deliverables: vec!["code".into()],
        out_of_scope: vec![],
        status: TicketStatus::Approved,
    };

    PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: PlanId::new("plan-demo").unwrap(),
        project_id: ProjectId::new("proj-demo").unwrap(),
        revision: 1,
        digest: Sha256Digest::from_bytes(b"plan-demo:1"),
        requirements: vec![],
        acceptance_criteria: vec![],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Approved,
        created_at: Utc::now(),
    }
}

#[test]
fn mock_github_dry_run_timeout_recovery_and_no_duplicates() {
    let plan = sample_plan();
    let approval = ApprovalRecord {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: ApprovalId::new("apr-gh-1").unwrap(),
        project_id: plan.project_id.clone(),
        actor: "operator".into(),
        operation_type: "github_sync".into(),
        canonical_arg_digest: Sha256Digest::from_bytes(
            format!("{}:{}", plan.plan_id, plan.revision).as_bytes(),
        ),
        scope: "owner/repo#1".into(),
        plan_id: Some(plan.plan_id.clone()),
        plan_revision: Some(plan.revision),
        created_at: Utc::now(),
        expires_at: Utc::now() + Duration::minutes(10),
        nonce: "nonce-abcdef12".into(),
        consumed_at: None,
    };

    let gh = MockGitHubAdapter::new(MockGitHubBehavior {
        simulate_timeout_after_first_create: true,
        ..Default::default()
    });

    // Dry run performs zero mutations.
    let preview = block_on_ready(gh.preview_sync(&plan)).unwrap();
    assert!(preview.dry_run);
    assert_eq!(gh.issue_count(), 0);

    // First apply simulates timeout after remote issue creation.
    assert!(block_on_ready(gh.apply_sync(&plan, &approval)).is_err());
    assert_eq!(gh.issue_count(), 1);

    // Repeat apply reconciles by hidden external marker without creating duplicates.
    let second = block_on_ready(gh.apply_sync(&plan, &approval)).unwrap();
    assert_eq!(gh.issue_count(), 1);
    assert_eq!(second.synced_issues.len(), 1);
}
