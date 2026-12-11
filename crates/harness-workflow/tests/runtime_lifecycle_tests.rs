use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::task::{Context, Poll, Waker};

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ArtifactStore, CURRENT_SCHEMA_VERSION, Capability,
    EvidenceKind, GitSha, HarnessError, PlanId, PlanRevision, PlanStatus, Priority, ProjectId,
    PutArtifactRequest, Requirement, RequirementId, Role, RunId, RunStatus, SafePathPattern,
    Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation,
    VerificationKind, VerificationResult,
};
use harness_policy::{DefaultPolicyEngine, PhaseProfile, RoleProfile, WorkflowPhase};
use harness_store::{LocalArtifactStore, ProjectRecord, RunRecord, SqliteStore};
use harness_workflow::{
    CompletionEvalInput, CompletionGate, CompletionProposal, CompletionVerdict, GateRepairTracker,
    GodModeCoordinator, GodModeDecision, GodModeProposal, StructuredRoleHandoff,
    approve_plan_revision, ensure_plan_executable, store_validated_draft_plan,
};
use uuid::Uuid;

fn block_ready<T>(mut fut: harness_core::BoxFuture<'_, T>) -> T {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match Future::poll(fut.as_mut(), &mut cx) {
        Poll::Ready(Ok(v)) => v,
        Poll::Ready(Err(e)) => panic!("unexpected future error: {e}"),
        Poll::Pending => panic!("unexpected pending future"),
    }
}

fn setup_store(tmp_root: &Path) -> (SqliteStore, LocalArtifactStore, ProjectId, RunId) {
    let store = SqliteStore::open(tmp_root).unwrap();
    let artifacts = LocalArtifactStore::new(store.clone()).unwrap();
    let proj = ProjectId::new("proj-rt-lifecycle").unwrap();
    let run_id = RunId::new("run-rt-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "Runtime Lifecycle Test".into(),
            repo_path: tmp_root.to_string_lossy().into_owned(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run_id.clone(),
            project_id: proj.clone(),
            plan_id: None,
            role: Role::GodMode,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();
    (store, artifacts, proj, run_id)
}

fn sample_ticket(id: &str, role: Role, write_glob: &str) -> Ticket {
    Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new(id).unwrap(),
        plan_id: PlanId::new("plan-rt-1").unwrap(),
        revision: 1,
        title: format!("{role} scoped task"),
        role,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: "Scoped runtime implementation".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new(write_glob).unwrap()],
            read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
        },
        contract_refs: vec!["contracts/api.json".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Unit,
            expected: "scoped test passes".into(),
        }],
        deliverables: vec!["implementation and test log".into()],
        out_of_scope: vec![],
        status: TicketStatus::Queued,
    }
}

fn sample_plan(proj: &ProjectId, rev: u32, tickets: Vec<Ticket>) -> PlanRevision {
    PlanRevision {
        schema_version: CURRENT_SCHEMA_VERSION,
        plan_id: PlanId::new("plan-rt-1").unwrap(),
        project_id: proj.clone(),
        revision: rev,
        digest: Sha256Digest::from_bytes(format!("plan-rev-{rev}").as_bytes()),
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-001").unwrap(),
            title: "Core requirement".into(),
            motivation: "Enforce contracts".into(),
            priority: Priority::P1,
            actors: vec!["developer".into()],
            preconditions: vec![],
            expected_behavior: "Passes scoped verification".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "Scoped verification passes on exact candidate SHA".into(),
            verification_kind: VerificationKind::Unit,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets,
        status: PlanStatus::Draft,
        created_at: Utc::now(),
    }
}

#[test]
fn rt009_all_eight_role_phase_profiles_enforce_strict_subsetting() {
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let phases = PhaseProfile::all_defaults().unwrap();

    for role in Role::ALL {
        assert!(
            phases.keys().any(|(r, _)| *r == role),
            "missing default PhaseProfile for {role}"
        );
    }

    // Attempted privilege escalation in PhaseProfile must fail closed.
    let mut bad = phases[&(Role::BackEnd, WorkflowPhase::Implement)].clone();
    bad.allowed_capabilities
        .insert(Capability::DeployProduction);
    assert!(matches!(
        bad.validate_against_role_profile(&profiles[&Role::BackEnd]),
        Err(HarnessError::PolicyDenied(_))
    ));
}

