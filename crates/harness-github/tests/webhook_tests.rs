use std::sync::Arc;

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, CURRENT_SCHEMA_VERSION, HarnessError, OperationId, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role,
    SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_github::{
    WebhookHeaders, WebhookProcessor, compute_github_signature, render_ticket_marker,
    verify_github_signature,
};
use harness_store::{OutboxOperationRecord, OutboxStatus, ProjectRecord, SqliteStore};
use serde_json::json;

fn seed_store_with_ticket() -> (Arc<SqliteStore>, ProjectId, TicketId, OperationId) {
    let store = Arc::new(SqliteStore::open_in_memory("state").unwrap());
    let proj = ProjectId::new("proj-wh").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "wh-proj".into(),
            repo_path: "repo".into(),
            created_at: Utc::now(),
        })
        .unwrap();

    let plan_id = PlanId::new("plan-wh").unwrap();
    let tid = TicketId::new("TKT-101").unwrap();
    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: tid.clone(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Webhook target ticket".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Track webhook edits without blind overwrite".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("src/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Integration,
            expected: "tests pass".into(),
        }],
        deliverables: vec!["src/lib.rs".into()],
        out_of_scope: vec![],
        status: TicketStatus::Approved,
    };
    let plan = PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: plan_id.clone(),
        project_id: proj.clone(),
        revision: 1,
        digest: Sha256Digest::from_bytes(b"plan-wh"),
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-001").unwrap(),
            title: "Core sync".into(),
            motivation: "Track webhooks".into(),
            priority: Priority::P1,
            actors: vec!["operator".into()],
            preconditions: vec![],
            expected_behavior: "Flag conflicts".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "Conflicts detected cleanly".into(),
            verification_kind: VerificationKind::Integration,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Approved,
        created_at: Utc::now(),
    };
    store.save_plan_revision(&plan).unwrap();

    let op_id = OperationId::new("op-wh-101").unwrap();
    store
        .insert_outbox_op(&OutboxOperationRecord {
            id: op_id.clone(),
            project_id: proj.clone(),
            plan_id,
            ticket_id: tid.clone(),
            kind: "upsert_issue".into(),
            status: OutboxStatus::Succeeded,
            revision: 1,
            attempts: 1,
            last_error: None,
            payload: json!({"body_sha256": "original-sha"}),
            updated_at: Utc::now(),
        })
        .unwrap();

    (store, proj, tid, op_id)
}

#[test]
fn webhook_verifies_hmac_rejects_replay_and_flags_human_edit_conflict() {
    let secret = b"ohmyfave-webhook-secret";
    let (store, proj, tid, op_id) = seed_store_with_ticket();
    let processor = WebhookProcessor::new(Arc::clone(&store), secret.to_vec());

    let marker = render_ticket_marker(&tid);
    let payload = json!({
        "action": "edited",
        "changes": { "body": { "from": "old" } },
        "issue": {
            "number": 42,
            "state": "closed",
            "title": "Human edited title",
            "body": format!("Human edited description\n\n{marker}"),
        }
    });
    let raw = serde_json::to_vec(&payload).unwrap();
    let sig = compute_github_signature(secret, &raw);
    assert!(verify_github_signature(secret, &raw, &sig));
    assert!(!verify_github_signature(secret, b"tampered", &sig));
    assert!(!verify_github_signature(b"", &raw, &sig));

    // Invalid signature must fail closed BEFORE recording delivery ID.
    let bad_headers = WebhookHeaders {
        delivery_id: "deliv-1".into(),
        event: "issues".into(),
        signature_256: "sha256=0000000000000000000000000000000000000000000000000000000000000000"
            .into(),
    };
    assert!(matches!(
        processor.process_event(&proj, &bad_headers, &raw),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Valid delivery succeeds, detects conflict AND status drift, marks outbox Conflict.
    let good_headers = WebhookHeaders {
        delivery_id: "deliv-1".into(),
        event: "issues".into(),
        signature_256: sig,
    };
    let outcome = processor
        .process_event(&proj, &good_headers, &raw)
        .expect("valid webhook should process");
    assert_eq!(outcome.ticket_id, Some(tid.clone()));
    assert!(outcome.conflict.is_some());
    assert!(outcome.status_drift.as_deref().unwrap().contains("closed"));

    let op = store.get_outbox_op(&proj, &op_id).unwrap().unwrap();
    assert_eq!(op.status, OutboxStatus::Conflict);

    // Replay of the same delivery ID must fail with StateConflict.
    let replay = processor.process_event(&proj, &good_headers, &raw);
    assert!(matches!(replay, Err(HarnessError::StateConflict(_))));
}
