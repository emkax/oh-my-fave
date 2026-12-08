use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::{Duration, Utc};
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ApprovalId, ApprovalRecord, BoxFuture, EvidenceKind,
    GitHubAdapter, HandoffOutcome, OperationId, PlanId, PlanRevision, PlanStatus, Priority,
    ProjectId, Requirement, RequirementId, Role, RunId, RunStatus, SafePathPattern, ScopeLease,
    Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation,
    VerificationKind,
};
use harness_github::{
    GitHubClient, GitHubConfig, GitHubHttpResponse, GitHubOutboxPublisher, GitHubTransport,
    HttpMethod, MockGitHubAdapter, MockGitHubBehavior, SyncPolicyConfig,
};
use harness_policy::{CostEstimate, DefaultPolicyEngine, Redactor};
use harness_store::{
    GitHubMappingRecord, LocalArtifactStore, OutboxOperationRecord, OutboxStatus, ProjectRecord,
    RunRecord, SqliteStore,
};
use harness_workflow::{
    BackendRunner, CompletionLabel, DEFAULT_MAX_INTAKE_FILE_BYTES, DagScheduler,
    DeterministicFixturePmGenerator, DraftPrTarget, ExecutionMode, FrontendEvidence,
    IntegrationCoordinator, IntegrationOutcome, IntegrationRequest, RepairDecision,
    RepairLoopTracker, RoleAgentExecutor, RunReport, RunReportParams,
};
use harness_workflow::{
    SpecialistContext, SpecialistProposal, SpecialistToolkit, TrustedVerificationConfig,
    TrustedVerificationRunner, UiStateChecklist, approve_plan_revision,
    generate_validated_pm_payload, init_to_create_workspace, inspect_to_create,
    reconcile_after_crash, render_pm_artifacts, store_validated_draft_plan,
};
use harness_workspace::{
    CommandProfile, ExecutionBoundary, FixtureSandboxBackend, TempGitFixture, WorktreeManager,
};
use serde_json::{Value, json};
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

struct MockDraftPrTransport;

impl GitHubTransport for MockDraftPrTransport {
    fn execute<'a>(
        &'a self,
        method: HttpMethod,
        url: &'a str,
        body: Option<Value>,
    ) -> BoxFuture<'a, GitHubHttpResponse> {
        Box::pin(async move {
            if method == HttpMethod::Post && url.ends_with("/pulls") {
                let p = body.unwrap_or(Value::Null);
                assert_eq!(p["draft"], json!(true));
                return Ok(GitHubHttpResponse {
                    status: 201,
                    body: json!({
                        "number": 77,
                        "html_url": "https://github.com/acme/demo-app/pull/77",
                        "draft": true,
                    }),
                    retry_after_secs: None,
                    rate_limit_remaining: Some(4999),
                });
            }
            Ok(GitHubHttpResponse {
                status: 404,
                body: json!({}),
                retry_after_secs: None,
                rate_limit_remaining: Some(4999),
            })
        })
    }
}

struct E2eBeExec {
    file: &'static str,
    content: &'static str,
    run_id: RunId,
}

impl RoleAgentExecutor for E2eBeExec {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        toolkit.write_file(self.file, self.content)?;
        let out = toolkit.run_profile("backend-unit", &[])?;
        assert_eq!(out.exit_code, 0);
        Ok(SpecialistProposal::with_handoff(json!({
            "schema_version": 1,
            "ticket_id": ticket.id,
            "run_id": self.run_id,
            "role": "back-end",
            "base_sha": toolkit.base_sha(),
            "head_sha": toolkit.base_sha(),
            "artifact_ids": toolkit.recorded_artifacts(),
            "changed_files": [self.file],
            "tests": toolkit.recorded_evidence(),
            "unresolved_risks": [],
            "next_role_needs": ["testing verification"],
            "outcome": "ready_for_integration"
        })))
    }
}

struct E2eFeExec {
    run_id: RunId,
}

