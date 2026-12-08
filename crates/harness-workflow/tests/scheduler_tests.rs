use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, HarnessError, PlanId, PlanRevision, PlanStatus, Priority,
    ProjectId, Requirement, RequirementId, Role, RunId, RunStatus, SafePathPattern, Sha256Digest,
    Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation, VerificationKind,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    DagScheduler, FrontendEvidence, GodModeCoordinator, GodModeDecision, GodModeProposal,
    RoleAgentExecutor, SpecialistProposal, SpecialistToolkit, UiStateChecklist,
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

struct ParallelBeExec;
struct ParallelFeExec;

impl RoleAgentExecutor for ParallelBeExec {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        toolkit.write_file("server/dag-be.mjs", "export const beReady = true;\n")?;
        let out = toolkit.run_profile("backend-unit", &[])?;
        assert_eq!(out.exit_code, 0);
        Ok(SpecialistProposal::with_handoff(json!({
            "schema_version": 1,
            "ticket_id": ticket.id,
            "run_id": "run-dag-1",
            "role": "back-end",
            "base_sha": toolkit.base_sha(),
            "head_sha": toolkit.base_sha(),
            "artifact_ids": toolkit.recorded_artifacts(),
            "changed_files": ["server/dag-be.mjs"],
            "tests": toolkit.recorded_evidence(),
            "unresolved_risks": [],
            "next_role_needs": [],
            "outcome": "ready_for_integration"
        })))
    }
}

