use chrono::Utc;
use harness_core::{
    AcceptanceId, ApprovalId, ApprovalRecord, ArtifactId, CURRENT_SCHEMA_VERSION,
    CommandExecutionEvidence, ContractSchema, EvidenceKind, GitSha, Handoff, HandoffOutcome,
    PlanId, PlanRevision, PlanStatus, PolicyRequest, Priority, ProjectId, RequirementId, Role,
    RunId, SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind, VerificationResult, validate_against_schema,
};
use serde_json::json;

fn sample_ticket() -> Ticket {
    Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: PlanId::new("plan-demo").unwrap(),
        revision: 1,
        title: "Implement task creation endpoint".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Create validated endpoint according to the approved contract.".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![
                SafePathPattern::new("server/src/tasks/**").unwrap(),
                SafePathPattern::new("server/tests/**").unwrap(),
            ],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec!["API-CONTRACT.yaml#/paths/~1tasks".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Integration,
            expected: "Valid input returns 201".into(),
        }],
        deliverables: vec!["implementation".into(), "tests".into(), "handoff".into()],
        out_of_scope: vec!["UI changes".into()],
        status: TicketStatus::Draft,
    }
}

#[test]
fn rejects_invalid_roles_ids_and_paths() {
    assert!("super-admin".parse::<Role>().is_err());
    assert!(TicketId::new("BAD-1").is_err());
    assert!(TicketId::new("TKT-12").is_err());
    assert!(RequirementId::new("REQ-01").is_err());
    assert!(AcceptanceId::new("AC-1").is_err());
    assert!(ProjectId::new("../escape").is_err());
    assert!(ProjectId::new("").is_err());
    assert!(Sha256Digest::new("not-hex").is_err());
    assert!(GitSha::new("xyz1234").is_err());

    assert!(SafePathPattern::new("../secret").is_err());
    assert!(SafePathPattern::new("/etc/passwd").is_err());
    assert!(SafePathPattern::new("C:foo").is_err());
    assert!(SafePathPattern::new("server\\src\\app.rs").is_err());
    assert!(SafePathPattern::new("server/src/**").is_ok());
}

#[test]
fn ticket_lifecycle_transitions_enforce_state_machine() {
    assert!(TicketStatus::Draft.can_transition_to(TicketStatus::Approved));
    assert!(!TicketStatus::Draft.can_transition_to(TicketStatus::Done));
    assert!(!TicketStatus::ImplementationReady.can_transition_to(TicketStatus::Done));
    assert!(TicketStatus::Testing.can_transition_to(TicketStatus::ReviewReady));
    assert!(TicketStatus::Testing.can_transition_to(TicketStatus::Queued));
    assert!(
        TicketStatus::Draft
            .transition_to(TicketStatus::Done)
            .is_err()
    );
}

