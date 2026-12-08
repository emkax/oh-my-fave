use harness_core::{HarnessError, PolicyDecision, ProjectId, Role, RunId, SessionId, TicketId};
use harness_policy::{
    AuditContext, AuditEntry, BudgetLimits, BudgetTracker, CostEstimate, Redactor,
};
use harness_store::{ProjectRecord, RunRecord, SqliteStore, ToolEventRecord};

#[test]
fn budget_exhaustion_cancels_cleanly_and_handles_unknown_cost() {
    let mut tracker = BudgetTracker::new(BudgetLimits {
        max_turns: 2,
        max_wall_time_secs: 30,
        max_tool_calls: 3,
        max_output_bytes: 100,
        max_concurrent_workers: 2,
        max_repair_rounds: 2,
        max_tokens: Some(500),
        max_cost_microdollars: Some(1000),
    });

    // Unknown pricing keeps CostEstimate::Unknown while still allowing tracked turns.
    tracker.record_provider_usage(Some(100), None).unwrap();
    assert!(matches!(
        tracker.snapshot().cost,
        CostEstimate::Unknown { .. }
    ));

    tracker.record_turn().unwrap();
    tracker.record_turn().unwrap();
    let turn_err = tracker.record_turn().unwrap_err();
    assert!(matches!(turn_err, HarnessError::PolicyDenied(_)));
    assert!(tracker.snapshot().exhausted_reason.is_some());

    // Output byte limit exhaustion blocks cleanly.
    let mut byte_tracker = BudgetTracker::new(BudgetLimits {
        max_output_bytes: 50,
        ..Default::default()
    });
    byte_tracker.record_tool_call(40).unwrap();
    assert!(matches!(
        byte_tracker.record_tool_call(20),
        Err(HarnessError::PolicyDenied(_))
    ));
}

#[test]
fn redactor_scrubs_secrets_and_correlates_audit_events_in_store() {
    let mut redactor = Redactor::new();
    redactor.add_secret("custom-super-secret-value");

    let raw = "Called tool with sk-proj-abcdef1234567890, ghp_fakeToken987654321, AIzaSyFakeKey1234567, Bearer mysecrettoken, and custom-super-secret-value";
    let cleaned = redactor.redact_str(raw);
    assert!(!cleaned.contains("sk-proj-abcdef1234567890"));
    assert!(!cleaned.contains("ghp_fakeToken987654321"));
    assert!(!cleaned.contains("AIzaSyFakeKey1234567"));
    assert!(!cleaned.contains("mysecrettoken"));
    assert!(!cleaned.contains("custom-super-secret-value"));
    assert!(cleaned.contains("[REDACTED]"));

    let tmp = std::env::temp_dir().join("harness-audit-test");
    let store = SqliteStore::open_in_memory(&tmp).unwrap();
    let proj = ProjectId::new("proj-aud").unwrap();
    let run = RunId::new("run-aud").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Audit".into(),
            repo_path: "/tmp/aud".into(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run.clone(),
            project_id: proj.clone(),
            plan_id: None,
            role: Role::BackEnd,
            status: harness_core::RunStatus::Running,
            revision: 1,
            policy_revision: 1,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();

    let dec = PolicyDecision::Deny {
        reason_code: "DENY_UNKNOWN_TOOL".into(),
        reason: "unknown tool".into(),
    };
    let entry = AuditEntry::from_decision(
        AuditContext {
            correlation_id: "corr-999".into(),
            project_id: proj.clone(),
            run_id: run.clone(),
            session_id: Some(SessionId::new("sess-1").unwrap()),
            ticket_id: Some(TicketId::new("TKT-001").unwrap()),
            role: Role::BackEnd,
            tool_name: "mystery_tool".into(),
            latency_ms: 12,
            policy_revision: 1,
        },
        &dec,
        raw,
        &redactor,
    );
    assert!(!entry.summary.contains("sk-proj-"));

    store
        .record_tool_event(&ToolEventRecord {
            project_id: entry.project_id,
            run_id: entry.run_id,
            session_id: entry.session_id,
            ticket_id: entry.ticket_id,
            role: entry.role,
            correlation_id: entry.correlation_id,
            tool_name: entry.tool_name,
            decision: entry.decision,
            reason_code: entry.reason_code,
            latency_ms: entry.latency_ms,
            policy_revision: entry.policy_revision,
            created_at: entry.created_at,
        })
        .unwrap();

    let events = store.list_tool_events(&proj, &run).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].correlation_id, "corr-999");
    assert_eq!(events[0].decision, "deny");
    assert_eq!(events[0].reason_code, "DENY_UNKNOWN_TOOL");
}