impl RoleAgentExecutor for E2eFeExec {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        let contract = toolkit.read_file("contracts/api.json")?;
        assert!(contract.contains("/api/health"));
        toolkit.write_file("web/e2e-panel.mjs", "export const uiOk = true;\n")?;
        let out = toolkit.run_profile("frontend-unit", &[])?;
        assert_eq!(out.exit_code, 0);
        let shot =
            toolkit.store_screenshot_evidence("screenshots/e2e-panel.png", b"PNG-E2E-SHOT")?;
        Ok(SpecialistProposal {
            raw_handoff_json: json!({
                "schema_version": 1,
                "ticket_id": ticket.id,
                "run_id": self.run_id,
                "role": "front-end",
                "base_sha": toolkit.base_sha(),
                "head_sha": toolkit.base_sha(),
                "artifact_ids": toolkit.recorded_artifacts(),
                "changed_files": ["web/e2e-panel.mjs"],
                "tests": toolkit.recorded_evidence(),
                "unresolved_risks": [],
                "next_role_needs": ["testing verification"],
                "outcome": "ready_for_integration"
            }),
            contract_revision_proposal: None,
            frontend_evidence: Some(FrontendEvidence {
                ui_states: UiStateChecklist {
                    loading: true,
                    empty: true,
                    error: true,
                    success: true,
                    accessibility_checked: true,
                },
                screenshots: vec![shot],
            }),
        })
    }
}

fn e2e_profiles() -> Vec<CommandProfile> {
    vec![
        CommandProfile {
            name: "backend-unit".into(),
            program: "node".into(),
            fixed_args: vec!["--test".into(), "server/server.test.mjs".into()],
            allow_extra_args: false,
            timeout_ms: 15_000,
            max_output_bytes: 64 * 1024,
        },
        CommandProfile {
            name: "frontend-unit".into(),
            program: "node".into(),
            fixed_args: vec!["--test".into(), "web/app.test.mjs".into()],
            allow_extra_args: false,
            timeout_ms: 15_000,
            max_output_bytes: 64 * 1024,
        },
        CommandProfile {
            name: "e2e-gate".into(),
            program: "node".into(),
            fixed_args: vec!["--test".into(), "tests/e2e.test.mjs".into()],
            allow_extra_args: false,
            timeout_ms: 15_000,
            max_output_bytes: 64 * 1024,
        },
    ]
}

