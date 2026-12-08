use std::collections::BTreeMap;

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ArtifactId, ArtifactRef, EvidenceKind, GitSha, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role, RunId,
    RunStatus, SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind, VerificationResult,
};
use harness_policy::{CostEstimate, DefaultPolicyEngine, Redactor};
use harness_store::{GitHubMappingRecord, ProjectRecord, RunRecord, SqliteStore, ToolEventRecord};
use harness_workflow::{
    CompletionLabel, ExecutionMode, RunReport, RunReportParams, approve_plan_revision,
    store_validated_draft_plan,
};
use uuid::Uuid;

#[test]
fn report_traces_req_ac_ticket_sha_gate_github_preserves_unknown_cost_and_redacts_secrets() {
    let state_dir = std::env::temp_dir().join(format!("harness-report-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();

    let proj = ProjectId::new("proj-rep").unwrap();
    let plan_id = PlanId::new("plan-rep").unwrap();
    let run_id = RunId::new("run-rep-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Report Demo".into(),
            repo_path: "C:/repo".into(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run_id.clone(),
            project_id: proj.clone(),
            plan_id: Some(plan_id.clone()),
            role: Role::GodMode,
            status: RunStatus::Completed,
            revision: 1,
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    let digest = Sha256Digest::from_bytes(b"rep-plan");
    let ticket = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Build health API".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Health endpoint".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::E2e,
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
            title: "Health API".into(),
            motivation: "Observability".into(),
            priority: Priority::P1,
            actors: vec!["user".into()],
            preconditions: vec![],
            expected_behavior: "200 ok".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "GET /health succeeds".into(),
            verification_kind: VerificationKind::E2e,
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

    let sha = GitSha::new("abcdef0123456789abcdef0123456789abcdef01").unwrap();
    let log_art = ArtifactRef {
        schema_version: 1,
        id: ArtifactId::new("art-qalog").unwrap(),
        project_id: proj.clone(),
        owner_role: Role::Testing,
        run_id: run_id.clone(),
        relative_path: SafePathPattern::new("verification/e2e.log").unwrap(),
        media_type: "text/plain".into(),
        sha256: Sha256Digest::from_bytes(b"passed log"),
        size_bytes: 10,
        provenance: "trusted-verification-runner".into(),
    };
    store.save_artifact_ref(&log_art).unwrap();
    store
        .save_gate_result(
            "gate-1",
            &proj,
            &VerificationResult {
                schema_version: 1,
                ticket_id: TicketId::new("TKT-001").unwrap(),
                run_id: run_id.clone(),
                git_sha: sha.clone(),
                profile: "e2e-gate".into(),
                exit_code: 0,
                log_artifact_id: log_art.id.clone(),
                passed: true,
                evidence_kind: EvidenceKind::Local,
                invalidated_by_sha: None,
                defects: vec![],
                recorded_at: Utc::now(),
            },
        )
        .unwrap();
    store
        .upsert_github_mapping(&GitHubMappingRecord {
            project_id: proj.clone(),
            ticket_id: TicketId::new("TKT-001").unwrap(),
            issue_number: 17,
            issue_node_id: "I_kwDO_17".into(),
            project_item_id: Some("PVTI_17".into()),
            last_synced_revision: 1,
            updated_at: Utc::now(),
        })
        .unwrap();
    store
        .record_tool_event(&ToolEventRecord {
            project_id: proj.clone(),
            run_id: run_id.clone(),
            session_id: None,
            ticket_id: Some(TicketId::new("TKT-001").unwrap()),
            role: Role::BackEnd,
            correlation_id: "corr-1".into(),
            tool_name: "write_file".into(),
            decision: "allow".into(),
            reason_code: "ok".into(),
            latency_ms: 4,
            policy_revision: 0,
            created_at: Utc::now(),
        })
        .unwrap();

    let mut commits = BTreeMap::new();
    commits.insert(TicketId::new("TKT-001").unwrap(), sha);

    // Inject secret-like string into extra_unresolved to verify redaction catches it in both JSON & MD!
    let secret = "ghp_verySecretTokenValue9876543210";
    let report = RunReport::build_from_store(RunReportParams {
        store: &store,
        project_id: &proj,
        run_id: &run_id,
        plan: Some(&approved),
        review_package: None,
        commit_by_ticket: &commits,
        execution_mode: ExecutionMode::LocalVerified,
        cost: CostEstimate::Unknown {
            reason: "no live billing".into(),
        },
        extra_unresolved: vec![format!("Diagnostic saw leaked token {secret}")],
    })
    .unwrap();

    assert_eq!(report.execution_mode, ExecutionMode::LocalVerified);
    assert_eq!(report.completion_label, CompletionLabel::Blocked);
    assert_eq!(report.cost_estimate, "unknown");
    assert_eq!(report.traceability.len(), 1);
    assert_eq!(report.traceability[0].github_issue_number, Some(17));
    assert!(
        report.traceability[0]
            .gate
            .as_ref()
            .unwrap()
            .log_sha256
            .is_some()
    );

    let redactor = Redactor::new();
    let json_out = report.render_json_redacted(&redactor).unwrap();
    let md_out = report.render_markdown_redacted(&redactor);
    assert!(!json_out.contains(secret));
    assert!(!md_out.contains(secret));
    assert!(md_out.contains("local-verified"));
    assert!(md_out.contains("unknown"));
    assert!(md_out.contains("REQ-001"));
    assert!(md_out.contains("AC-001"));
    assert!(md_out.contains("#17"));

    let _ = std::fs::remove_dir_all(&state_dir);
}
