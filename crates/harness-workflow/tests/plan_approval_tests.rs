use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use harness_core::{
    ActionKind, Capability, GitSha, HarnessError, OpenDecision, PlanId, PlanStatus, PolicyDecision,
    PolicyEngine, PolicyRequest, ProjectId, Role, RunId, SafePathPattern, SessionId, Sha256Digest,
    TicketId, TicketStatus,
};
use harness_policy::{DefaultPolicyEngine, Redactor};
use harness_store::{ProjectRecord, SqliteStore};
use harness_workflow::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, DeterministicFixturePmGenerator, approve_plan_revision,
    ensure_plan_executable, generate_validated_pm_payload, init_to_create_workspace,
    inspect_to_create, invalidate_on_plan_revision_change, render_pm_artifacts,
    store_validated_draft_plan, validate_plan_graph,
};
use uuid::Uuid;

fn fixture_brief() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("project")
        .join("to-create")
        .join("requests")
        .join("brief.md")
}

#[test]
fn dag_rejects_cycles_missing_deps_out_of_scope_writes_ac_gaps_and_blocking_decisions() {
    let tmp = std::env::temp_dir().join(format!("harness-plan-val-{}", Uuid::new_v4()));
    let tc = init_to_create_workspace(&tmp).unwrap();
    fs::copy(fixture_brief(), tc.join("requests/brief.md")).unwrap();

    let proj = ProjectId::new("proj-dag").unwrap();
    let plan_id = PlanId::new("plan-demo").unwrap();
    let preview = inspect_to_create(
        &tmp,
        &plan_id,
        DEFAULT_MAX_INTAKE_FILE_BYTES,
        &Redactor::new(),
    )
    .unwrap();
    let mut generator = DeterministicFixturePmGenerator {
        project_id: proj.clone(),
        plan_id: plan_id.clone(),
        preview: preview.clone(),
    };
    let payload = generate_validated_pm_payload(&mut generator, 2).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let rendered = render_pm_artifacts(
        &tmp,
        &policy,
        &preview,
        &payload,
        &RunId::new("run-1").unwrap(),
        &SessionId::new("sess-1").unwrap(),
    )
    .unwrap();

    // Valid plan passes topological ordering.
    let valid = validate_plan_graph(&rendered.plan, &policy).unwrap();
    assert_eq!(valid.topological_order.len(), 3);

    // 1. Cycle rejected (TKT-001 -> TKT-002 -> TKT-001).
    let mut cyclic = rendered.plan.clone();
    cyclic.tickets[0]
        .dependencies
        .push(TicketId::new("TKT-002").unwrap());
    cyclic.tickets[1]
        .dependencies
        .push(TicketId::new("TKT-001").unwrap());
    assert!(matches!(
        validate_plan_graph(&cyclic, &policy),
        Err(HarnessError::Validation(_))
    ));

    // 2. Missing dependency rejected.
    let mut missing_dep = rendered.plan.clone();
    missing_dep.tickets[0]
        .dependencies
        .push(TicketId::new("TKT-999").unwrap());
    assert!(matches!(
        validate_plan_graph(&missing_dep, &policy),
        Err(HarnessError::Validation(_))
    ));

    // 3. Out-of-scope write (FrontEnd writing server/**) rejected.
    let mut bad_scope = rendered.plan.clone();
    bad_scope.tickets[1]
        .scope
        .write_paths
        .push(SafePathPattern::new("server/hack.mjs").unwrap());
    assert!(matches!(
        validate_plan_graph(&bad_scope, &policy),
        Err(HarnessError::PolicyDenied(_))
    ));

    // 4. AC gap rejected.
    let mut ac_gap = rendered.plan.clone();
    ac_gap.tickets[2].verification.clear();
    assert!(matches!(
        validate_plan_graph(&ac_gap, &policy),
        Err(HarnessError::Validation(_))
    ));

    // 5. Blocking unresolved open decision blocks approval.
    let mut blocked_dec = rendered.plan.clone();
    blocked_dec.open_decisions.push(OpenDecision {
        id: "DEC-1".into(),
        question: "Confirm storage backend".into(),
        blocking: true,
        resolved: false,
        resolution: None,
    });
    assert!(matches!(
        validate_plan_graph(&blocked_dec, &policy),
        Err(HarnessError::Validation(_))
    ));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn plan_approval_is_immutable_scoped_and_invalidates_stale_tickets_on_revision_change() {
    let tmp = std::env::temp_dir().join(format!("harness-plan-apr-{}", Uuid::new_v4()));
    let tc = init_to_create_workspace(&tmp).unwrap();
    fs::copy(fixture_brief(), tc.join("requests/brief.md")).unwrap();

    let proj = ProjectId::new("proj-apr").unwrap();
    let plan_id = PlanId::new("plan-demo").unwrap();
    let preview = inspect_to_create(
        &tmp,
        &plan_id,
        DEFAULT_MAX_INTAKE_FILE_BYTES,
        &Redactor::new(),
    )
    .unwrap();
    let mut generator = DeterministicFixturePmGenerator {
        project_id: proj.clone(),
        plan_id: plan_id.clone(),
        preview: preview.clone(),
    };
    let payload = generate_validated_pm_payload(&mut generator, 2).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let rendered = render_pm_artifacts(
        &tmp,
        &policy,
        &preview,
        &payload,
        &RunId::new("run-1").unwrap(),
        &SessionId::new("sess-1").unwrap(),
    )
    .unwrap();

    let store = SqliteStore::open_in_memory(&tmp).unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Plan Test".into(),
            repo_path: tmp.to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })
        .unwrap();

    store_validated_draft_plan(&store, &policy, &rendered.plan).unwrap();

    // Draft plan cannot execute before approval.
    assert!(matches!(
        ensure_plan_executable(&store, &proj, &plan_id, 1),
        Err(HarnessError::StateConflict(_))
    ));

    // Wrong digest fails approval.
    assert!(matches!(
        approve_plan_revision(
            &store,
            &policy,
            &proj,
            &plan_id,
            1,
            &Sha256Digest::from_bytes(b"wrong")
        ),
        Err(HarnessError::StateConflict(_))
    ));

    // Correct digest approves immutably.
    let approved =
        approve_plan_revision(&store, &policy, &proj, &plan_id, 1, &rendered.plan.digest).unwrap();
    assert_eq!(approved.status, PlanStatus::Approved);
    assert!(ensure_plan_executable(&store, &proj, &plan_id, 1).is_ok());

    // Re-approving immutable approved revision fails.
    assert!(matches!(
        approve_plan_revision(&store, &policy, &proj, &plan_id, 1, &rendered.plan.digest),
        Err(HarnessError::StateConflict(_))
    ));

    // Plan approval does NOT grant blanket permission for external GitHub mutation.
    let gh_req = PolicyRequest {
        project_id: proj.clone(),
        run_id: RunId::new("run-1").unwrap(),
        session_id: SessionId::new("sess-1").unwrap(),
        role: Role::ProjectManager,
        ticket_id: None,
        policy_revision: 1,
        required_capability: Capability::PublishGitHubPlan,
        action: ActionKind::GitHubSync {
            operation: "publish".into(),
        },
        arg_digest: rendered.plan.digest.clone(),
        approval_id: None,
    };
    assert!(matches!(
        policy.evaluate(&gh_req, None).unwrap(),
        PolicyDecision::NeedsApproval { .. }
    ));

    // Plan revision change invalidates downstream tickets to Blocked.
    let invalidated =
        invalidate_on_plan_revision_change(&store, &proj, &GitSha::new("abcdef1").unwrap())
            .unwrap();
    assert_eq!(invalidated, 3);
    let tkt1 = store
        .get_ticket(&proj, &TicketId::new("TKT-001").unwrap())
        .unwrap();
    assert_eq!(tkt1.status, TicketStatus::Blocked);

    let _ = fs::remove_dir_all(&tmp);
}
