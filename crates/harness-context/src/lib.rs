//! Curated skill registry, progressive loading, context packs, and tool-discovery optimization.

pub mod pack;
pub mod skills;

pub use pack::{BuildContextPackRequest, ContextPack, ContextPackBuilder, ScopedContextFile};
pub use skills::{
    DEFAULT_SKILL_DESCRIPTION_BUDGET_TOKENS, SkillCatalogSelection, SkillManifest, SkillRegistry,
    SkillSummary, validate_skill_name,
};
