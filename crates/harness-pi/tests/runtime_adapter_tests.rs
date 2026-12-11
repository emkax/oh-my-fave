use harness_core::{GitSha, HarnessError, ProjectId, Role, RunId, SessionId, TicketId};
use harness_pi::{
    PiStreamEvent, RpcUiRequest, RuntimeEventKind, RuntimeEventNormalizer, RuntimeSessionMetadata,
    validate_resume_compatibility,
};
use serde_json::json;

fn sample_meta() -> RuntimeSessionMetadata {
    RuntimeSessionMetadata {
        schema_version: 1,
        project_id: ProjectId::new("proj-rt").unwrap(),
        run_id: RunId::new("run-rt").unwrap(),
        task_id: Some(TicketId::new("TKT-001").unwrap()),
        ticket_revision: Some(1),
        role: Role::BackEnd,
        session_id: SessionId::new("sess-rt").unwrap(),
        attempt_id: "att-1".into(),
        base_sha: GitSha::new("abcdef1").unwrap(),
        worktree_path: "wt/be".into(),
        policy_revision: 3,
        skill_revision: "skills-v1".into(),
        runtime_version: "0.85.1".into(),
        budget_usd_cents: Some(500),
        allowed_resource_handles: vec!["server/**".into()],
    }
}

#[test]
fn runtime_normalizer_dedupes_detects_gaps_redacts_secrets_and_rejects_custom_ui() {
    let mut norm = RuntimeEventNormalizer::new(
        RunId::new("run-rt").unwrap(),
        Some(TicketId::new("TKT-001").unwrap()),
        SessionId::new("sess-rt").unwrap(),
        "att-1",
    );

    let ev1 = norm.normalize_stream_event(&PiStreamEvent::ToolExecutionEnd {
        tool_call_id: "tc-1".into(),
        tool_name: "read_file".into(),
        is_error: false,
        result_preview: "secret ghp_123456789012345678901234567890123456".into(),
    });
    assert_eq!(ev1.len(), 1);
    assert_eq!(ev1[0].kind, RuntimeEventKind::ToolFinished);
    assert!(!ev1[0].payload.to_string().contains("ghp_123456"));

    // Duplicate check & sequence gap check on a downstream consumer normalizer
    let mut consumer = RuntimeEventNormalizer::new(
        RunId::new("run-rt").unwrap(),
        Some(TicketId::new("TKT-001").unwrap()),
        SessionId::new("sess-rt").unwrap(),
        "att-1",
    );
    let (accepted, gap) = consumer.accept_envelope(&ev1[0]);
    assert!(accepted && !gap);
    let (accepted_dup, gap_dup) = consumer.accept_envelope(&ev1[0]);
    assert!(
        !accepted_dup && !gap_dup,
        "replayed event ID must be dropped"
    );

    let mut future_ev = ev1[0].clone();
    future_ev.event_id = "evt-future-5".into();
    future_ev.sequence = 5;
    let (accepted_gap, gap_flag) = consumer.accept_envelope(&future_ev);
    assert!(
        accepted_gap && gap_flag,
        "sequence jump must flag snapshot recovery"
    );

    // AgentEnd with will_retry=true must NOT emit TurnSettled
    let retrying = norm.normalize_stream_event(&PiStreamEvent::AgentEnd { will_retry: true });
    assert_eq!(retrying.len(), 1);
    assert_ne!(retrying[0].kind, RuntimeEventKind::TurnSettled);

    let settled = norm.normalize_stream_event(&PiStreamEvent::AgentSettled);
    assert_eq!(settled[0].kind, RuntimeEventKind::TurnSettled);

    // Unsupported custom UI component factory must fail closed with ProtocolError
    let custom_ui = norm.normalize_stream_event(&PiStreamEvent::ExtensionUiRequest {
        raw: json!({ "type": "extension_ui_request", "id": "ui-1", "method": "custom" }),
    });
    assert_eq!(custom_ui[0].kind, RuntimeEventKind::ProtocolError);
    assert!(matches!(
        RpcUiRequest::parse_from_raw(&json!({ "method": "custom", "id": "x" })),
        Err(HarnessError::PolicyDenied(_))
    ));
}

#[test]
fn resume_compatibility_rejects_role_sha_ticket_and_policy_drift() {
    let saved = sample_meta();
    assert!(validate_resume_compatibility(&saved, &saved).is_ok());

    let mut diff_role = saved.clone();
    diff_role.role = Role::FrontEnd;
    assert!(matches!(
        validate_resume_compatibility(&saved, &diff_role),
        Err(HarnessError::PolicyDenied(_))
    ));

    let mut diff_policy = saved.clone();
    diff_policy.policy_revision = 4;
    assert!(matches!(
        validate_resume_compatibility(&saved, &diff_policy),
        Err(HarnessError::StateConflict(_))
    ));

    let mut diff_sha = saved.clone();
    diff_sha.base_sha = GitSha::new("1234567").unwrap();
    assert!(matches!(
        validate_resume_compatibility(&saved, &diff_sha),
        Err(HarnessError::StateConflict(_))
    ));

    let mut diff_tkt_rev = saved.clone();
    diff_tkt_rev.ticket_revision = Some(2);
    assert!(matches!(
        validate_resume_compatibility(&saved, &diff_tkt_rev),
        Err(HarnessError::StateConflict(_))
    ));
}
