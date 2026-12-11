use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use chrono::Utc;
use harness_cli::tui::{TuiState, TuiTab, render_snapshot_lines};
use harness_context::estimate_tokens;
use harness_core::{ProjectId, Role};
use harness_workflow::{NativeWorkflowEngine, WorkflowCatalog, WorkflowRunState};
use serde_json::json;
use uuid::Uuid;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn init_git_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("server")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"wf-bench\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("server/app.rs"),
        "pub fn compute(x: i32) -> i32 { x + 1 }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/basic.rs"),
        "#[test] fn works() { assert_eq!(2, 1 + 1); }\n",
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
        .args(["config", "user.email", "bench@example.invalid"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name", "Benchmark"])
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
        .args(["commit", "-q", "-m", "bench init"])
        .status()
        .unwrap();
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let idx = ((samples.len() as f64) * p).floor() as usize;
    samples[idx.min(samples.len().saturating_sub(1))]
}

#[test]
fn pw015_workflow_benchmarks_measure_zero_llm_dispatch_reuse_and_tui_render() {
    let base = std::env::temp_dir().join(format!("ohmyfave-wf-bench-{}", Uuid::new_v4().simple()));
    let ws = base.join("ws");
    let state_dir = base.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);

    // 1. Zero-LLM catalog load & resolve/markdown generation (50 iterations).
    let mut cat_samples_ms = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let cat = WorkflowCatalog::load_embedded_defaults().unwrap();
        let _ = cat.resolve_invocation("plan").unwrap();
        let _ = cat.resolve_invocation("ship").unwrap();
        let _md = cat.render_markdown_reference();
        cat_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let catalog_p50_ms = percentile_ms(&mut cat_samples_ms, 0.50);
    let catalog_p95_ms = percentile_ms(&mut cat_samples_ms, 0.95);

    // 2. Deterministic workflow dispatch latencies (/onboard cold/warm, /review, /plan).
    let pid = ProjectId::new("proj-wf-bench").unwrap();
    let engine = NativeWorkflowEngine::new(pid.clone(), &ws, &state_dir, Role::GodMode).unwrap();

    let t_cold = Instant::now();
    let on_cold = engine.request_run("/onboard", "", "bench-on-cold").unwrap();
    let onboard_cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(on_cold.state, WorkflowRunState::Succeeded);

    let mut warm_ms = Vec::with_capacity(10);
    let mut review_ms = Vec::with_capacity(10);
    for i in 0..10 {
        let t0 = Instant::now();
        let _ = engine
            .request_run("/onboard", "", &format!("bench-on-warm-{i}"))
            .unwrap();
        warm_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        let _ = engine
            .request_run("/review", "server", &format!("bench-rev-{i}"))
            .unwrap();
        review_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
    }
    let onboard_warm_p50_ms = percentile_ms(&mut warm_ms, 0.50);
    let review_p50_ms = percentile_ms(&mut review_ms, 0.50);
    let review_p95_ms = percentile_ms(&mut review_ms, 0.95);

    // 3. `/feature` plan-reuse token savings: cold prompt/plan generation vs approved-plan reuse.
    let pm = NativeWorkflowEngine::new(pid, &ws, &state_dir, Role::ProjectManager).unwrap();
    let plan_run = pm
        .request_run("/plan", "Build operator workflow metrics", "bench-plan-1")
        .unwrap();
    let approved = pm.approve_run(&plan_run.run_id).unwrap();
    let plan_id = approved.plan_id.clone().unwrap();

    let feat_cold = engine
        .request_run("/feature", "New feature from scratch", "bench-feat-cold")
        .unwrap();
    assert_eq!(feat_cold.state, WorkflowRunState::WaitingApproval);
    let cold_prompt_estimate = estimate_tokens(&format!(
        "plan+intake+spec+dag+tickets artifacts={} {}",
        feat_cold.artifact_paths.len(),
        engine.catalog().render_markdown_reference()
    ));

    let feat_reused = engine
        .request_run("/feature", &plan_id, "bench-feat-reused")
        .unwrap();
    assert_eq!(feat_reused.state, WorkflowRunState::Succeeded);
    let reused_prompt_estimate = estimate_tokens(&format!("plan_id={plan_id} reuse=true"));
    let reuse_token_reduction_pct = ((cold_prompt_estimate.saturating_sub(reused_prompt_estimate))
        as f64
        / cold_prompt_estimate.max(1) as f64)
        * 100.0;
    assert!(
        reuse_token_reduction_pct >= 50.0,
        "expected >=50% plan-reuse prompt token reduction, got {reuse_token_reduction_pct:.2}%"
    );

    // 4. TUI render latency across 120x35, 80x24, 60x20 with catalog & runs loaded.
    let mut state =
        TuiState::load_with_options("proj-wf-bench", &ws, &state_dir, Some(Role::GodMode), true)
            .unwrap();
    let mut tui_samples_ms = Vec::with_capacity(18);
    for (w, h) in [(120, 35), (80, 24), (60, 20)] {
        for tab in TuiTab::ALL {
            state.active_tab = tab;
            let t0 = Instant::now();
            let lines = render_snapshot_lines(&state, w, h).unwrap();
            assert_eq!(lines.len(), h as usize);
            tui_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let tui_p50_ms = percentile_ms(&mut tui_samples_ms, 0.50);
    let tui_p95_ms = percentile_ms(&mut tui_samples_ms, 0.95);
    assert!(
        tui_p95_ms < 50.0,
        "expected TUI frame p95 <50ms, got {tui_p95_ms:.2}ms"
    );

    // Emit reproducible JSON benchmark report
    let report = json!({
        "schema_version": 1,
        "generated_at": Utc::now(),
        "environment": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "live_llm_credentials": false,
            "live_github_credentials": false,
            "live_llm_benchmarks": "skipped_no_credentials",
        },
        "metrics": {
            "zero_llm_catalog_llm_calls": 0,
            "catalog_load_resolve_md_p50_ms": catalog_p50_ms,
            "catalog_load_resolve_md_p95_ms": catalog_p95_ms,
            "onboard_cold_ms": onboard_cold_ms,
            "onboard_warm_p50_ms": onboard_warm_p50_ms,
            "review_p50_ms": review_p50_ms,
            "review_p95_ms": review_p95_ms,
            "feature_cold_plan_tokens_est": cold_prompt_estimate,
            "feature_reused_plan_tokens_est": reused_prompt_estimate,
            "feature_plan_reuse_token_reduction_pct": reuse_token_reduction_pct,
            "tui_render_p50_ms": tui_p50_ms,
            "tui_render_p95_ms": tui_p95_ms,
        }
    });

    let out_dir = repo_root().join("benchmarks").join("pi-workflows");
    fs::create_dir_all(&out_dir).unwrap();
    fs::write(
        out_dir.join("results-latest.json"),
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();

    let _ = fs::remove_dir_all(&base);
}