#[test]
fn ticket_handoff_approval_plan_and_verification_validate_against_schemas() {
    let ticket = sample_ticket();
    ticket.validate().unwrap();
    let ticket_val = serde_json::to_value(&ticket).unwrap();
    validate_against_schema(ContractSchema::TicketV1, &ticket_val).unwrap();
    let roundtrip: Ticket = serde_json::from_value(ticket_val).unwrap();
    assert_eq!(roundtrip, ticket);

    let handoff = Handoff {
        schema_version: CURRENT_SCHEMA_VERSION,
        ticket_id: ticket.id.clone(),
        run_id: RunId::new("run-001").unwrap(),
        role: Role::BackEnd,
        base_sha: GitSha::new("abcdef1").unwrap(),
        head_sha: GitSha::new("1234567").unwrap(),
        artifact_ids: vec![ArtifactId::new("art-001").unwrap()],
        changed_files: vec![SafePathPattern::new("server/src/tasks/create.js").unwrap()],
        tests: vec![CommandExecutionEvidence {
            profile: "backend-unit".into(),
            exit_code: 0,
            log_artifact_id: ArtifactId::new("art-002").unwrap(),
            passed: true,
        }],
        unresolved_risks: vec![],
        next_role_needs: vec!["Frontend can integrate against POST /tasks".into()],
        outcome: HandoffOutcome::ReadyForIntegration,
    };
    validate_against_schema(
        ContractSchema::HandoffV1,
        &serde_json::to_value(&handoff).unwrap(),
    )
    .unwrap();

    let approval = ApprovalRecord {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: ApprovalId::new("apr-001").unwrap(),
        project_id: ProjectId::new("proj-demo").unwrap(),
        actor: "operator".into(),
        operation_type: "github_sync".into(),
        canonical_arg_digest: Sha256Digest::from_bytes(b"plan-demo:1"),
        scope: "owner/repo#1".into(),
        plan_id: Some(PlanId::new("plan-demo").unwrap()),
        plan_revision: Some(1),
        created_at: Utc::now(),
        expires_at: Utc::now(),
        nonce: "nonce-12345678".into(),
        consumed_at: None,
    };
    validate_against_schema(
        ContractSchema::ApprovalV1,
        &serde_json::to_value(&approval).unwrap(),
    )
    .unwrap();

    let verification = VerificationResult {
        schema_version: CURRENT_SCHEMA_VERSION,
        ticket_id: ticket.id.clone(),
        run_id: RunId::new("run-001").unwrap(),
        git_sha: GitSha::new("1234567").unwrap(),
        profile: "integration-gate".into(),
        exit_code: 0,
        log_artifact_id: ArtifactId::new("art-003").unwrap(),
        passed: true,
        evidence_kind: EvidenceKind::Local,
        invalidated_by_sha: None,
        defects: vec![],
        recorded_at: Utc::now(),
    };
    validate_against_schema(
        ContractSchema::VerificationResultV1,
        &serde_json::to_value(&verification).unwrap(),
    )
    .unwrap();

    let plan = PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: PlanId::new("plan-demo").unwrap(),
        project_id: ProjectId::new("proj-demo").unwrap(),
        revision: 1,
        digest: Sha256Digest::from_bytes(b"plan-demo"),
        requirements: vec![],
        acceptance_criteria: vec![],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };
    validate_against_schema(
        ContractSchema::PlanRevisionV1,
        &serde_json::to_value(&plan).unwrap(),
    )
    .unwrap();
}

#[test]
fn security_schemas_fail_closed_on_unknown_fields_while_data_schemas_allow_additive_metadata() {
    let mut ticket_val = serde_json::to_value(sample_ticket()).unwrap();
    ticket_val["non_critical_note"] = json!("future additive field");
    validate_against_schema(ContractSchema::TicketV1, &ticket_val).unwrap();

    // TicketScope is security-critical and must reject unknown fields.
    let mut bad_scope_ticket = serde_json::to_value(sample_ticket()).unwrap();
    bad_scope_ticket["scope"]["allow_all"] = json!(true);
    assert!(validate_against_schema(ContractSchema::TicketV1, &bad_scope_ticket).is_err());

    // ApprovalRecord is security-critical and must reject unknown fields in both serde and JSON schema.
    let mut bad_approval = json!({
        "schema_version": 1,
        "id": "apr-1",
        "project_id": "proj-1",
        "actor": "operator",
        "operation_type": "github_sync",
        "canonical_arg_digest": Sha256Digest::from_bytes(b"x").as_str(),
        "scope": "repo",
        "plan_id": null,
        "plan_revision": null,
        "created_at": "2026-12-08T00:00:00Z",
        "expires_at": "2026-12-08T01:00:00Z",
        "nonce": "nonce-12345678",
        "consumed_at": null,
        "bypass_all": true
    });
    assert!(validate_against_schema(ContractSchema::ApprovalV1, &bad_approval).is_err());
    assert!(serde_json::from_value::<ApprovalRecord>(bad_approval.take()).is_err());

    // PolicyRequest must fail closed on forged extra fields.
    let bad_policy_req = json!({
        "project_id": "proj-1",
        "run_id": "run-1",
        "session_id": "sess-1",
        "role": "back-end",
        "ticket_id": null,
        "policy_revision": 1,
        "required_capability": "read_project_source",
        "action": { "RunCommandProfile": { "profile": "test" } },
        "arg_digest": Sha256Digest::from_bytes(b"y").as_str(),
        "approval_id": null,
        "god_override": true
    });
    assert!(serde_json::from_value::<PolicyRequest>(bad_policy_req).is_err());
}
