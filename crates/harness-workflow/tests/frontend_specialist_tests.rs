use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ArtifactId, HandoffOutcome, HarnessError, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role, RunId,
    RunStatus, SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    FrontendEvidence, FrontendRunner, RoleAgentExecutor, ScreenshotEvidenceClaim,
    SpecialistContext, SpecialistProposal, SpecialistToolkit, UiStateChecklist,
    approve_plan_revision, store_validated_draft_plan,
};
use harness_workspace::{
    CommandProfile, ExecutionBoundary, FixtureSandboxBackend, TempGitFixture, WorktreeManager,
};
use serde_json::json;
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

#[derive(Clone, Copy)]
enum TestFrontendMode {
    HappyWithScreenshot,
    AttemptBackendWrite,
    FakeScreenshotClaim,
}

struct StubFrontendExecutor {
    mode: TestFrontendMode,
}

impl RoleAgentExecutor for StubFrontendExecutor {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        match self.mode {
            TestFrontendMode::HappyWithScreenshot => {
                let contract = toolkit.read_file("contracts/api.json")?;
                assert!(contract.contains("/api/health"));
                toolkit.write_file(
                    "web/panel.mjs",
                    "export function renderPanelState(state) { return state; }\n",
                )?;
                let out = toolkit.run_profile("frontend-unit", &[])?;
                assert_eq!(out.exit_code, 0);
                let shot = toolkit
                    .store_screenshot_evidence("screenshots/panel.png", b"PNG-FIXTURE-BYTES")?;
                Ok(SpecialistProposal {
                    raw_handoff_json: json!({
                        "schema_version": 1,
                        "ticket_id": ticket.id,
                        "run_id": "run-fe-1",
                        "role": "front-end",
                        "base_sha": toolkit.base_sha(),
                        "head_sha": toolkit.base_sha(),
                        "artifact_ids": toolkit.recorded_artifacts(),
                        "changed_files": ["web/panel.mjs"],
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
            TestFrontendMode::AttemptBackendWrite => {
                toolkit.write_file("server/hijack.mjs", "export const x = 1;")?;
                unreachable!("backend write from frontend role must fail closed")
            }
            TestFrontendMode::FakeScreenshotClaim => {
                toolkit.write_file(
                    "web/panel.mjs",
                    "export function renderPanelState(state) { return state; }\n",
                )?;
                let out = toolkit.run_profile("frontend-unit", &[])?;
                assert_eq!(out.exit_code, 0);
                let bogus_id = ArtifactId::new("art-does-not-exist").unwrap();
                let mut arts = toolkit.recorded_artifacts().to_vec();
                arts.push(bogus_id.clone());
                Ok(SpecialistProposal {
                    raw_handoff_json: json!({
                        "schema_version": 1,
                        "ticket_id": ticket.id,
                        "run_id": "run-fe-1",
                        "role": "front-end",
                        "base_sha": toolkit.base_sha(),
                        "head_sha": toolkit.base_sha(),
                        "artifact_ids": arts,
                        "changed_files": ["web/panel.mjs"],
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
                        screenshots: vec![ScreenshotEvidenceClaim {
                            artifact_id: bogus_id,
                            expected_sha256: Sha256Digest::from_bytes(b"fabricated"),
                        }],
                    }),
                })
            }
        }
    }
}

fn frontend_profiles() -> Vec<CommandProfile> {
    vec![CommandProfile {
        name: "frontend-unit".into(),
        program: "node".into(),
        fixed_args: vec!["--test".into(), "web/app.test.mjs".into()],
        allow_extra_args: false,
        timeout_ms: 15_000,
        max_output_bytes: 64 * 1024,
    }]
}

fn setup_frontend_plan(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    repo_root: &Path,
    contract_ref: &str,
) -> (ProjectId, RunId, PlanRevision, Ticket) {
    let proj = ProjectId::new("proj-fe").unwrap();
    let plan_id = PlanId::new("plan-fe").unwrap();
    let run_id = RunId::new("run-fe-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "FE Demo".into(),
            repo_path: repo_root.to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run_id.clone(),
            project_id: proj.clone(),
            plan_id: Some(plan_id.clone()),
            role: Role::FrontEnd,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    let digest = Sha256Digest::from_bytes(b"fe-plan-v1");
    let ticket = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-002").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Frontend panel UI".into(),
        role: Role::FrontEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-002").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-002").unwrap()],
        description: "Render status panel covering loading/empty/error/success states".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("web/**").unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec![contract_ref.into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-002").unwrap(),
            kind: VerificationKind::Unit,
            expected: "frontend-unit passes".into(),
        }],
        deliverables: vec!["web/panel.mjs".into()],
        out_of_scope: vec!["server/**".into()],
        status: TicketStatus::Draft,
    };

    let draft = PlanRevision {
        schema_version: 1,
        plan_id: plan_id.clone(),
        project_id: proj.clone(),
        revision: 1,
        digest: digest.clone(),
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-002").unwrap(),
            title: "Frontend UI".into(),
            motivation: "Display status".into(),
            priority: Priority::P1,
            actors: vec!["user".into()],
            preconditions: vec![],
            expected_behavior: "Shows all states".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-002").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-002").unwrap(),
            requirement_id: RequirementId::new("REQ-002").unwrap(),
            description: "Frontend unit tests pass".into(),
            verification_kind: VerificationKind::Unit,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![ticket],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };

