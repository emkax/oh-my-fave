use std::time::Instant;

use harness_context::{LoadoutCache, build_large_approved_catalog, measure_baseline_vs_loadouts};
use harness_core::Role;
use harness_policy::RoleProfile;

#[test]
fn benchmark_64_tool_baseline_vs_role_filtered_and_deferred_loadout() {
    let catalog = build_large_approved_catalog();
    assert_eq!(catalog.len(), 64);
    let profiles = RoleProfile::load_embedded_defaults().unwrap();

    // Measure uncached orchestration latency over 20 iterations across all 5 roles.
    let mut uncached_us = Vec::new();
    let mut rows = Vec::new();
    for _ in 0..20 {
        let t0 = Instant::now();
        rows = measure_baseline_vs_loadouts(&catalog, &profiles, 8);
        uncached_us.push(t0.elapsed().as_micros());
    }
    uncached_us.sort();
    let median_uncached_us = uncached_us[uncached_us.len() / 2];

    // Measure cached LoadoutCache lookup latency over 20 iterations.
    let mut cache = LoadoutCache::default();
    for role in Role::ALL {
        let _ = cache.get_or_build("v1", role, &profiles[&role], &catalog, 8);
    }
    let mut cached_us = Vec::new();
    for _ in 0..20 {
        let t0 = Instant::now();
        for role in Role::ALL {
            let _ = cache.get_or_build("v1", role, &profiles[&role], &catalog, 8);
        }
        cached_us.push(t0.elapsed().as_micros());
    }
    cached_us.sort();
    let median_cached_us = cached_us[cached_us.len() / 2];

    let mut reductions: Vec<f64> = rows.iter().map(|r| r.reduction_percent).collect();
    reductions.sort_by(|a, b| a.total_cmp(b));
    let median_reduction = reductions[reductions.len() / 2];

    println!("BENCHMARK_METRICS_START");
    println!(
        "| Role | Baseline Tools | Direct Tools | Deferred Tools | Baseline Tokens (est.) | Loadout Tokens (est.) | Reduction % |"
    );
    println!("|---|---|---|---|---|---|---|");
    for r in &rows {
        println!(
            "| {} | {} | {} | {} | {} | {} | {:.2}% |",
            r.role,
            r.baseline_tool_count,
            r.direct_tool_count,
            r.deferred_tool_count,
            r.baseline_estimated_tokens,
            r.direct_estimated_tokens,
            r.reduction_percent
        );
        assert!(
            r.reduction_percent >= 40.0,
            "role {} reduction {:.2}% below 40% target",
            r.role,
            r.reduction_percent
        );
    }
    println!(
        "MEDIAN_REDUCTION={:.2}% MEDIAN_UNCACHED_US={} MEDIAN_CACHED_US={}",
        median_reduction, median_uncached_us, median_cached_us
    );
    println!("BENCHMARK_METRICS_END");

    assert!(median_reduction >= 40.0);
}
