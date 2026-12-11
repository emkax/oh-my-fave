use std::fs;
use std::path::Path;
use std::process::Command;

use chrono::Utc;
use harness_core::{ArtifactId, EvidenceKind, GitSha, ProjectId, Role, RunId, VerificationResult};
use harness_store::SqliteStore;
use harness_workflow::{
    NativeWorkflowEngine, WorkflowOutcomeVerdict, WorkflowRunState, capture_workspace_fingerprint,
};
use uuid::Uuid;

fn init_git_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("server")).unwrap();
    fs::create_dir_all(dir.join("docs")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.3.2\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("server/app.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    fs::write(dir.join("docs/README.md"), "# Fixture Docs\n").unwrap();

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
        .args(["commit", "-q", "-m", "initial fixture"])
        .status()
        .unwrap();
}

#[test]
fn p1_optimize_and_refactor_enforce_metrics_caps_guards_and_contracts() {
    let base = std::env::temp_dir().join(format!("wf-p1-opt-{}", Uuid::new_v4().simple()));
    let ws = base.join("repo");
    let state = base.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);

    let engine = NativeWorkflowEngine::new(
        ProjectId::new("proj-p1").unwrap(),
        &ws,
        &state,
        Role::BackEnd,
    )
    .unwrap();

    // 1. /optimize without explicit metric must block honestly
    let no_metric = engine
        .request_run("optimize", "speed up parser", "req-opt-nom")
        .unwrap();
    assert_eq!(no_metric.state, WorkflowRunState::Blocked);

    // 2. /optimize simulated regression & guard break must reject candidate
    let worse = engine
        .request_run(
            "optimize",
            "fast path metric:latency_ms simulate-regression",
            "req-opt-worse",
        )
        .unwrap();
    assert_eq!(worse.state, WorkflowRunState::Blocked);

    let guard_break = engine
        .request_run(
            "optimize",
            "fast path metric:latency_ms simulate-guard-break",
            "req-opt-guard",
        )
        .unwrap();
    assert_eq!(guard_break.state, WorkflowRunState::Blocked);

    // 3. /optimize valid improvement keeps improved metric within bounded cap=5
    let opt_ok = engine
        .request_run(
            "optimize",
            "reduce parser allocations metric:latency_ms",
            "req-opt-ok",
        )
        .unwrap();
    assert_eq!(opt_ok.state, WorkflowRunState::Succeeded);
    assert_eq!(opt_ok.verdict, WorkflowOutcomeVerdict::CleanPass);
    assert!(
        opt_ok
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("experiments.jsonl"))
    );
    assert!(
        opt_ok
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("OPTIMIZE-REPORT.md"))
    );

    // 4. /refactor preserves behavior normally, blocks breaking public contract changes
    let ref_ok = engine
        .request_run("refactor", "extract helper in server/app.rs", "req-ref-ok")
        .unwrap();
    assert_eq!(ref_ok.state, WorkflowRunState::Succeeded);
    assert!(
        ref_ok
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("REFACTOR-PLAN.md"))
    );
    assert!(
        ref_ok
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("behavior-preservation.json"))
    );

    let ref_break = engine
        .request_run(
            "refactor",
            "breaking change remove-public-api add()",
            "req-ref-break",
        )
        .unwrap();
    assert_eq!(ref_break.state, WorkflowRunState::Blocked);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn p1_audit_design_document_sync_and_release_work_end_to_end() {
    let base = std::env::temp_dir().join(format!("wf-p1-ops-{}", Uuid::new_v4().simple()));
    let ws = base.join("repo");
    let state = base.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);

    // Seed an audit/review finding inside server/app.rs and commit so git HEAD is clean.
    fs::write(
        ws.join("server/app.rs"),
        "pub fn risky() -> i32 { /* TODO(blocker) unsafe path */ 1 }\n",
    )
    .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(&ws)
        .args(["commit", "-am", "seed unwrap finding"])
        .status()
        .unwrap();

    let fp_before = capture_workspace_fingerprint(&ws);

    let god_engine = NativeWorkflowEngine::new(
        ProjectId::new("proj-p1").unwrap(),
        &ws,
        &state,
        Role::GodMode,
    )
    .unwrap();

    // 1. /audit strictly read-only and catches finding
    let audit = god_engine
        .request_run("audit", "server", "req-audit-1")
        .unwrap();
    assert_eq!(audit.state, WorkflowRunState::Succeeded);
    assert_eq!(audit.verdict, WorkflowOutcomeVerdict::Blocked);
    assert_eq!(capture_workspace_fingerprint(&ws), fp_before);
    assert!(
        audit
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("AUDIT-FINDINGS.json"))
    );
    assert!(audit.artifact_paths.iter().any(|p| p.ends_with("AUDIT.md")));

    // 2. /design strictly read-only and produces unapproved draft ADR
    let design = god_engine
        .request_run("design", "event bus backpressure", "req-design-1")
        .unwrap();
    assert_eq!(design.state, WorkflowRunState::Succeeded);
    assert_eq!(capture_workspace_fingerprint(&ws), fp_before);
    let contract_path = design
        .artifact_paths
        .iter()
        .find(|p| p.ends_with("draft-contract.json"))
        .unwrap();
    let contract_val: serde_json::Value =
        serde_json::from_slice(&fs::read(contract_path).unwrap()).unwrap();
    assert_eq!(contract_val["approved_plan"], false);

    // 3. /document leaves source code unchanged
    let doc = god_engine
        .request_run("document", "workflow catalog docs", "req-doc-1")
        .unwrap();
    assert_eq!(doc.state, WorkflowRunState::Succeeded);
    assert_eq!(capture_workspace_fingerprint(&ws), fp_before);
    assert!(
        doc.artifact_paths
            .iter()
            .any(|p| p.ends_with("DOC-VALIDATION.md"))
    );

    // 4. Create & approve plan via /plan + approve_run so /sync-project has approved tickets
    let pm_engine = NativeWorkflowEngine::new(
        ProjectId::new("proj-p1").unwrap(),
        &ws,
        &state,
        Role::ProjectManager,
    )
    .unwrap();
    let planned = pm_engine
        .request_run("plan", "sync pipeline", "req-plan-for-sync")
        .unwrap();
    assert_eq!(planned.state, WorkflowRunState::WaitingApproval);
    let plan_done = pm_engine.approve_run(&planned.run_id).unwrap();
    assert_eq!(plan_done.state, WorkflowRunState::Succeeded);
    let plan_id = plan_done.plan_id.clone().unwrap();

    // 5. /sync-project pauses at approval with SYNC-PREVIEW.json, then syncs idempotently
    let sync1 = pm_engine
        .request_run("sync-project", &plan_id, "req-sync-1")
        .unwrap();
    assert_eq!(sync1.state, WorkflowRunState::WaitingApproval);
    assert!(
        sync1
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("SYNC-PREVIEW.json"))
    );
    let sync1_done = pm_engine.approve_run(&sync1.run_id).unwrap();
    assert_eq!(sync1_done.state, WorkflowRunState::Succeeded);
    let sync1_report_path = sync1_done
        .artifact_paths
        .iter()
        .find(|p| p.ends_with("SYNC-REPORT.json"))
        .unwrap();
    let sync1_report: serde_json::Value =
        serde_json::from_slice(&fs::read(sync1_report_path).unwrap()).unwrap();
    assert!(sync1_report["created_now"].as_u64().unwrap() > 0);
    let total_mapped = sync1_report["total_mapped_tickets"].as_u64().unwrap();

    // Second /sync-project must be idempotent (0 new creations, all reused)
    let sync2 = pm_engine
        .request_run("sync-project", &plan_id, "req-sync-2")
        .unwrap();
    let sync2_done = pm_engine.approve_run(&sync2.run_id).unwrap();
    let sync2_report_path = sync2_done
        .artifact_paths
        .iter()
        .find(|p| p.ends_with("SYNC-REPORT.json"))
        .unwrap();
    let sync2_report: serde_json::Value =
        serde_json::from_slice(&fs::read(sync2_report_path).unwrap()).unwrap();
    assert_eq!(sync2_report["created_now"], 0);
    assert_eq!(sync2_report["skipped_idempotent"], total_mapped);

    // 6. /release (/ship) blocks when findings exist or QA missing, succeeds when clean + verified QA gate
    let ship_blocked = god_engine
        .request_run("ship", "v0.3.2", "req-ship-blocked")
        .unwrap();
    assert_eq!(ship_blocked.state, WorkflowRunState::Blocked);
    let readiness_path = ship_blocked
        .artifact_paths
        .iter()
        .find(|p| p.ends_with("RELEASE-READINESS.md"))
        .unwrap();
    assert!(
        fs::read_to_string(readiness_path)
            .unwrap()
            .contains("NotReady")
    );

    // Clean finding & record passing QA gate on new HEAD SHA
    fs::write(
        ws.join("server/app.rs"),
        "pub fn clean_fn() -> i32 { 42 }\n",
    )
    .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(&ws)
        .args(["commit", "-am", "fix unwrap cleanly"])
        .status()
        .unwrap();

    let (head_sha, _) = capture_workspace_fingerprint(&ws);
    let store = SqliteStore::open(&state).unwrap();
    let tickets = store
        .list_tickets(&ProjectId::new("proj-p1").unwrap())
        .unwrap();
    store
        .save_gate_result(
            "gate-qa-rel",
            &ProjectId::new("proj-p1").unwrap(),
            &VerificationResult {
                schema_version: 1,
                ticket_id: tickets[0].id.clone(),
                run_id: RunId::new("run-qa-rel").unwrap(),
                git_sha: GitSha::new(&head_sha).unwrap(),
                profile: "cargo-test".into(),
                exit_code: 0,
                log_artifact_id: ArtifactId::new("art-qa-rel").unwrap(),
                passed: true,
                defects: Vec::new(),
                evidence_kind: EvidenceKind::Local,
                recorded_at: Utc::now(),
                invalidated_by_sha: None,
            },
        )
        .unwrap();

    let rel_ready = god_engine
        .request_run("release", "v0.3.2", "req-rel-ready")
        .unwrap();
    assert_eq!(rel_ready.state, WorkflowRunState::Succeeded);
    assert_eq!(rel_ready.verdict, WorkflowOutcomeVerdict::CleanPass);
    let readiness_ok = rel_ready
        .artifact_paths
        .iter()
        .find(|p| p.ends_with("RELEASE-READINESS.md"))
        .unwrap();
    assert!(
        fs::read_to_string(readiness_ok)
            .unwrap()
            .contains("Verdict: **Ready**")
    );
    assert!(
        rel_ready
            .artifact_paths
            .iter()
            .any(|p| p.ends_with("CHANGELOG-DRAFT.md"))
    );

    let _ = fs::remove_dir_all(&base);
}
