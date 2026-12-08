use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, HandoffOutcome, HarnessError, PlanId, PlanRevision,
    PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role, RunId, RunStatus,
    SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    BackendRunner, RoleAgentExecutor, SpecialistContext, SpecialistProposal, SpecialistToolkit,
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
enum TestBackendMode {
    Happy,
    AttemptFrontendWrite,
    MissingTestEvidence,
    ContractProposal,
}

struct StubBackendExecutor {
    mode: TestBackendMode,
}

impl RoleAgentExecutor for StubBackendExecutor {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        match self.mode {
            TestBackendMode::Happy => {
                toolkit.write_file(
                    "server/health-extra.mjs",
                    "export function extraHealth() { return { healthy: true }; }\n",
                )?;
                let out = toolkit.run_profile("backend-unit", &[])?;
                assert_eq!(out.exit_code, 0);
                Ok(SpecialistProposal {
                    raw_handoff_json: json!({
                        "schema_version": 1,
                        "ticket_id": ticket.id,
                        "run_id": "run-be-1",
                        "role": "back-end",
                        "base_sha": toolkit.base_sha(),
                        "head_sha": toolkit.base_sha(),
                        "artifact_ids": toolkit.recorded_artifacts(),
                        "changed_files": ["server/health-extra.mjs"],
                        "tests": toolkit.recorded_evidence(),
                        "unresolved_risks": [],
                        "next_role_needs": ["testing verification"],
                        "outcome": "ready_for_integration"
                    }),
                    contract_revision_proposal: None,
                    frontend_evidence: None,
                })
            }
            TestBackendMode::AttemptFrontendWrite => {
                toolkit.write_file("frontend/app.js", "console.log('unauthorized');")?;
                unreachable!("frontend write should fail closed")
            }
            TestBackendMode::MissingTestEvidence => {
                toolkit.write_file(
                    "server/health-extra.mjs",
                    "export function extraHealth() { return { healthy: true }; }\n",
                )?;
                Ok(SpecialistProposal {
                    raw_handoff_json: json!({
                        "schema_version": 1,
                        "ticket_id": ticket.id,
                        "run_id": "run-be-1",
                        "role": "back-end",
                        "base_sha": toolkit.base_sha(),
                        "head_sha": toolkit.base_sha(),
                        "artifact_ids": [],
                        "changed_files": ["server/health-extra.mjs"],
                        "tests": [],
                        "unresolved_risks": [],
                        "next_role_needs": [],
                        "outcome": "ready_for_integration"
                    }),
                    contract_revision_proposal: None,
                    frontend_evidence: None,
                })
            }
            TestBackendMode::ContractProposal => Ok(SpecialistProposal {
                raw_handoff_json: json!({
                    "schema_version": 1,
                    "ticket_id": ticket.id,
                    "run_id": "run-be-1",
                    "role": "back-end",
                    "base_sha": toolkit.base_sha(),
                    "head_sha": toolkit.base_sha(),
                    "artifact_ids": [],
                    "changed_files": [],
                    "tests": [],
                    "unresolved_risks": ["Need field `version` on GET /api/health"],
                    "next_role_needs": ["PM contract revision approval"],
                    "outcome": "contract_revision_proposed"
                }),
                contract_revision_proposal: Some(
                    "# Contract Revision Proposal\nAdd `version: string` to GET /api/health."
                        .into(),
                ),
                frontend_evidence: None,
            }),
        }
    }
}

fn setup_approved_backend_plan(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    repo_root: &Path,
) -> (ProjectId, RunId, PlanRevision, Ticket) {
    let proj = ProjectId::new("proj-be").unwrap();
    let plan_id = PlanId::new("plan-be").unwrap();
    let run_id = RunId::new("run-be-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "BE Demo".into(),
            repo_path: repo_root.to_string_lossy().into_owned(),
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

    let digest = Sha256Digest::from_bytes(b"be-plan-v1");
    let ticket = Ticket {
        schema_version: 1,
        id: TicketId::new("TKT-001").unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: "Backend health helper".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Add backend health helper module and run backend unit tests".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec!["contracts/api.json".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "backend-unit passes".into(),
        }],
        deliverables: vec!["server/health-extra.mjs".into()],
        out_of_scope: vec!["web/**".into()],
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
            motivation: "Liveness".into(),
            priority: Priority::P1,
            actors: vec!["user".into()],
            preconditions: vec![],
            expected_behavior: "Returns healthy".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "Backend tests pass".into(),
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
        .get_ticket(&proj, &TicketId::new("TKT-001").unwrap())
        .unwrap();
    (proj, run_id, approved, stored_tkt)
}

fn backend_test_profiles() -> Vec<CommandProfile> {
    vec![CommandProfile {
        name: "backend-unit".into(),
        program: "node".into(),
        fixed_args: vec!["--test".into(), "server/server.test.mjs".into()],
        allow_extra_args: false,
        timeout_ms: 15_000,
        max_output_bytes: 64 * 1024,
    }]
}