    store_validated_draft_plan(store, policy, &draft).unwrap();
    let approved = approve_plan_revision(store, policy, &proj, &plan_id, 1, &digest).unwrap();
    let stored_tkt = store
        .get_ticket(&proj, &TicketId::new("TKT-002").unwrap())
        .unwrap();
    (proj, run_id, approved, stored_tkt)
}

fn commit_contract_in_fixture(fixture_path: &Path) {
    let contracts = fixture_path.join("contracts");
    std::fs::create_dir_all(&contracts).unwrap();
    std::fs::write(
        contracts.join("api.json"),
        r#"{"endpoints":[{"method":"GET","path":"/api/health"}]}"#,
    )
    .unwrap();
    let status = Command::new("git")
        .args(["add", "contracts/api.json"])
        .current_dir(fixture_path)
        .status()
        .unwrap();
    assert!(status.success());
    let commit = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@harness.local",
            "commit",
            "-m",
            "add agreed api contract",
        ])
        .current_dir(fixture_path)
        .status()
        .unwrap();
    assert!(commit.success());
}

#[test]
fn frontend_runner_verifies_contract_ui_states_and_real_screenshot_digest() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    commit_contract_in_fixture(fixture.path());

    let state_dir = std::env::temp_dir().join(format!("harness-fe-happy-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();

    let (proj, run_id, plan, ticket) =
        setup_frontend_plan(&store, &policy, fixture.path(), "contracts/api.json");
    let base_sha = mgr.head_sha().unwrap();

    let runner = FrontendRunner::new(Arc::new(StubFrontendExecutor {
        mode: TestFrontendMode::HappyWithScreenshot,
    }));
    let ctx = SpecialistContext {
        store: &store,
        artifacts: &artifacts,
        policy: &policy,
        worktree_mgr: &mgr,
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        command_profiles: frontend_profiles(),
        project_id: &proj,
        run_id: &run_id,
        base_sha: &base_sha,
        attempt_no: 1,
        policy_revision: 0,
    };

    let out = runner.run(&ctx, &ticket, &plan).unwrap();
    assert_eq!(out.ticket.status, TicketStatus::ImplementationReady);
    assert_eq!(out.handoff.outcome, HandoffOutcome::ReadyForIntegration);
    assert!(store.list_active_leases(&proj).unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn frontend_runner_blocks_missing_contract_denies_backend_write_and_rejects_fake_screenshot() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    commit_contract_in_fixture(fixture.path());
    let policy = DefaultPolicyEngine::with_defaults().unwrap();

    // Case 1: Missing contract file blocks before edits.
    {
        let state_dir =
            std::env::temp_dir().join(format!("harness-fe-nocontract-{}", Uuid::new_v4()));
        let store = SqliteStore::open_in_memory(&state_dir).unwrap();
        let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
        let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
        let (proj, run_id, plan, ticket) = setup_frontend_plan(
            &store,
            &policy,
            fixture.path(),
            "contracts/missing-spec.json",
        );
        let base_sha = mgr.head_sha().unwrap();
        let runner = FrontendRunner::new(Arc::new(StubFrontendExecutor {
            mode: TestFrontendMode::HappyWithScreenshot,
        }));
        let ctx = SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: frontend_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 2,
            policy_revision: 0,
        };
        let err = runner.run(&ctx, &ticket, &plan).unwrap_err();
        assert!(matches!(err, HarnessError::StateConflict(_)));
        assert_eq!(
            store.get_ticket(&proj, &ticket.id).unwrap().status,
            TicketStatus::Blocked
        );
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    // Case 2: Attempt backend write fails closed.
    {
        let state_dir = std::env::temp_dir().join(format!("harness-fe-sec-{}", Uuid::new_v4()));
        let store = SqliteStore::open_in_memory(&state_dir).unwrap();
        let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
        let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
        let (proj, run_id, plan, ticket) =
            setup_frontend_plan(&store, &policy, fixture.path(), "contracts/api.json");
        let base_sha = mgr.head_sha().unwrap();
        let runner = FrontendRunner::new(Arc::new(StubFrontendExecutor {
            mode: TestFrontendMode::AttemptBackendWrite,
        }));
        let ctx = SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: frontend_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 3,
            policy_revision: 0,
        };
        let err = runner.run(&ctx, &ticket, &plan).unwrap_err();
        assert!(matches!(err, HarnessError::PolicyDenied(_)));
        assert!(store.list_active_leases(&proj).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    // Case 3: Fabricated screenshot claim is rejected.
    {
        let state_dir = std::env::temp_dir().join(format!("harness-fe-fake-{}", Uuid::new_v4()));
        let store = SqliteStore::open_in_memory(&state_dir).unwrap();
        let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
        let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
        let (proj, run_id, plan, ticket) =
            setup_frontend_plan(&store, &policy, fixture.path(), "contracts/api.json");
        let base_sha = mgr.head_sha().unwrap();
        let runner = FrontendRunner::new(Arc::new(StubFrontendExecutor {
            mode: TestFrontendMode::FakeScreenshotClaim,
        }));
        let ctx = SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: frontend_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 4,
            policy_revision: 0,
        };
        let err = runner.run(&ctx, &ticket, &plan).unwrap_err();
        assert!(matches!(err, HarnessError::NotFound(_)));
        assert!(store.list_active_leases(&proj).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&state_dir);
    }
}