#[test]
fn rt010_completion_gate_rejects_prose_tampering_wrong_sha_and_bounds_repairs() {
    let tmp = std::env::temp_dir().join(format!("ohmyfave-gate-{}", Uuid::new_v4().simple()));
    let (_store, artifacts, proj, run_id) = setup_store(&tmp);
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let role_profile = &profiles[&Role::BackEnd];
    let phase_profile = PhaseProfile::defaults_for_role(Role::BackEnd, role_profile)
        .into_iter()
        .find(|p| p.phase == WorkflowPhase::Implement)
        .unwrap();

    let ticket = sample_ticket("TKT-101", Role::BackEnd, "server/**");
    let sha_v1 = GitSha::new("1111111").unwrap();
    let sha_v2 = GitSha::new("2222222").unwrap();

    let diff_art = block_ready(artifacts.put_bytes(PutArtifactRequest {
        project_id: &proj,
        owner_role: Role::BackEnd,
        run_id: &run_id,
        relative_path: "logs/be.diff",
        media_type: "text/plain",
        provenance: "test",
        bytes: b"+pub fn ok() -> bool { true }\n",
    }));
    let log_art = block_ready(artifacts.put_bytes(PutArtifactRequest {
        project_id: &proj,
        owner_role: Role::Testing,
        run_id: &run_id,
        relative_path: "logs/test.log",
        media_type: "text/plain",
        provenance: "test",
        bytes: b"test result: ok",
    }));

    let mut tracker = GateRepairTracker::new();

    // 1. Prose-only stop -> Incomplete.
    let prose_only = CompletionProposal {
        ticket_id: ticket.id.clone(),
        ticket_revision: 1,
        role: Role::BackEnd,
        candidate_sha: sha_v1.clone(),
        changed_paths: vec![],
        artifact_hashes: BTreeMap::new(),
        claimed_acceptance_ids: vec![],
        summary: "Done! Everything looks great.".into(),
    };
    let verdict = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &prose_only,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: &[],
            expected_candidate_sha: &sha_v1,
        },
        &mut tracker,
    );
    assert!(matches!(verdict, CompletionVerdict::Incomplete { .. }));

    // 2. Scope escape -> Rejected.
    let mut valid_hashes = BTreeMap::new();
    valid_hashes.insert(diff_art.id.clone(), diff_art.sha256.clone());

    let cross_scope = CompletionProposal {
        ticket_id: ticket.id.clone(),
        ticket_revision: 1,
        role: Role::BackEnd,
        candidate_sha: sha_v1.clone(),
        changed_paths: vec![SafePathPattern::new("web/app.tsx").unwrap()],
        artifact_hashes: valid_hashes.clone(),
        claimed_acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        summary: "Edited frontend".into(),
    };
    let verdict = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &cross_scope,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: &[],
            expected_candidate_sha: &sha_v1,
        },
        &mut tracker,
    );
    assert!(matches!(verdict, CompletionVerdict::Rejected { .. }));

    // 3. Tampered artifact hash -> Rejected.
    let mut tampered_hashes = BTreeMap::new();
    tampered_hashes.insert(diff_art.id.clone(), Sha256Digest::from_bytes(b"forged"));
    let tampered = CompletionProposal {
        ticket_id: ticket.id.clone(),
        ticket_revision: 1,
        role: Role::BackEnd,
        candidate_sha: sha_v1.clone(),
        changed_paths: vec![SafePathPattern::new("server/lib.rs").unwrap()],
        artifact_hashes: tampered_hashes,
        claimed_acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        summary: "Implemented".into(),
    };
    let verdict = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &tampered,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: &[],
            expected_candidate_sha: &sha_v1,
        },
        &mut tracker,
    );
    assert!(matches!(verdict, CompletionVerdict::Rejected { .. }));

    // 4. Passing verification for old SHA v1 cannot pass gate evaluated on candidate SHA v2.
    let old_sha_pass = VerificationResult {
        schema_version: CURRENT_SCHEMA_VERSION,
        ticket_id: ticket.id.clone(),
        run_id: run_id.clone(),
        git_sha: sha_v1.clone(),
        profile: phase_profile.verification_profile.clone().unwrap(),
        exit_code: 0,
        log_artifact_id: log_art.id.clone(),
        passed: true,
        evidence_kind: EvidenceKind::Local,
        invalidated_by_sha: None,
        defects: vec![],
        recorded_at: Utc::now(),
    };
    let proposal_v2 = CompletionProposal {
        ticket_id: ticket.id.clone(),
        ticket_revision: 1,
        role: Role::BackEnd,
        candidate_sha: sha_v2.clone(),
        changed_paths: vec![SafePathPattern::new("server/lib.rs").unwrap()],
        artifact_hashes: valid_hashes,
        claimed_acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        summary: "Implemented v2".into(),
    };
    let stale_verdict = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &proposal_v2,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: std::slice::from_ref(&old_sha_pass),
            expected_candidate_sha: &sha_v2,
        },
        &mut tracker,
    );
    assert!(matches!(stale_verdict, CompletionVerdict::Rejected { .. }));

    // 5. Failing verification on sha_v2 triggers NeedsRepair until budget is exhausted, then Rejected;
    // passing verification on sha_v2 within budget triggers Accepted.
    let failing_v2 = VerificationResult {
        git_sha: sha_v2.clone(),
        exit_code: 1,
        passed: false,
        ..old_sha_pass.clone()
    };
    let repair1 = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &proposal_v2,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: std::slice::from_ref(&failing_v2),
            expected_candidate_sha: &sha_v2,
        },
        &mut tracker,
    );
    assert!(matches!(
        repair1,
        CompletionVerdict::NeedsRepair {
            iteration: 1,
            max_iterations: 2,
            ..
        }
    ));

    let passing_v2 = VerificationResult {
        git_sha: sha_v2.clone(),
        exit_code: 0,
        passed: true,
        ..old_sha_pass
    };
    let accepted = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &proposal_v2,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: &[passing_v2],
            expected_candidate_sha: &sha_v2,
        },
        &mut tracker,
    );
    assert!(matches!(accepted, CompletionVerdict::Accepted { .. }));

    // Exhausting max_repair_iterations (> 2) yields Rejected.
    let _ = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &proposal_v2,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: std::slice::from_ref(&failing_v2),
            expected_candidate_sha: &sha_v2,
        },
        &mut tracker,
    );
    let exhausted = CompletionGate::evaluate(
        CompletionEvalInput {
            project_id: &proj,
            ticket: &ticket,
            proposal: &proposal_v2,
            phase_profile: &phase_profile,
            role_profile,
            artifacts: &artifacts,
            recorded_verifications: &[failing_v2],
            expected_candidate_sha: &sha_v2,
        },
        &mut tracker,
    );
    assert!(matches!(exhausted, CompletionVerdict::Rejected { .. }));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rt011_012_013_pm_revisions_parallel_handoff_drift_and_god_mode_boundaries() {
    let tmp = std::env::temp_dir().join(format!("ohmyfave-multi-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(tmp.join("contracts")).unwrap();
    std::fs::write(tmp.join("contracts/api.json"), b"{}").unwrap();
    let (store, artifacts, proj, run_id) = setup_store(&tmp);
    let policy = DefaultPolicyEngine::with_defaults().unwrap();

    // Parallel disjoint BE + FE tickets.
    let t_be = sample_ticket("TKT-201", Role::BackEnd, "server/**");
    let t_fe = sample_ticket("TKT-202", Role::FrontEnd, "web/**");

    // RT-011: Approve rev 1, leave rev 2 draft -> rev 2 must fail execution check.
    let plan_rev1 = sample_plan(&proj, 1, vec![t_be.clone(), t_fe.clone()]);
    store_validated_draft_plan(&store, &policy, &plan_rev1).unwrap();
    approve_plan_revision(
        &store,
        &policy,
        &proj,
        &plan_rev1.plan_id,
        1,
        &plan_rev1.digest,
    )
    .unwrap();

    let plan_rev2 = sample_plan(&proj, 2, vec![t_be.clone(), t_fe]);
    store_validated_draft_plan(&store, &policy, &plan_rev2).unwrap();
    assert!(ensure_plan_executable(&store, &proj, &plan_rev2.plan_id, 2).is_err());

    let approved_rev1 = store
        .get_plan_revision(&proj, &plan_rev1.plan_id, 1)
        .unwrap();
    ensure_plan_executable(&store, &proj, &approved_rev1.plan_id, 1).unwrap();

    // RT-012: StructuredRoleHandoff rejects contract drift between parallel BE and FE.
    let contract_v1 = Sha256Digest::from_bytes(b"openapi v1");
    let contract_v2 = Sha256Digest::from_bytes(b"openapi v2");
    let base_sha = GitSha::new("abcdef1").unwrap();
    let art = block_ready(artifacts.put_bytes(PutArtifactRequest {
        project_id: &proj,
        owner_role: Role::BackEnd,
        run_id: &run_id,
        relative_path: "logs/handoff.json",
        media_type: "application/json",
        provenance: "be",
        bytes: b"{\"ok\":true}",
    }));

    let handoff = StructuredRoleHandoff {
        from_role: Role::BackEnd,
        to_role: Role::FrontEnd,
        ticket_id: t_be.id.clone(),
        ticket_revision: 1,
        base_sha: base_sha.clone(),
        contract_digest: contract_v1.clone(),
        changed_paths: vec![SafePathPattern::new("server/api.rs").unwrap()],
        produced_artifacts: vec![art.id],
        summary: "API endpoint ready".into(),
    };
    handoff
        .validate_freshness(1, &contract_v1, &base_sha)
        .unwrap();
    assert!(matches!(
        handoff.validate_freshness(1, &contract_v2, &base_sha),
        Err(HarnessError::StateConflict(_))
    ));

    // RT-013: GodModeCoordinator selects deterministic batch and refuses bypasses.
    let gm = GodModeCoordinator::new(&store, &policy, &proj, &run_id, 1);
    let ready = gm
        .evaluate_proposal(
            &approved_rev1,
            &tmp,
            GodModeProposal::SelectReadyBatch { max_concurrency: 2 },
        )
        .unwrap();
    match ready {
        GodModeDecision::ReadyBatch(batch) => assert_eq!(batch.selected.len(), 2),
        other => panic!("expected ReadyBatch, got {other:?}"),
    }

    assert!(matches!(
        gm.evaluate_proposal(
            &approved_rev1,
            &tmp,
            GodModeProposal::BypassQaGate {
                ticket_id: t_be.id.clone()
            }
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        gm.evaluate_proposal(
            &approved_rev1,
            &tmp,
            GodModeProposal::WriteProjectFile {
                relative_path: SafePathPattern::new("src/main.rs").unwrap()
            }
        ),
        Err(HarnessError::PolicyDenied(_))
    ));

    let _ = std::fs::remove_dir_all(&tmp);
}
