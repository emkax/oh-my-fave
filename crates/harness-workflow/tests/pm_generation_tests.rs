use std::fs;
use std::path::PathBuf;

use harness_core::{
    ActionKind, Capability, HarnessError, PlanId, PolicyDecision, PolicyEngine, PolicyRequest,
    ProjectId, Result, Role, RunId, SafePathPattern, SessionId, Sha256Digest,
};
use harness_policy::{DefaultPolicyEngine, Redactor};
use harness_workflow::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, DeterministicFixturePmGenerator, PmDraftGenerator,
    generate_validated_pm_payload, init_to_create_workspace, inspect_to_create,
    planned_pm_output_filenames, render_pm_artifacts,
};
use uuid::Uuid;

fn fixture_to_create() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("project")
        .join("to-create")
}

struct RepairingMockGenerator {
    inner: DeterministicFixturePmGenerator,
    fail_attempts: u32,
}

impl PmDraftGenerator for RepairingMockGenerator {
    fn generate_json(&mut self, attempt: u32, _previous_error: Option<&str>) -> Result<String> {
        if attempt < self.fail_attempts {
            return Ok(r#"{"bad":"missing fields"}"#.into());
        }
        self.inner.generate_json(attempt, None)
    }
}

#[test]
fn pm_generates_all_12_artifacts_handles_bounded_repair_and_blocks_source_writes() {
    let tmp = std::env::temp_dir().join(format!("harness-pm-gen-{}", Uuid::new_v4()));
    let tc = init_to_create_workspace(&tmp).unwrap();
    fs::copy(
        fixture_to_create().join("requests/brief.md"),
        tc.join("requests/brief.md"),
    )
    .unwrap();
    fs::copy(
        fixture_to_create().join("examples/prompt-injection.md"),
        tc.join("examples/prompt-injection.md"),
    )
    .unwrap();

    let proj = ProjectId::new("proj-pm").unwrap();
    let plan_id = PlanId::new("plan-demo").unwrap();
    let preview = inspect_to_create(
        &tmp,
        &plan_id,
        DEFAULT_MAX_INTAKE_FILE_BYTES,
        &Redactor::new(),
    )
    .unwrap();

    // Bounded repair: fails once, repairs on attempt 1 (within max 2).
    let mut repairing = RepairingMockGenerator {
        inner: DeterministicFixturePmGenerator {
            project_id: proj.clone(),
            plan_id: plan_id.clone(),
            preview: preview.clone(),
        },
        fail_attempts: 1,
    };
    let payload = generate_validated_pm_payload(&mut repairing, 2).unwrap();

    let policy = DefaultPolicyEngine::with_defaults().unwrap();
    let run_id = RunId::new("run-pm").unwrap();
    let sess_id = SessionId::new("sess-pm").unwrap();
    let rendered =
        render_pm_artifacts(&tmp, &policy, &preview, &payload, &run_id, &sess_id).unwrap();

    for expected_file in planned_pm_output_filenames() {
        assert!(
            rendered.output_dir.join(expected_file).is_file(),
            "missing generated PM file {expected_file}"
        );
    }
    assert_eq!(rendered.plan.tickets.len(), 3);
    assert!(!rendered.plan.assumptions.is_empty());

    // Exceeding max repair rounds (3 failures > max 2) fails closed.
    let mut always_bad = RepairingMockGenerator {
        inner: DeterministicFixturePmGenerator {
            project_id: proj.clone(),
            plan_id,
            preview,
        },
        fail_attempts: 5,
    };
    assert!(matches!(
        generate_validated_pm_payload(&mut always_bad, 2),
        Err(HarnessError::Validation(_))
    ));

    // PM cannot edit application source (server/tasks.mjs).
    let pm_edit_app = PolicyRequest {
        project_id: proj,
        run_id,
        session_id: sess_id,
        role: Role::ProjectManager,
        ticket_id: None,
        policy_revision: 1,
        required_capability: Capability::WriteBackendSource,
        action: ActionKind::WritePath {
            path: SafePathPattern::new("server/tasks.mjs").unwrap(),
        },
        arg_digest: Sha256Digest::from_bytes(b"server/tasks.mjs"),
        approval_id: None,
    };
    assert!(matches!(
        policy.evaluate(&pm_edit_app, None).unwrap(),
        PolicyDecision::Deny { .. }
    ));

    let _ = fs::remove_dir_all(&tmp);
}