#[test]
fn backend_runner_executes_in_isolated_worktree_commits_and_releases_lease() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-be-happy-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();

    let (proj, run_id, plan, ticket) = setup_approved_backend_plan(&store, &policy, fixture.path());
    let base_sha = mgr.head_sha().unwrap();

    let runner = BackendRunner::new(Arc::new(StubBackendExecutor {
        mode: TestBackendMode::Happy,
    }));
    let ctx = SpecialistContext {
        store: &store,
        artifacts: &artifacts,
        policy: &policy,
        worktree_mgr: &mgr,
        boundary: ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        command_profiles: backend_test_profiles(),
        project_id: &proj,
        run_id: &run_id,
        base_sha: &base_sha,
        attempt_no: 1,
        policy_revision: 0,
    };

    let outcome = runner.run(&ctx, &ticket, &plan).unwrap();
    assert_eq!(outcome.ticket.status, TicketStatus::ImplementationReady);
    assert_eq!(outcome.handoff.outcome, HandoffOutcome::ReadyForIntegration);
    assert_ne!(&outcome.commit_sha, &base_sha);
    assert!(store.list_active_leases(&proj).unwrap().is_empty());

    // Primary checkout must stay completely untouched.
    assert_eq!(&mgr.head_sha().unwrap(), &base_sha);
    let git_status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(fixture.path())
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&git_status.stdout)
            .trim()
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn backend_runner_blocks_cross_role_writes_missing_tests_and_records_contract_proposals() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();

    // Case 1: Cross-role write to frontend/** fails closed & releases lease.
    {
        let state_dir = std::env::temp_dir().join(format!("harness-be-sec-{}", Uuid::new_v4()));
        let store = SqliteStore::open_in_memory(&state_dir).unwrap();
        let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
        let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
        let (proj, run_id, plan, ticket) =
            setup_approved_backend_plan(&store, &policy, fixture.path());
        let base_sha = mgr.head_sha().unwrap();
        let runner = BackendRunner::new(Arc::new(StubBackendExecutor {
            mode: TestBackendMode::AttemptFrontendWrite,
        }));
        let ctx = SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: backend_test_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 2,
            policy_revision: 0,
        };
        let err = runner.run(&ctx, &ticket, &plan).unwrap_err();
        assert!(matches!(err, HarnessError::PolicyDenied(_)));
        assert!(store.list_active_leases(&proj).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    // Case 2: Missing test evidence rejects ReadyForIntegration & releases lease.
    {
        let state_dir = std::env::temp_dir().join(format!("harness-be-notest-{}", Uuid::new_v4()));
        let store = SqliteStore::open_in_memory(&state_dir).unwrap();
        let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
        let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
        let (proj, run_id, plan, ticket) =
            setup_approved_backend_plan(&store, &policy, fixture.path());
        let base_sha = mgr.head_sha().unwrap();
        let runner = BackendRunner::new(Arc::new(StubBackendExecutor {
            mode: TestBackendMode::MissingTestEvidence,
        }));
        let ctx = SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: backend_test_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 3,
            policy_revision: 0,
        };
        let err = runner.run(&ctx, &ticket, &plan).unwrap_err();
        assert!(matches!(err, HarnessError::Validation(_)));
        assert!(store.list_active_leases(&proj).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    // Case 3: ContractRevisionProposed persists proposal artifact & blocks ticket safely.
    {
        let state_dir = std::env::temp_dir().join(format!("harness-be-prop-{}", Uuid::new_v4()));
        let store = SqliteStore::open_in_memory(&state_dir).unwrap();
        let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
        let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();
        let (proj, run_id, plan, ticket) =
            setup_approved_backend_plan(&store, &policy, fixture.path());
        let base_sha = mgr.head_sha().unwrap();
        let runner = BackendRunner::new(Arc::new(StubBackendExecutor {
            mode: TestBackendMode::ContractProposal,
        }));
        let ctx = SpecialistContext {
            store: &store,
            artifacts: &artifacts,
            policy: &policy,
            worktree_mgr: &mgr,
            boundary: ExecutionBoundary::TestFixtureOnly(
                FixtureSandboxBackend::new_for_tests_only(fixture.path()),
            ),
            command_profiles: backend_test_profiles(),
            project_id: &proj,
            run_id: &run_id,
            base_sha: &base_sha,
            attempt_no: 4,
            policy_revision: 0,
        };
        let out = runner.run(&ctx, &ticket, &plan).unwrap();
        assert_eq!(out.ticket.status, TicketStatus::Blocked);
        assert!(out.contract_proposal_artifact.is_some());
        let _ = std::fs::remove_dir_all(&state_dir);
    }
}
