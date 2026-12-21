use std::fs;
use std::path::Path;

use harness_core::{
    AcceptanceId, PlanId, ProjectId, Result, Role, SafePathPattern, Sha256Digest, Ticket, TicketId,
};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use serde::{Deserialize, Serialize};

use crate::skills::{
    DEFAULT_SKILL_DESCRIPTION_BUDGET_TOKENS, SkillCatalogSelection, SkillRegistry,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedContextFile {
    pub relative_path: String,
    pub sha256: Sha256Digest,
    pub redacted_content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPack {
    pub project_id: ProjectId,
    pub plan_id: PlanId,
    pub plan_revision: u32,
    pub plan_digest: Sha256Digest,
    pub ticket_id: TicketId,
    pub role: Role,
    pub acceptance_ids: Vec<AcceptanceId>,
    pub contract_refs: Vec<String>,
    pub authoritative_refs: Vec<String>,
    pub scoped_files: Vec<ScopedContextFile>,
    pub skills: SkillCatalogSelection,
    #[serde(default)]
    pub folder_map: Option<String>,
    pub estimated_total_tokens: usize,
}

#[derive(Debug, Clone)]
pub struct BuildContextPackRequest<'a> {
    pub project_id: &'a ProjectId,
    pub plan_digest: &'a Sha256Digest,
    pub ticket: &'a Ticket,
    pub role_profile: &'a RoleProfile,
    pub worktree_root: &'a Path,
    pub candidate_files: &'a [&'a str],
    pub task_tags: &'a [&'a str],
}

/// Builds deterministic, policy-scoped context packs preserving compaction-safe references.
pub struct ContextPackBuilder<'a> {
    registry: &'a SkillRegistry,
    redactor: &'a Redactor,
}

impl<'a> ContextPackBuilder<'a> {
    pub fn new(registry: &'a SkillRegistry, redactor: &'a Redactor) -> Self {
        Self { registry, redactor }
    }

    pub fn build_for_ticket(&self, req: BuildContextPackRequest<'_>) -> Result<ContextPack> {
        let project_id = req.project_id;
        let plan_digest = req.plan_digest;
        let ticket = req.ticket;
        let role_profile = req.role_profile;
        let worktree_root = req.worktree_root;
        let candidate_files = req.candidate_files;
        let task_tags = req.task_tags;
        let mut scoped_files = Vec::new();
        let mut file_chars = 0usize;

        for rel in candidate_files {
            let Ok(safe) = SafePathPattern::new(*rel) else {
                continue;
            };
            if DefaultPolicyEngine::is_protected_path(safe.as_str()) {
                continue;
            }
            let in_scope = ticket
                .scope
                .read_paths
                .iter()
                .any(|p| p.matches(safe.as_str()))
                || ticket
                    .scope
                    .write_paths
                    .iter()
                    .any(|p| p.matches(safe.as_str()));
            if !in_scope {
                continue;
            }

            let abs = worktree_root.join(safe.as_str());
            if let Ok(meta) = fs::symlink_metadata(&abs)
                && !meta.file_type().is_symlink()
                && meta.is_file()
                && let Ok(raw) = fs::read_to_string(&abs)
            {
                let sha = Sha256Digest::from_bytes(raw.as_bytes());
                let redacted = self.redactor.redact_str(&raw);
                file_chars += redacted.len();
                scoped_files.push(ScopedContextFile {
                    relative_path: safe.as_str().to_string(),
                    sha256: sha,
                    redacted_content: redacted,
                });
            }
        }

        let skills = self.registry.select_descriptions(
            ticket.role,
            role_profile,
            task_tags,
            DEFAULT_SKILL_DESCRIPTION_BUDGET_TOKENS,
        );

        let mut authoritative_refs = vec![
            format!(
                "plan:{}@rev{}:{}",
                ticket.plan_id, ticket.revision, plan_digest
            ),
            format!("ticket:{}@rev{}", ticket.id, ticket.revision),
        ];
        for ac in &ticket.acceptance_ids {
            authoritative_refs.push(format!("ac:{ac}"));
        }
        for cref in &ticket.contract_refs {
            authoritative_refs.push(format!("contract:{cref}"));
        }

        let folder_map = if worktree_root.is_dir() {
            let scan_opts = crate::structure::FolderScanOptions {
                max_depth: 4,
                ..crate::structure::FolderScanOptions::default()
            };
            crate::structure::FolderStructureIndex::scan(worktree_root, &scan_opts)
                .ok()
                .map(|idx| idx.render_compact_map(400, Some(ticket.role)))
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let map_tokens = folder_map
            .as_deref()
            .map(crate::manifest::estimate_tokens)
            .unwrap_or(0);
        let est_total = skills.estimated_tokens_used + file_chars.div_ceil(4) + map_tokens;

        Ok(ContextPack {
            project_id: project_id.clone(),
            plan_id: ticket.plan_id.clone(),
            plan_revision: ticket.revision,
            plan_digest: plan_digest.clone(),
            ticket_id: ticket.id.clone(),
            role: ticket.role,
            acceptance_ids: ticket.acceptance_ids.clone(),
            contract_refs: ticket.contract_refs.clone(),
            authoritative_refs,
            scoped_files,
            skills,
            folder_map,
            estimated_total_tokens: est_total,
        })
    }
}