impl RoleAgentExecutor for ParallelFeExec {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        _plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        _worktree_path: &Path,
    ) -> harness_core::Result<SpecialistProposal> {
        toolkit.write_file("web/dag-fe.mjs", "export const feReady = true;\n")?;
        let out = toolkit.run_profile("frontend-unit", &[])?;
        assert_eq!(out.exit_code, 0);
        Ok(SpecialistProposal {
            raw_handoff_json: json!({
                "schema_version": 1,
                "ticket_id": ticket.id,
                "run_id": "run-dag-1",
                "role": "front-end",
                "base_sha": toolkit.base_sha(),
                "head_sha": toolkit.base_sha(),
                "artifact_ids": toolkit.recorded_artifacts(),
                "changed_files": ["web/dag-fe.mjs"],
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
}

fn dag_profiles() -> Vec<CommandProfile> {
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
    ]
}

fn setup_dag_plan(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    repo_root: &Path,
) -> (ProjectId, RunId, PlanRevision) {
    let proj = ProjectId::new("proj-dag-sched").unwrap();
    let plan_id = PlanId::new("plan-dag-sched").unwrap();
    let run_id = RunId::new("run-dag-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "DAG Demo".into(),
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

    let digest = Sha256Digest::from_bytes(b"dag-plan-v1");
    let mk_tkt =
        |id: &str, role: Role, write_glob: &str, deps: Vec<&str>, contracts: Vec<&str>| Ticket {
            schema_version: 1,
            id: TicketId::new(id).unwrap(),
            plan_id: plan_id.clone(),
            revision: 1,
            title: format!("Ticket {id}"),
            role,
            priority: Priority::P1,
            requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
            description: format!("Implement {id}"),
            dependencies: deps
                .into_iter()
                .map(|d| TicketId::new(d).unwrap())
                .collect(),
            scope: TicketScope {
                write_paths: vec![SafePathPattern::new(write_glob).unwrap()],
                read_paths: vec![],
            },
            contract_refs: contracts.into_iter().map(String::from).collect(),
            verification: vec![VerificationExpectation {
                acceptance_id: AcceptanceId::new("AC-001").unwrap(),
                kind: VerificationKind::Unit,
                expected: "tests pass".into(),
            }],
            deliverables: vec![write_glob.into()],
            out_of_scope: vec![],
            status: TicketStatus::Draft,
        };

    // TKT-001: BE (server/**)
    // TKT-002: FE (web/**) - disjoint from BE, requires contracts/api.json
    // TKT-003: BE (server/**) - overlaps TKT-001 so deferred while TKT-001 runs, and depends on TKT-001
    // TKT-004: FE (web/**) - depends on TKT-003
    let draft = PlanRevision {
        schema_version: 1,
        plan_id: plan_id.clone(),
        project_id: proj.clone(),
        revision: 1,
        digest: digest.clone(),
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-001").unwrap(),
            title: "DAG flow".into(),
            motivation: "Parallelism & safety".into(),
            priority: Priority::P1,
            actors: vec!["operator".into()],
            preconditions: vec![],
            expected_behavior: "Disjoint run parallel, dependents wait".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "All unit suites pass".into(),
            verification_kind: VerificationKind::Unit,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets: vec![
            mk_tkt("TKT-001", Role::BackEnd, "server/**", vec![], vec![]),
            mk_tkt(
                "TKT-002",
                Role::FrontEnd,
                "web/**",
                vec![],
                vec!["contracts/api.json"],
            ),
            mk_tkt(
                "TKT-003",
                Role::BackEnd,
                "server/**",
                vec!["TKT-001"],
                vec![],
            ),
            mk_tkt("TKT-004", Role::FrontEnd, "web/**", vec!["TKT-003"], vec![]),
        ],
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    };
    store_validated_draft_plan(store, policy, &draft).unwrap();
    let approved = approve_plan_revision(store, policy, &proj, &plan_id, 1, &digest).unwrap();
    (proj, run_id, approved)
}

#[test]
fn scheduler_enforces_contracts_disjoint_parallelism_failure_propagation_and_god_mode_bounds() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-sched-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store.clone()).unwrap();

    let (proj, run_id, plan) = setup_dag_plan(&store, &policy, fixture.path());
    let god = GodModeCoordinator::new(&store, &policy, &proj, &run_id, 0);

    // 1. Before contracts/api.json exists, FE TKT-002 is waiting on contract; only TKT-001 is ready.
    let batch_no_contract =
        DagScheduler::select_ready_batch(&store, &plan, fixture.path(), 2).unwrap();
    assert_eq!(
        batch_no_contract.selected,
        vec![TicketId::new("TKT-001").unwrap()]
    );
    assert_eq!(
        batch_no_contract.waiting_on_contract,
        vec![TicketId::new("TKT-002").unwrap()]
    );

    // 2. Bounded God Mode denies recursive spawn, direct source edits, self-approval, QA bypass.
    assert!(matches!(
        god.evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::DispatchTicket {
                ticket_id: TicketId::new("TKT-001").unwrap(),
                target_role: Role::GodMode,
            }
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        god.evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::WriteProjectFile {
                relative_path: SafePathPattern::new("server/hijack.mjs").unwrap(),
            }
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        god.evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::SelfApprove {
                operation_type: "github_sync".into(),
            }
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        god.evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::BypassQaGate {
                ticket_id: TicketId::new("TKT-001").unwrap(),
            }
        ),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Commit agreed contract so BE (TKT-001) and FE (TKT-002) can execute in parallel!
    std::fs::create_dir_all(fixture.path().join("contracts")).unwrap();
    std::fs::write(fixture.path().join("contracts/api.json"), "{}").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "contracts/api.json"])
            .current_dir(fixture.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args([
                "-c",
                "user.name=Dev",
                "-c",
                "user.email=dev@harness.local",
                "commit",
                "-m",
                "contract"
            ])
            .current_dir(fixture.path())
            .status()
            .unwrap()
            .success()
    );
    let base_sha = mgr.head_sha().unwrap();

    // 3. Ready batch selects BOTH TKT-001 (BackEnd) and TKT-002 (FrontEnd) for parallel dispatch.
    let batch = match god
        .evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::SelectReadyBatch { max_concurrency: 2 },
        )
        .unwrap()
    {
        GodModeDecision::ReadyBatch(b) => b,
        other => panic!("expected ReadyBatch, got {other:?}"),
    };
    assert_eq!(
        batch.selected,
        vec![
            TicketId::new("TKT-001").unwrap(),
            TicketId::new("TKT-002").unwrap()
        ]
    );
    assert!(matches!(
        god.evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::DispatchTicket {
                ticket_id: TicketId::new("TKT-001").unwrap(),
                target_role: Role::BackEnd,
            }
        ),
        Ok(GodModeDecision::DispatchAuthorized { .. })
    ));

    let outcomes = DagScheduler::execute_batch_parallel(
        &store,
        &artifacts,
        &policy,
        &mgr,
        &ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
        &dag_profiles(),
        &plan,
        &run_id,
        &base_sha,
        1,
        0,
        &batch,
        Arc::new(ParallelBeExec),
        Arc::new(ParallelFeExec),
    )
    .unwrap();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].ticket.status, TicketStatus::ImplementationReady);
    assert_eq!(outcomes[1].ticket.status, TicketStatus::ImplementationReady);

    // 4. Duplicate dispatch of completed/running ticket rejected.
    assert!(matches!(
        god.evaluate_proposal(
            &plan,
            fixture.path(),
            GodModeProposal::DispatchTicket {
                ticket_id: TicketId::new("TKT-001").unwrap(),
                target_role: Role::BackEnd,
            }
        ),
        Err(HarnessError::StateConflict(_))
    ));

    // 5. Failed prerequisite blocks downstream dependents automatically!
    let t3 = store
        .get_ticket(&proj, &TicketId::new("TKT-003").unwrap())
        .unwrap();
    let t3 = store
        .transition_ticket_cas(&proj, &t3.id, t3.revision, TicketStatus::Queued)
        .unwrap();
    let t3 = store
        .transition_ticket_cas(&proj, &t3.id, t3.revision, TicketStatus::Running)
        .unwrap();
    store
        .transition_ticket_cas(&proj, &t3.id, t3.revision, TicketStatus::Failed)
        .unwrap();

    let after_fail = DagScheduler::select_ready_batch(&store, &plan, fixture.path(), 2).unwrap();
    assert_eq!(
        after_fail.blocked_by_dependency,
        vec![(
            TicketId::new("TKT-004").unwrap(),
            TicketId::new("TKT-003").unwrap()
        )]
    );
    assert_eq!(
        store
            .get_ticket(&proj, &TicketId::new("TKT-004").unwrap())
            .unwrap()
            .status,
        TicketStatus::Blocked
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}
