use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::{Duration, Utc};
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ApprovalId, ApprovalRecord, BoxFuture, EvidenceKind, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role, RunId,
    RunStatus, SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_github::{
    GitHubClient, GitHubConfig, GitHubHttpResponse, GitHubOutboxPublisher, GitHubTransport,
    HttpMethod, SyncPolicyConfig,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    BackendRunner, DraftPrTarget, FrontendEvidence, FrontendRunner, IntegrationCoordinator,
    IntegrationOutcome, IntegrationRequest, RoleAgentExecutor, SpecialistContext,
    SpecialistProposal, SpecialistToolkit, TrustedVerificationConfig, TrustedVerificationRunner,
    UiStateChecklist, approve_plan_revision, store_validated_draft_plan,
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
                        "number": 42,
                        "html_url": "https://github.com/acme/demo-app/pull/42",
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

enum StubAction {
    Backend(&'static str, &'static str),
    Frontend(&'static str, &'static str),
    SharedConflict(&'static str),
}

struct ConfigurableExecutor {
    action: StubAction,
    run_id: RunId,
}

impl RoleAgentExecutor for ConfigurableExecutor {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        match self.action {
            StubAction::Backend(path, content) => {
                toolkit.write_file(path, content)?;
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
                    "changed_files": [path],
                    "tests": toolkit.recorded_evidence(),
                    "unresolved_risks": [],
                    "next_role_needs": [],
                    "outcome": "ready_for_integration"
                })))
            }
            StubAction::Frontend(path, content) => {
                toolkit.write_file(path, content)?;
                let out = toolkit.run_profile("frontend-unit", &[])?;
                assert_eq!(out.exit_code, 0);
                Ok(SpecialistProposal {
                    raw_handoff_json: json!({
                        "schema_version": 1,
                        "ticket_id": ticket.id,
                        "run_id": self.run_id,
                        "role": "front-end",
                        "base_sha": toolkit.base_sha(),
                        "head_sha": toolkit.base_sha(),
                        "artifact_ids": toolkit.recorded_artifacts(),
                        "changed_files": [path],
                        "tests": toolkit.recorded_evidence(),
                        "unresolved_risks": [],
                        "next_role_needs": [],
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
                        screenshots: vec![],
                    }),
                })
            }
            StubAction::SharedConflict(content) => {
                toolkit.write_file("server/shared.mjs", content)?;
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
                    "changed_files": ["server/shared.mjs"],
                    "tests": toolkit.recorded_evidence(),
                    "unresolved_risks": [],
                    "next_role_needs": [],
                    "outcome": "ready_for_integration"
                })))
            }
        }
    }
}

fn all_profiles() -> Vec<CommandProfile> {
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

fn setup_two_ticket_plan(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    repo_root: &Path,
    second_role: Role,
    second_glob: &str,
) -> (ProjectId, RunId, PlanRevision) {
    let proj = ProjectId::new("proj-int").unwrap();
    let plan_id = PlanId::new("plan-int").unwrap();
    let run_id = RunId::new("run-int-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Int Demo".into(),
            repo_path: repo_root.to_string_lossy().into_owned(),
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

    let digest = Sha256Digest::from_bytes(b"int-plan-v1");
    let t1 = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Backend change".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Implement backend extension".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::E2e,
            expected: "e2e passes".into(),
        }],
        deliverables: vec!["server/health-extra.mjs".into()],
        out_of_scope: vec![],
        status: TicketStatus::Draft,
    };
    let t2 = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-002").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Second change".into(),
        role: second_role,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Implement second extension".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new(second_glob).unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::E2e,
            expected: "e2e passes".into(),
        }],
        deliverables: vec!["web/panel.mjs".into()],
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
            title: "Integrated app".into(),
            motivation: "Verify E2E".into(),
            priority: Priority::P1,
            actors: vec!["user".into()],
            preconditions: vec![],
            expected_behavior: "Both changes work".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "Integrated SHA passes E2E".into(),
            verification_kind: VerificationKind::E2e,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![t1, t2],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };
    store_validated_draft_plan(store, policy, &draft).unwrap();
    let approved = approve_plan_revision(store, policy, &proj, &plan_id, 1, &digest).unwrap();
    (proj, run_id, approved)
}

