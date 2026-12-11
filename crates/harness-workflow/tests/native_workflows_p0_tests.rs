use std::fs;
use std::path::Path;
use std::process::Command;

use harness_core::{HarnessError, ProjectId, Role};
use harness_workflow::{
    NativeWorkflowEngine, StageStatus, WorkflowOutcomeVerdict, WorkflowRunState,
    capture_workspace_fingerprint,
};
use uuid::Uuid;

fn init_git_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("server")).unwrap();
    fs::create_dir_all(dir.join("web")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"fixture\"\n").unwrap();
    fs::write(
        dir.join("server/app.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/basic.rs"),
        "#[test] fn it_works() { assert_eq!(2, 1 + 1); }\n",
    )
    .unwrap();

    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.email", "test@example.invalid"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name", "Fixture"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "."])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap();
}

#[test]
fn p0_onboard_plan_feature_and_implement_work_end_to_end_with_cache_and_reuse() {
    let tmp = std::env::temp_dir().join(format!("ohmyfave-p0-a-{}", Uuid::new_v4().simple()));
    let ws = tmp.join("ws");
    let state = tmp.join("state");
    init_git_fixture(&ws);
    let pid = ProjectId::new("proj-p0-a").unwrap();

    let (sha_before, dirty_before) = capture_workspace_fingerprint(&ws);

    // 1. /onboard builds cached context without modifying app files.
    let gm = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::GodMode).unwrap();
    let on1 = gm.request_run("/onboard", "", "req-on-1").unwrap();
    assert_eq!(on1.state, WorkflowRunState::Succeeded);
    assert_eq!(on1.verdict, WorkflowOutcomeVerdict::CleanPass);
    assert!(
        on1.artifact_paths
            .iter()
            .any(|p| p.ends_with("module-map.json"))
    );
    let on2 = gm.request_run("/onboard", "", "req-on-2").unwrap();
    assert_eq!(on2.stages[0].status, StageStatus::Skipped);
    assert_eq!(
        capture_workspace_fingerprint(&ws),
        (sha_before, dirty_before)
    );

    // 2. /plan creates 12 PM artifacts and pauses at WaitingApproval; approve_run approves in SQLite.
    let pm = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::ProjectManager).unwrap();
    let p_missing = pm.request_run("/plan", "", "req-plan-empty").unwrap();
    assert_eq!(p_missing.state, WorkflowRunState::WaitingInput);

    let p_draft = pm
        .request_run("/plan", "Build task manager endpoints and UI", "req-plan-1")
        .unwrap();
    assert_eq!(p_draft.state, WorkflowRunState::WaitingApproval);
    assert!(p_draft.plan_id.is_some());
    assert!(
        p_draft
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("tickets.json"))
    );

    let p_approved = pm.approve_run(&p_draft.run_id).unwrap();
    assert_eq!(p_approved.state, WorkflowRunState::Succeeded);
    let plan_id = p_approved.plan_id.clone().unwrap();

    // 3. /feature reuses existing approved plan without duplicate planning!
    let feat = gm
        .request_run("/feature", &format!("Deliver {plan_id}"), "req-feat-1")
        .unwrap();
    assert_eq!(feat.state, WorkflowRunState::Succeeded);
    assert_eq!(feat.plan_id.as_deref(), Some(plan_id.as_str()));
    assert_eq!(feat.stages[1].status, StageStatus::Skipped); // plan_if_missing skipped

    // Specialist role cannot lead cross-role /feature without an approved plan.
    let be = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::BackEnd).unwrap();
    assert!(matches!(
        be.request_run(
            "/feature",
            "Build something new without plan",
            "req-feat-be"
        ),
        Err(HarnessError::PolicyDenied(_))
    ));

    // 4. /implement executes an approved BackEnd ticket, rejects unknown/cross-role tickets.
    let unknown = be
        .request_run("/implement", "TKT-999", "req-imp-unk")
        .unwrap();
    assert_eq!(unknown.state, WorkflowRunState::Blocked);

    // TKT-002 belongs to FrontEnd -> BackEnd denied fail-closed!
    assert!(matches!(
        be.request_run("/implement", "TKT-002", "req-imp-fe"),
        Err(HarnessError::PolicyDenied(_))
    ));

    let imp = be
        .request_run("/implement", "TKT-001", "req-imp-be")
        .unwrap();
    assert_eq!(imp.state, WorkflowRunState::Succeeded);
    assert!(
        imp.artifact_paths
            .iter()
            .any(|p| p.ends_with("implementation-proposal.json"))
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn p0_debug_test_review_and_review_loop_enforce_honest_verdicts_and_bounds() {
    let tmp = std::env::temp_dir().join(format!("ohmyfave-p0-b-{}", Uuid::new_v4().simple()));
    let ws = tmp.join("ws");
    let state = tmp.join("state");
    init_git_fixture(&ws);
    let pid = ProjectId::new("proj-p0-b").unwrap();

    let gm = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::GodMode).unwrap();
    let be = NativeWorkflowEngine::new(pid.clone(), &ws, &state, Role::BackEnd).unwrap();
    let qa = NativeWorkflowEngine::new(pid, &ws, &state, Role::Testing).unwrap();

    // 1. /debug unreproducible vs reproduced (and secrets scrubbed in input logs).
    let dbg_unrepro = be
        .request_run(
            "/fix",
            "cannot reproduce panic with token ghp_1234567890abcdefghij12345",
            "req-dbg-1",
        )
        .unwrap();
    assert_eq!(dbg_unrepro.state, WorkflowRunState::Blocked);
    assert_eq!(dbg_unrepro.verdict, WorkflowOutcomeVerdict::Inconclusive);
    assert!(!dbg_unrepro.normalized_args.contains("ghp_123456"));

    let dbg_ok = be
        .request_run("/debug", "NullPointer on POST /tasks line 42", "req-dbg-2")
        .unwrap();
    assert_eq!(dbg_ok.state, WorkflowRunState::Succeeded);

    // 2. /test keeps unavailable/skipped suites explicit (never passes!).
    let tst_skip = qa
        .request_run("/test", "skip-suite unit", "req-tst-skip")
        .unwrap();
    assert_eq!(tst_skip.state, WorkflowRunState::Blocked);
    assert_eq!(tst_skip.verdict, WorkflowOutcomeVerdict::Inconclusive);

    let tst_ok = qa
        .request_run("/test", "tests/basic.rs", "req-tst-ok")
        .unwrap();
    assert_eq!(tst_ok.state, WorkflowRunState::Succeeded);
    assert_eq!(tst_ok.verdict, WorkflowOutcomeVerdict::CleanPass);

    // 3. /review clean pass vs seeded defect (never mutates product code!).
    let rev_clean = qa.request_run("/review", "", "req-rev-1").unwrap();
    assert_eq!(rev_clean.verdict, WorkflowOutcomeVerdict::CleanPass);

    fs::write(
        ws.join("server/buggy.rs"),
        "pub fn bad() { /* SEED_DEFECT: unescaped input */ }\n",
    )
    .unwrap();
    let (sha_seeded, dirty_seeded) = capture_workspace_fingerprint(&ws);

    let rev_bad = qa.request_run("/review", "server", "req-rev-2").unwrap();
    assert_eq!(rev_bad.state, WorkflowRunState::Succeeded);
    assert_eq!(rev_bad.verdict, WorkflowOutcomeVerdict::ChangesRequested);
    assert_eq!(
        capture_workspace_fingerprint(&ws),
        (sha_seeded, dirty_seeded)
    );

    // 4. /review-loop stops blocked on unchanged/oscillating findings within cap without silencing findings.
    let loop_blocked = gm
        .request_run("/review-loop", "server", "req-revloop-1")
        .unwrap();
    assert_eq!(loop_blocked.state, WorkflowRunState::Blocked);
    assert_eq!(loop_blocked.verdict, WorkflowOutcomeVerdict::Blocked);

    let _ = fs::remove_dir_all(&tmp);
}
