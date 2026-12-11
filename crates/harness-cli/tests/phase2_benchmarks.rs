use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Utc;
use harness_cli::tui::read_model::{TuiEventReducer, TuiReadModel};
use harness_cli::tui::{TuiState, TuiTab, render_snapshot_lines};
use harness_context::{
    CompactionCheckpoint, ContextLayerEntry, ContextLayerKind, LoadoutCache, ManifestBuildRequest,
    ManifestCache, TaskContextManifest, build_large_approved_catalog, estimate_tokens,
    measure_baseline_vs_loadouts,
};
use harness_core::{
    AcceptanceId, CURRENT_SCHEMA_VERSION, GitSha, PlanId, Priority, ProjectId, RequirementId, Role,
    RunId, SessionId, Ticket, TicketId, TicketScope, TicketStatus, VerificationExpectation,
    VerificationKind,
};
use harness_pi::{RuntimeEventEnvelope, RuntimeEventKind, WarmSessionKey, WarmSessionPool};
use harness_policy::{Redactor, RoleProfile};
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

#[test]
fn phase2_b0_vs_b1_benchmarks_meet_all_targets_and_emit_json_report() {
    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let catalog = build_large_approved_catalog();

    // 1. Initial tool schema tokens: B0 full catalog vs B1 role-filtered deferred loadout (>=30% reduction).
    let rows = measure_baseline_vs_loadouts(&catalog, &profiles, 6);
    let mut reductions: Vec<f64> = rows.iter().map(|r| r.reduction_percent).collect();
    reductions.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_schema_reduction_pct = reductions[reductions.len() / 2];
    assert!(
        median_schema_reduction_pct >= 30.0,
        "expected >=30% initial schema reduction, got {median_schema_reduction_pct:.2}%"
    );

    // 2. LoadoutCache cold vs warm latency.
    let mut lcache = LoadoutCache::default();
    let t0 = Instant::now();
    let _ = lcache.get_or_build(
        "bench-v1",
        Role::BackEnd,
        &profiles[&Role::BackEnd],
        &catalog,
        6,
    );
    let loadout_cold_us = t0.elapsed().as_micros();
    let t1 = Instant::now();
    for _ in 0..100 {
        let _ = lcache.get_or_build(
            "bench-v1",
            Role::BackEnd,
            &profiles[&Role::BackEnd],
            &catalog,
            6,
        );
    }
    let loadout_warm_us = t1.elapsed().as_micros() / 100;

    // 3. Long-session compaction overhead: B0 uncompacted 40-turn log vs B1 CompactionCheckpoint + kept tail (>=20%).
    let ticket = Ticket {
        schema_version: CURRENT_SCHEMA_VERSION,
        id: TicketId::new("TKT-701").unwrap(),
        plan_id: PlanId::new("plan-bench").unwrap(),
        revision: 1,
        title: "Long session compaction benchmark".into(),
        role: Role::BackEnd,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-701").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-701").unwrap()],
        description: "Verify compacted prompt size reduction".into(),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![],
            read_paths: vec![],
        },
        contract_refs: vec!["contracts/api.json@sha256:cafe".into()],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-701").unwrap(),
            kind: VerificationKind::Unit,
            expected: "passes".into(),
        }],
        deliverables: vec!["server/app.rs".into()],
        out_of_scope: vec![],
        status: TicketStatus::Running,
    };
    let manifest = TaskContextManifest::build(ManifestBuildRequest {
        role: Role::BackEnd,
        project_id: ProjectId::new("proj-bench").unwrap(),
        ticket: Some(ticket),
        base_sha: GitSha::new("abcdef1").unwrap(),
        policy_revision: 1,
        contract_refs: vec!["contracts/api.json@sha256:cafe".into()],
        context_window_tokens: 32000,
        reserved_completion_tokens: 2048,
        layers: vec![ContextLayerEntry::new(
            ContextLayerKind::WorkspaceInvariant,
            "Invariant",
            "Always keep AC/SHA grounded.",
        )],
    })
    .unwrap();

    let raw_history: String = (0..40)
        .map(|i| {
            format!(
                "Turn {i}: inspected module src/mod_{i}.rs, ran tests, observed 25 log lines {}\n",
                "x".repeat(900)
            )
        })
        .collect();
    let raw_tail: String = raw_history
        .lines()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .join("\n");
    let cp = CompactionCheckpoint::from_manifest(
        &manifest,
        vec!["server/app.rs".into()],
        vec!["cargo test --workspace".into()],
        vec!["Compacted verbose tool output".into()],
    );
    let compacted_payload = format!("{}\n{}", cp.render_checkpoint_summary(), raw_tail);
    let b0_history_tokens = estimate_tokens(&raw_history);
    let b1_compacted_tokens = estimate_tokens(&compacted_payload);
    let compaction_reduction_pct = ((b0_history_tokens as f64 - b1_compacted_tokens as f64)
        / b0_history_tokens.max(1) as f64)
        * 100.0;
    assert!(
        compaction_reduction_pct >= 20.0,
        "expected >=20% compacted context reduction, got {compaction_reduction_pct:.2}%"
    );

    // 4. ManifestCache & WarmSessionPool micro-benchmarks.
    let mut mcache = ManifestCache::default();
    let mkey = ("abcdef1".to_string(), 1u32, Role::BackEnd);
    let mt0 = Instant::now();
    let _ = mcache
        .get_or_build(mkey.clone(), || Ok(manifest.clone()))
        .unwrap();
    let manifest_cold_us = mt0.elapsed().as_micros();
    let mt1 = Instant::now();
    for _ in 0..100 {
        let _ = mcache
            .get_or_build(mkey.clone(), || Ok(manifest.clone()))
            .unwrap();
    }
    let manifest_warm_us = mt1.elapsed().as_micros() / 100;

    let mut pool = WarmSessionPool::new(4, Duration::from_secs(60));
    let wkey = WarmSessionKey {
        project_id: ProjectId::new("proj-bench").unwrap(),
        role: Role::BackEnd,
        policy_revision: 1,
        base_sha: GitSha::new("abcdef1").unwrap(),
        worktree_path: PathBuf::from("wt-bench"),
    };
    let pt0 = Instant::now();
    assert!(pool.acquire(&wkey).is_none());
    let pool_miss_ns = pt0.elapsed().as_nanos();
    pool.release(wkey.clone(), "warm-handle");
    let pt1 = Instant::now();
    assert!(pool.acquire(&wkey).is_some());
    let pool_hit_ns = pt1.elapsed().as_nanos();

    // 5. TUI 1,000-event burst reduction + responsive render frame p50/p95 (<= 100 ms target).
    let tmp = std::env::temp_dir().join(format!("ohmyfave-bench-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp).unwrap();
    let redactor = Redactor::default();
    let base_events: Vec<RuntimeEventEnvelope> = (1..=1000u64)
        .map(|seq| RuntimeEventEnvelope {
            schema_version: 1,
            event_id: format!("bench-evt-{seq}"),
            sequence: seq,
            run_id: RunId::new("run-bench").unwrap(),
            task_id: Some(TicketId::new("TKT-701").unwrap()),
            session_id: SessionId::new("sess-bench").unwrap(),
            attempt_id: "att-1".into(),
            timestamp: Utc::now(),
            kind: RuntimeEventKind::MessageDelta,
            payload: json!({ "role": "back-end", "delta": "step output line\n" }),
        })
        .collect();

    let mut state =
        TuiState::load("proj-bench", &tmp, &tmp.join("state"), Some(Role::BackEnd)).unwrap();
    state.active_tab = TuiTab::DagTickets;

    let mut frame_times_ms = Vec::with_capacity(20);
    for _ in 0..20 {
        state.read_model = TuiReadModel::default();
        let start = Instant::now();
        for ev in &base_events {
            TuiEventReducer::apply(&mut state.read_model, ev, &redactor);
        }
        let lines = render_snapshot_lines(&state, 120, 35).unwrap();
        assert_eq!(lines.len(), 35);
        frame_times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    frame_times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let tui_p50_ms = frame_times_ms[frame_times_ms.len() / 2];
    let tui_p95_ms =
        frame_times_ms[((frame_times_ms.len() * 95) / 100).min(frame_times_ms.len() - 1)];
    assert!(
        tui_p95_ms <= 100.0,
        "expected TUI 1k-event + render p95 <= 100ms, got {tui_p95_ms:.2}ms"
    );
    let _ = fs::remove_dir_all(&tmp);

    // Emit canonical benchmark JSON report cleanly into `benchmarks/pi-runtime/results-latest.json`.
    let report = json!({
        "generated_at_utc": Utc::now().to_rfc3339(),
        "pinned_pi_version": harness_pi::PINNED_PI_VERSION,
        "token_estimator": "chars_div_4_estimate",
        "live_provider_billing": "unavailable (no live provider API key configured; offline deterministic fixtures used)",
        "targets": {
            "initial_schema_reduction_min_pct": 30.0,
            "compacted_context_reduction_min_pct": 20.0,
            "tui_render_1k_burst_p95_max_ms": 100.0
        },
        "measured": {
            "initial_schema_median_reduction_pct": (median_schema_reduction_pct * 100.0).round() / 100.0,
            "loadout_cache_cold_us": loadout_cold_us,
            "loadout_cache_warm_avg_us": loadout_warm_us,
            "compacted_context_b0_est_tokens": b0_history_tokens,
            "compacted_context_b1_est_tokens": b1_compacted_tokens,
            "compacted_context_reduction_pct": (compaction_reduction_pct * 100.0).round() / 100.0,
            "manifest_cache_cold_us": manifest_cold_us,
            "manifest_cache_warm_avg_us": manifest_warm_us,
            "warm_pool_miss_ns": pool_miss_ns,
            "warm_pool_hit_ns": pool_hit_ns,
            "tui_1k_burst_plus_render_p50_ms": (tui_p50_ms * 100.0).round() / 100.0,
            "tui_1k_burst_plus_render_p95_ms": (tui_p95_ms * 100.0).round() / 100.0,
        },
        "role_loadout_breakdown": rows,
    });

    let bench_dir = repo_root().join("benchmarks").join("pi-runtime");
    fs::create_dir_all(&bench_dir).unwrap();
    fs::write(
        bench_dir.join("results-latest.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
}