#[tokio::test]
async fn integration_merges_branches_verifies_sha_leaves_primary_clean_and_creates_approved_draft_pr()
 {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-int-happy-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();

    let (proj, run_id, plan) =
        setup_two_ticket_plan(&store, &policy, fixture.path(), Role::FrontEnd, "web/**");
    let base_sha = mgr.head_sha().unwrap();

    let t1 = store
        .get_ticket(&proj, &TicketId::new("TKT-001").unwrap())
        .unwrap();
    let t2 = store
        .get_ticket(&proj, &TicketId::new("TKT-002").unwrap())
        .unwrap();

    let be_runner = BackendRunner::new(Arc::new(ConfigurableExecutor {
        action: StubAction::Backend("server/health-extra.mjs", "export const ok = true;\n"),
        run_id: run_id.clone(),
    }));
    let fe_runner = FrontendRunner::new(Arc::new(ConfigurableExecutor {
        action: StubAction::Frontend("web/panel.mjs", "export const ready = true;\n"),
        run_id: run_id.clone(),
    }));

    let ctx = SpecialistContext {
        store: &store,
        artifacts: &artifacts,
        policy: &policy,
        worktree_mgr: &mgr,
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        command_profiles: all_profiles(),
        project_id: &proj,
        run_id: &run_id,
        base_sha: &base_sha,
        attempt_no: 1,
        policy_revision: 0,
    };

    let o1 = be_runner.run(&ctx, &t1, &plan).unwrap();
    let o2 = fe_runner.run(&ctx, &t2, &plan).unwrap();

    let verif_runner = TrustedVerificationRunner::new(TrustedVerificationConfig {
        repo_root: fixture.path().to_path_buf(),
        state_root: state_dir.clone(),
        store: store.clone(),
        artifacts: artifacts.clone(),
        policy: policy.clone(),
        profiles: all_profiles(),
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

    let now = Utc::now();
    let approval = ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new("APR-DRAFT-PR").unwrap(),
        project_id: proj.clone(),
        actor: "operator".into(),
        operation_type: "create_draft_pr".into(),
        canonical_arg_digest: plan.digest.clone(),
        scope: "github:draft_pr".into(),
        plan_id: Some(plan.plan_id.clone()),
        plan_revision: Some(plan.revision),
        created_at: now,
        expires_at: now + Duration::hours(1),
        nonce: "nonce-draft-pr".into(),
        consumed_at: None,
    };
    store.save_approval(&approval).unwrap();

    let out = IntegrationCoordinator::integrate(
        IntegrationRequest {
            repo_root: fixture.path(),
            state_root: &state_dir,
            store: &store,
            artifacts: &artifacts,
            verification_runner: &verif_runner,
            plan: &plan,
            run_id: &run_id,
            base_sha: &base_sha,
            specialist_outcomes: &[o1, o2],
            verification_profiles: vec!["e2e-gate".into()],
        },
        DraftPrTarget::ApprovedGitHub {
            publisher: &publisher,
            approval: &approval,
            base_branch: "main".into(),
        },
    )
    .await
    .unwrap();

    match out {
        IntegrationOutcome::ReviewReady {
            package,
            package_artifact_id,
            verification,
        } => {
            assert!(verification.passed);
            assert_ne!(package.integration_sha, base_sha);
            assert_eq!(package.included_tickets.len(), 2);
            assert!(
                package
                    .changed_files
                    .contains(&"server/health-extra.mjs".to_string())
            );
            assert!(package.changed_files.contains(&"web/panel.mjs".to_string()));
            assert_eq!(package.draft_pr.as_ref().unwrap().number, 42);
            assert!(package.draft_pr.as_ref().unwrap().draft);
            assert!(store.get_artifact_ref(&proj, &package_artifact_id).is_ok());
        }
        other => panic!("expected ReviewReady, got {other:?}"),
    }

    // Primary checkout must remain untouched!
    assert_eq!(mgr.head_sha().unwrap(), base_sha);
    let st = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(fixture.path())
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&st.stdout).trim().is_empty());

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[tokio::test]
async fn integration_blocks_on_merge_conflict_without_touching_primary_checkout() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-int-conf-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();

    let (proj, run_id, plan) =
        setup_two_ticket_plan(&store, &policy, fixture.path(), Role::BackEnd, "server/**");
    let base_sha = mgr.head_sha().unwrap();

    let t1 = store
        .get_ticket(&proj, &TicketId::new("TKT-001").unwrap())
        .unwrap();
    let t2 = store
        .get_ticket(&proj, &TicketId::new("TKT-002").unwrap())
        .unwrap();

    let r1 = BackendRunner::new(Arc::new(ConfigurableExecutor {
        action: StubAction::SharedConflict("export const version = 1;\n"),
        run_id: run_id.clone(),
    }));
    let r2 = BackendRunner::new(Arc::new(ConfigurableExecutor {
        action: StubAction::SharedConflict("export const version = 2;\n"),
        run_id: run_id.clone(),
    }));

    let o1 = r1
        .run(
            &SpecialistContext {
                store: &store,
                artifacts: &artifacts,
                policy: &policy,
                worktree_mgr: &mgr,
                boundary: ExecutionBoundary::TestFixtureOnly(
                    FixtureSandboxBackend::new_for_tests_only(fixture.path()),
                ),
                command_profiles: all_profiles(),
                project_id: &proj,
                run_id: &run_id,
                base_sha: &base_sha,
                attempt_no: 1,
                policy_revision: 0,
            },
            &t1,
            &plan,
        )
        .unwrap();
    let o2 = r2
        .run(
            &SpecialistContext {
                store: &store,
                artifacts: &artifacts,
                policy: &policy,
                worktree_mgr: &mgr,
                boundary: ExecutionBoundary::TestFixtureOnly(
                    FixtureSandboxBackend::new_for_tests_only(fixture.path()),
                ),
                command_profiles: all_profiles(),
                project_id: &proj,
                run_id: &run_id,
                base_sha: &base_sha,
                attempt_no: 2,
                policy_revision: 0,
            },
            &t2,
            &plan,
        )
        .unwrap();

    let verif_runner = TrustedVerificationRunner::new(TrustedVerificationConfig {
        repo_root: fixture.path().to_path_buf(),
        state_root: state_dir.clone(),
        store: store.clone(),
        artifacts: artifacts.clone(),
        policy: policy.clone(),
        profiles: all_profiles(),
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        evidence_kind: EvidenceKind::Local,
        extra_env_allow: vec![],
        policy_revision: 0,
    });

    let out = IntegrationCoordinator::integrate::<MockDraftPrTransport>(
        IntegrationRequest {
            repo_root: fixture.path(),
            state_root: &state_dir,
            store: &store,
            artifacts: &artifacts,
            verification_runner: &verif_runner,
            plan: &plan,
            run_id: &run_id,
            base_sha: &base_sha,
            specialist_outcomes: &[o1, o2],
            verification_profiles: vec!["e2e-gate".into()],
        },
        DraftPrTarget::LocalPreviewOnly {
            base_branch: "main".into(),
        },
    )
    .await
    .unwrap();

    match out {
        IntegrationOutcome::ConflictBlocked {
            blocking_ticket_id,
            conflicting_files,
            ..
        } => {
            assert_eq!(blocking_ticket_id.as_str(), "TKT-002");
            assert!(conflicting_files.contains(&"server/shared.mjs".to_string()));
        }
        other => panic!("expected ConflictBlocked, got {other:?}"),
    }

    assert_eq!(mgr.head_sha().unwrap(), base_sha);
    let _ = std::fs::remove_dir_all(&state_dir);
}