#[tokio::test]
async fn full_offline_demo_e2e_with_defect_repair_and_traceability() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-e2e-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();

    // 1. Seed `to-create/` brief + agreed `contracts/api.json` cleanly in fixture repo.
    let _ = init_to_create_workspace(fixture.path()).unwrap();
    std::fs::create_dir_all(fixture.path().join("contracts")).unwrap();
    std::fs::write(
        fixture.path().join("contracts/api.json"),
        r#"{"endpoints":["GET /api/health"]}"#,
    )
    .unwrap();
    assert!(
        Command::new("git")
            .args(["add", "."])
            .current_dir(fixture.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@harness.local",
                "commit",
                "-m",
                "seed contracts and to-create"
            ])
            .current_dir(fixture.path())
            .status()
            .unwrap()
            .success()
    );

    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
    let base_sha = mgr.head_sha().unwrap();
    let proj = ProjectId::new("proj-e2e").unwrap();
    let plan_id = PlanId::new("plan-e2e").unwrap();
    let run_id = RunId::new("run-e2e-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "E2E Demo".into(),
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
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    // 2. PM intake -> generation -> rendered artifacts (verified offline) -> DAG approval.
    let redactor = Redactor::new();
    let preview = inspect_to_create(
        fixture.path(),
        &plan_id,
        DEFAULT_MAX_INTAKE_FILE_BYTES,
        &redactor,
    )
    .unwrap();
    let mut generator = DeterministicFixturePmGenerator {
        project_id: proj.clone(),
        plan_id: plan_id.clone(),
        preview: preview.clone(),
    };
    let payload = generate_validated_pm_payload(&mut generator, 2).unwrap();
    let pm_dir = state_dir.join("pm-out");
    std::fs::create_dir_all(&pm_dir).unwrap();
    let _pm_rendered = render_pm_artifacts(
        fixture.path(),
        &policy,
        &preview,
        &payload,
        &run_id,
        &harness_core::SessionId::new("sess-pm-e2e").unwrap(),
    )
    .unwrap();

    // Build executable two-ticket BE + FE plan bound to `demo-app` scopes (`server/**`, `web/**`).
    let plan_digest = Sha256Digest::from_bytes(b"e2e-exec-plan-v1");
    let t_be = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Implement health endpoint module".into(),
        role: Role::BackEnd,
        priority: Priority::P0,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Add backend health helper matching contract".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec!["contracts/api.json".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::E2e,
            expected: "e2e-gate exits 0".into(),
        }],
        deliverables: vec!["server/e2e-health.mjs".into()],
        out_of_scope: vec!["web/**".into()],
        status: TicketStatus::Draft,
    };
    let t_fe = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-002").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Implement health status UI panel".into(),
        role: Role::FrontEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-002").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-002").unwrap()],
        description: "Render UI panel for loading/empty/error/success".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("web/**").unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec!["contracts/api.json".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-002").unwrap(),
            kind: VerificationKind::E2e,
            expected: "e2e-gate exits 0".into(),
        }],
        deliverables: vec!["web/e2e-panel.mjs".into()],
        out_of_scope: vec!["server/**".into()],
        status: TicketStatus::Draft,
    };
    let draft = PlanRevision {
        schema_version: 1,
        plan_id: plan_id.clone(),
        project_id: proj.clone(),
        revision: 1,
        digest: plan_digest.clone(),
        requirements: vec![
            Requirement {
                id: RequirementId::new("REQ-001").unwrap(),
                title: "Backend Health".into(),
                motivation: "Observability".into(),
                priority: Priority::P0,
                actors: vec!["operator".into()],
                preconditions: vec![],
                expected_behavior: "Healthy JSON".into(),
                nonfunctional_constraints: vec![],
                acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
            },
            Requirement {
                id: RequirementId::new("REQ-002").unwrap(),
                title: "Frontend Status UI".into(),
                motivation: "Visibility".into(),
                priority: Priority::P1,
                actors: vec!["operator".into()],
                preconditions: vec![],
                expected_behavior: "All states rendered".into(),
                nonfunctional_constraints: vec![],
                acceptance_ids: vec![AcceptanceId::new("AC-002").unwrap()],
            },
        ],
        acceptance_criteria: vec![
            AcceptanceCriterion {
                id: AcceptanceId::new("AC-001").unwrap(),
                requirement_id: RequirementId::new("REQ-001").unwrap(),
                description: "Backend passes E2E".into(),
                verification_kind: VerificationKind::E2e,
            },
            AcceptanceCriterion {
                id: AcceptanceId::new("AC-002").unwrap(),
                requirement_id: RequirementId::new("REQ-002").unwrap(),
                description: "Frontend passes E2E".into(),
                verification_kind: VerificationKind::E2e,
            },
        ],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![t_be, t_fe],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };
    store_validated_draft_plan(&store, &policy, &draft).unwrap();
    let approved =
        approve_plan_revision(&store, &policy, &proj, &plan_id, 1, &plan_digest).unwrap();

    // 3. Mock GitHub dry-run (0 mutations) -> approved durable sync (repeat sync = 0 duplicates).
    let gh_mock = MockGitHubAdapter::new(MockGitHubBehavior::default());
    let dry = gh_mock.preview_sync(&approved).await.unwrap();
    assert!(dry.dry_run);
    assert_eq!(gh_mock.issue_count(), 0);

    let now = Utc::now();
    let sync_apr = ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new("APR-GH-SYNC").unwrap(),
        project_id: proj.clone(),
        actor: "operator".into(),
        operation_type: "github_sync".into(),
        canonical_arg_digest: approved.digest.clone(),
        scope: "github".into(),
        plan_id: Some(plan_id.clone()),
        plan_revision: Some(1),
        created_at: now,
        expires_at: now + Duration::hours(1),
        nonce: "n-sync".into(),
        consumed_at: None,
    };
    store.save_approval(&sync_apr).unwrap();
    let synced = gh_mock.apply_sync(&approved, &sync_apr).await.unwrap();
    assert_eq!(synced.synced_issues.len(), 2);
    assert_eq!(gh_mock.issue_count(), 2);
    // Repeat sync produces zero duplicate issues:
    let _synced_again = gh_mock.apply_sync(&approved, &sync_apr).await.unwrap();
    assert_eq!(gh_mock.issue_count(), 2);
    for (tid, issue_no) in &synced.synced_issues {
        store
            .upsert_github_mapping(&GitHubMappingRecord {
                project_id: proj.clone(),
                ticket_id: tid.clone(),
                issue_number: *issue_no,
                issue_node_id: format!("I_mock_{issue_no}"),
                project_item_id: Some(format!("PVTI_mock_{issue_no}")),
                last_synced_revision: 1,
                updated_at: Utc::now(),
            })
            .unwrap();
    }

    // 4. Parallel DAG dispatch for BE + FE!
    let batch = DagScheduler::select_ready_batch(&store, &approved, fixture.path(), 2).unwrap();
    assert_eq!(batch.selected.len(), 2);
    let mut outcomes = DagScheduler::execute_batch_parallel(
        &store,
        &artifacts,
        &policy,
        &mgr,
        &ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        &e2e_profiles(),
        &approved,
        &run_id,
        &base_sha,
        1,
        0,
        &batch,
        Arc::new(E2eBeExec {
            file: "server/e2e-health.mjs",
            content: "export const v = 1;\n",
            run_id: run_id.clone(),
        }),
        Arc::new(E2eFeExec {
            run_id: run_id.clone(),
        }),
    )
    .unwrap();
    assert_eq!(outcomes.len(), 2);

    // 5. Integration with injected defect (DEMO_INJECT_DEFECT=1) -> fails independent QA gate!
    let defect_verif = TrustedVerificationRunner::new(TrustedVerificationConfig {
        repo_root: fixture.path().to_path_buf(),
        state_root: state_dir.clone(),
        store: store.clone(),
        artifacts: artifacts.clone(),
        policy: policy.clone(),
        profiles: e2e_profiles(),
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        evidence_kind: EvidenceKind::Mock,
        extra_env_allow: vec![("DEMO_INJECT_DEFECT".into(), "1".into())],
        policy_revision: 0,
    });
    let fail_int = IntegrationCoordinator::integrate::<MockDraftPrTransport>(
        IntegrationRequest {
            repo_root: fixture.path(),
            state_root: &state_dir,
            store: &store,
            artifacts: &artifacts,
            verification_runner: &defect_verif,
            plan: &approved,
            run_id: &run_id,
            base_sha: &base_sha,
            specialist_outcomes: &outcomes,
            verification_profiles: vec!["e2e-gate".into()],
        },
        DraftPrTarget::LocalPreviewOnly {
            base_branch: "main".into(),
        },
    )
    .await
    .unwrap();
    let defect = match fail_int {
        IntegrationOutcome::VerificationFailed { verification, .. } => {
            assert!(!verification.passed);
            verification.defects[0].clone()
        }
        other => panic!("expected VerificationFailed with injected defect, got {other:?}"),
    };

    // 6. Defect routing & bounded rework -> re-queue BE, run fix, re-integrate cleanly!
    let be_t = store.get_ticket(&proj, &defect.ticket_id).unwrap();
    let be_t = store
        .transition_ticket_cas(&proj, &be_t.id, be_t.revision, TicketStatus::Testing)
        .unwrap();
    store
        .transition_ticket_cas(&proj, &be_t.id, be_t.revision, TicketStatus::Blocked)
        .unwrap();

    let mut tracker = RepairLoopTracker::new();
    let decision = tracker
        .record_defect_and_decide(&store, &proj, &defect)
        .unwrap();
    assert!(matches!(
        decision,
        RepairDecision::RequeuedForOwner { attempt: 1, .. }
    ));

    let be_requeue = store.get_ticket(&proj, &defect.ticket_id).unwrap();
    let fixed_be = BackendRunner::new(Arc::new(E2eBeExec {
        file: "server/e2e-health.mjs",
        content: "export const v = 2; // fixed\n",
        run_id: run_id.clone(),
    }))
    .run(
        &SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: e2e_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 2,
            policy_revision: 0,
        },
        &be_requeue,
        &approved,
    )
    .unwrap();
    outcomes[0] = fixed_be;

    // 7. Clean re-integration + independent verification + approval-gated mock draft PR!
    let clean_verif = TrustedVerificationRunner::new(TrustedVerificationConfig {
        repo_root: fixture.path().to_path_buf(),
        state_root: state_dir.clone(),
        store: store.clone(),
        artifacts: artifacts.clone(),
        policy: policy.clone(),
        profiles: e2e_profiles(),
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        evidence_kind: EvidenceKind::Mock,
        extra_env_allow: vec![],
        policy_revision: 0,
    });
    let gh_client = GitHubClient::new(
        GitHubConfig::new("acme", "demo-app", 7).unwrap(),
        MockDraftPrTransport,
    )
    .unwrap();
    let publisher = GitHubOutboxPublisher::new(
        gh_client,
        Arc::new(store.clone()),
        SyncPolicyConfig::default(),
    );
    let pr_apr = ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new("APR-DRAFT-E2E").unwrap(),
        project_id: proj.clone(),
        actor: "operator".into(),
        operation_type: "create_draft_pr".into(),
        canonical_arg_digest: approved.digest.clone(),
        scope: "github:draft_pr".into(),
        plan_id: Some(plan_id.clone()),
        plan_revision: Some(1),
        created_at: now,
        expires_at: now + Duration::hours(1),
        nonce: "n-pr-e2e".into(),
        consumed_at: None,
    };
    store.save_approval(&pr_apr).unwrap();

    let ready_int = IntegrationCoordinator::integrate(
        IntegrationRequest {
            repo_root: fixture.path(),
            state_root: &state_dir,
            store: &store,
            artifacts: &artifacts,
            verification_runner: &clean_verif,
            plan: &approved,
            run_id: &run_id,
            base_sha: &base_sha,
            specialist_outcomes: &outcomes,
            verification_profiles: vec!["e2e-gate".into()],
        },
        DraftPrTarget::ApprovedGitHub {
            publisher: &publisher,
            approval: &pr_apr,
            base_branch: "main".into(),
        },
    )
    .await
    .unwrap();

    let package = match ready_int {
        IntegrationOutcome::ReviewReady { package, .. } => package,
        other => panic!("expected ReviewReady, got {other:?}"),
    };
    assert!(package.gate_passed);
    assert_eq!(package.draft_pr.as_ref().unwrap().number, 77);
    assert!(package.draft_pr.as_ref().unwrap().draft);

    // Primary checkout must stay completely untouched at base_sha!
    assert_eq!(mgr.head_sha().unwrap(), base_sha);

    // 8. Export RunReport & assert complete traceability and unknown cost honesty.
    let run_rec = store.get_run(&proj, &run_id).unwrap();
    store
        .update_run_status_cas(&proj, &run_id, run_rec.revision, RunStatus::Completed)
        .unwrap();
    // Transition FE ticket and BE ticket to ReviewReady after passing integration gate.
    for tkt in store.list_tickets(&proj).unwrap() {
        if tkt.status == TicketStatus::ImplementationReady {
            let testing = store
                .transition_ticket_cas(&proj, &tkt.id, tkt.revision, TicketStatus::Testing)
                .unwrap();
            store
                .transition_ticket_cas(&proj, &tkt.id, testing.revision, TicketStatus::ReviewReady)
                .unwrap();
        }
    }

    let mut commit_map = BTreeMap::new();
    commit_map.insert(
        outcomes[0].ticket.id.clone(),
        outcomes[0].commit_sha.clone(),
    );
    commit_map.insert(
        outcomes[1].ticket.id.clone(),
        outcomes[1].commit_sha.clone(),
    );

    let report = RunReport::build_from_store(RunReportParams {
        store: &store,
        project_id: &proj,
        run_id: &run_id,
        plan: Some(&approved),
        review_package: Some(&package),
        commit_by_ticket: &commit_map,
        execution_mode: ExecutionMode::OfflineMock,
        cost: CostEstimate::Unknown {
            reason: "offline demo".into(),
        },
        extra_unresolved: vec![],
    })
    .unwrap();

    assert_eq!(report.completion_label, CompletionLabel::ReviewReady);
    assert_eq!(report.cost_estimate, "unknown");
    assert_eq!(report.traceability.len(), 2);
    let md = report.render_markdown_redacted(&redactor);
    assert!(md.contains("REQ-001") && md.contains("REQ-002"));
    assert!(md.contains("#77 (draft)"));
    assert!(md.contains("review-ready"));

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn standalone_role_cancellation_and_crash_resume_work_independently() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-standalone-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
    let base_sha = mgr.head_sha().unwrap();

    let proj = ProjectId::new("proj-solo").unwrap();
    let plan_id = PlanId::new("plan-solo").unwrap();
    let run_id = RunId::new("run-solo-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Solo".into(),
            repo_path: fixture.path().to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run_id.clone(),
            project_id: proj.clone(),
            plan_id: Some(plan_id.clone()),
            role: Role::BackEnd,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    let digest = Sha256Digest::from_bytes(b"solo-plan");
    let ticket = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Solo backend update".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Standalone BE execution".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "backend-unit passes".into(),
        }],
        deliverables: vec!["server/solo.mjs".into()],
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
            title: "Solo".into(),
            motivation: "Modular".into(),
            priority: Priority::P1,
            actors: vec!["dev".into()],
            preconditions: vec![],
            expected_behavior: "Runs solo".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "backend unit passes".into(),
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
    let stored_tkt = store
        .get_ticket(&proj, &TicketId::new("TKT-001").unwrap())
        .unwrap();

    // Standalone BackendRunner execution works without God Mode.
    let out = BackendRunner::new(Arc::new(E2eBeExec {
        file: "server/solo.mjs",
        content: "export const solo = true;\n",
        run_id: run_id.clone(),
    }))
    .run(
        &SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: e2e_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 1,
            policy_revision: 0,
        },
        &stored_tkt,
        &approved,
    )
    .unwrap();
    assert_eq!(out.handoff.outcome, HandoffOutcome::ReadyForIntegration);

    // Run cancellation + crash recovery reconciliation:
    let canceled = store
        .update_run_status_cas(&proj, &run_id, 1, RunStatus::Canceled)
        .unwrap();
    assert_eq!(canceled.status, RunStatus::Canceled);

    let crash_run = RunId::new("run-crashed").unwrap();
    store
        .create_run(&RunRecord {
            id: crash_run.clone(),
            project_id: proj.clone(),
            plan_id: Some(plan_id.clone()),
            role: Role::GodMode,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();
    store
        .insert_lease(&ScopeLease {
            id: harness_core::LeaseId::new("lease-crashed").unwrap(),
            project_id: proj.clone(),
            run_id: crash_run.clone(),
            ticket_id: stored_tkt.id.clone(),
            role: Role::BackEnd,
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            acquired_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(10),
            released_at: None,
        })
        .unwrap();
    store
        .insert_outbox_op(&OutboxOperationRecord {
            id: OperationId::new("op-e2e-crash").unwrap(),
            project_id: proj.clone(),
            plan_id,
            ticket_id: stored_tkt.id,
            kind: "github_ticket_sync".into(),
            status: OutboxStatus::Pending,
            revision: 0,
            attempts: 0,
            last_error: None,
            payload: json!({}),
            updated_at: Utc::now(),
        })
        .unwrap();

    let rec_report = reconcile_after_crash(
        &store,
        fixture.path(),
        &proj,
        &approved,
        &base_sha,
        0,
        std::slice::from_ref(&crash_run),
    )
    .unwrap();
    assert_eq!(rec_report.released_leases.len(), 1);
    assert_eq!(rec_report.pending_outbox_ops.len(), 1);
    assert!(store.list_active_leases(&proj).unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&state_dir);
}
