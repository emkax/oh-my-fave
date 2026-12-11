//! Curated skill registry, progressive loading, context packs, manifests, compaction, and tool-discovery optimization.

pub mod authoring;
pub mod compaction;
pub mod manifest;
pub mod optimization;
pub mod pack;
pub mod skills;

pub use authoring::{ScaffoldSkillResult, scaffold_skill_package, validate_authored_skill};
pub use compaction::{
    COMPACTION_CHECKPOINT_CUSTOM_TYPE, COMPACTION_SCHEMA_VERSION, CompactionCheckpoint,
    rehydrate_messages_with_checkpoint,
};
pub use manifest::{
    ContextLayerEntry, ContextLayerKind, DEFAULT_RESERVED_COMPLETION_TOKENS, ManifestBuildRequest,
    ManifestCache, TOKEN_ESTIMATOR_NAME, TaskContextManifest, estimate_tokens,
};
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
