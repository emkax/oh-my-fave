//! Curated skill registry, progressive loading, context packs, and tool-discovery optimization.

pub mod optimization;
pub mod pack;
pub mod skills;

pub use optimization::{
    CatalogToolSchema, LoadoutCache, LoadoutComparisonRow, RoleToolLoadout, TokenUsageMetric,
    build_large_approved_catalog, build_role_loadout, compute_policy_hash,
    measure_baseline_vs_loadouts,
};
pub use pack::{BuildContextPackRequest, ContextPack, ContextPackBuilder, ScopedContextFile};
pub use skills::{
    DEFAULT_SKILL_DESCRIPTION_BUDGET_TOKENS, SkillCatalogSelection, SkillManifest, SkillRegistry,
    SkillSummary, validate_skill_name,
};
