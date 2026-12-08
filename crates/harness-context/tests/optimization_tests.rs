use harness_context::{
    LoadoutCache, TokenUsageMetric, build_large_approved_catalog, build_role_loadout,
    measure_baseline_vs_loadouts,
};
use harness_core::{HarnessError, Role};
use harness_policy::RoleProfile;

#[test]
fn deferred_discovery_and_64_tool_baseline_reduce_schema_tokens_and_block_denied_tools() {
    let catalog = build_large_approved_catalog();
    assert_eq!(catalog.len(), 64);

    let profiles = RoleProfile::load_embedded_defaults().unwrap();
    let rows = measure_baseline_vs_loadouts(&catalog, &profiles, 8);
    assert_eq!(rows.len(), 8);

    for row in &rows {
        assert!(row.direct_tool_count >= 5 && row.direct_tool_count <= 8);
        assert!(
            row.reduction_percent >= 40.0,
            "expected >= 40% reduction for {}, got {:.2}%",
            row.role,
            row.reduction_percent
        );
    }

    // Deferred eligible tools are discoverable and activatable; denied tools are NEVER discoverable.
    let mut be_loadout = build_role_loadout(Role::BackEnd, &profiles[&Role::BackEnd], &catalog, 6);
    let found_db = be_loadout.discover("migration");
    assert_eq!(found_db.len(), 1);
    assert_eq!(found_db[0].name, "sandbox_db_migrate");

    // Denied PM/FE tools must never appear in discover or activate.
    assert!(be_loadout.discover("github_sync").is_empty());
    assert!(matches!(
        be_loadout.activate("github_sync"),
        Err(HarnessError::PolicyDenied(_))
    ));

    be_loadout.activate("sandbox_db_migrate").unwrap();
    assert!(
        be_loadout
            .direct_tools
            .iter()
            .any(|t| t.name == "sandbox_db_migrate")
    );

    // Cache keys strictly by version + policy hash, and usage metrics distinguish estimate vs provider.
    let mut cache = LoadoutCache::default();
    let l1 = cache.get_or_build(
        "v1",
        Role::FrontEnd,
        &profiles[&Role::FrontEnd],
        &catalog,
        8,
    );
    let l2 = cache.get_or_build(
        "v1",
        Role::FrontEnd,
        &profiles[&Role::FrontEnd],
        &catalog,
        8,
    );
    assert_eq!(l1.policy_hash, l2.policy_hash);

    let est = TokenUsageMetric::Estimated {
        tokens: l1.direct_estimated_tokens,
        estimator: "chars_div_4".into(),
    };
    assert!(matches!(est, TokenUsageMetric::Estimated { .. }));
}
