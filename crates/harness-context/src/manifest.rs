use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use harness_core::{GitSha, HarnessError, ProjectId, Result, Role, Sha256Digest, Ticket, TicketId};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const TOKEN_ESTIMATOR_NAME: &str = "chars_div_4_estimate";
pub const DEFAULT_RESERVED_COMPLETION_TOKENS: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextLayerKind {
    WorkspaceInvariant,
    FolderNavigation,
    RolePolicy,
    TaskTicket,
    ContractSnapshot,
    WorkingDelta,
    ActiveEvidence,
}

impl ContextLayerKind {
    pub fn is_stable_prefix(self) -> bool {
        matches!(
            self,
            Self::WorkspaceInvariant
                | Self::FolderNavigation
                | Self::RolePolicy
                | Self::TaskTicket
                | Self::ContractSnapshot
        )
    }

    pub fn is_mandatory_by_default(self) -> bool {
        matches!(
            self,
            Self::WorkspaceInvariant | Self::RolePolicy | Self::ContractSnapshot
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextLayerEntry {
    pub kind: ContextLayerKind,
    pub title: String,
    pub content: String,
    pub stable_for_prefix: bool,
    pub pinned: bool,
    pub source_paths: Vec<PathBuf>,
    pub content_sha256: Sha256Digest,
    pub estimated_tokens: usize,
    pub token_estimator: String,
}

impl ContextLayerEntry {
    pub fn new(
        kind: ContextLayerKind,
        title: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        let title = title.into();
        let content = content.into();
        let content_sha256 = Sha256Digest::from_bytes(content.as_bytes());
        let estimated_tokens = estimate_tokens(&title) + estimate_tokens(&content);
        Self {
            kind,
            title,
            content,
            stable_for_prefix: kind.is_stable_prefix(),
            pinned: kind.is_mandatory_by_default(),
            source_paths: Vec::new(),
            content_sha256,
            estimated_tokens,
            token_estimator: TOKEN_ESTIMATOR_NAME.to_string(),
        }
    }

    pub fn with_pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    pub fn with_source_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.source_paths = paths;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContextManifest {
    pub role: Role,
    pub project_id: ProjectId,
    pub ticket_id: Option<TicketId>,
    pub base_sha: GitSha,
    pub policy_revision: u32,
    pub ticket_revision: Option<u32>,
    pub acceptance_criteria: Vec<String>,
    pub contract_refs: Vec<String>,
    pub context_window_tokens: usize,
    pub reserved_completion_tokens: usize,
    pub total_estimated_tokens: usize,
    pub token_estimator: String,
    pub prefix_digest: Sha256Digest,
    pub layers: Vec<ContextLayerEntry>,
    pub omitted_layer_titles: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ManifestBuildRequest {
    pub role: Role,
    pub project_id: ProjectId,
    pub ticket: Option<Ticket>,
    pub base_sha: GitSha,
    pub policy_revision: u32,
    pub contract_refs: Vec<String>,
    pub context_window_tokens: usize,
    pub reserved_completion_tokens: usize,
    pub layers: Vec<ContextLayerEntry>,
}

impl TaskContextManifest {
    /// Builds a prefix-ordered, budget-checked task context manifest.
    ///
    /// Fails closed with `HarnessError::Validation` if mandatory (pinned) invariants,
    /// role policies, or contracts + completion reserve exceed `context_window_tokens`.
    pub fn build(req: ManifestBuildRequest) -> Result<Self> {
        let budget = req
            .context_window_tokens
            .checked_sub(req.reserved_completion_tokens)
            .ok_or_else(|| {
                HarnessError::Validation(format!(
                    "reserved_completion_tokens ({}) exceeds context_window_tokens ({})",
                    req.reserved_completion_tokens, req.context_window_tokens
                ))
            })?;

        let mut layers = req.layers;
        layers.sort_by_key(|layer| (!layer.stable_for_prefix, layer.kind, layer.title.clone()));

        let mandatory_tokens: usize = layers
            .iter()
            .filter(|l| l.pinned)
            .map(|l| l.estimated_tokens)
            .sum();
        if mandatory_tokens > budget {
            return Err(HarnessError::Validation(format!(
                "mandatory task context layers ({mandatory_tokens} {TOKEN_ESTIMATOR_NAME}) exceed available budget ({budget} after reserve {})",
                req.reserved_completion_tokens
            )));
        }

        let mut kept = Vec::new();
        let mut omitted_layer_titles = Vec::new();
        let mut running_tokens = mandatory_tokens;

        for layer in layers {
            if layer.pinned {
                kept.push(layer);
            } else if running_tokens + layer.estimated_tokens <= budget {
                running_tokens += layer.estimated_tokens;
                kept.push(layer);
            } else {
                omitted_layer_titles.push(layer.title);
            }
        }

        let prefix_payload = json!({
            "role": req.role,
            "project_id": req.project_id,
            "ticket_id": req.ticket.as_ref().map(|t| &t.id),
            "base_sha": req.base_sha,
            "policy_revision": req.policy_revision,
            "ticket_revision": req.ticket.as_ref().map(|t| t.revision),
            "prefix_layers": kept
                .iter()
                .filter(|l| l.stable_for_prefix)
                .map(|l| (&l.kind, &l.title, &l.content_sha256))
                .collect::<Vec<_>>(),
        });
        let prefix_digest =
            Sha256Digest::from_bytes(&serde_json::to_vec(&prefix_payload).unwrap_or_default());

        let total_estimated_tokens = kept.iter().map(|l| l.estimated_tokens).sum();
        let ticket_id = req.ticket.as_ref().map(|t| t.id.clone());
        let ticket_revision = req.ticket.as_ref().map(|t| t.revision);
        let acceptance_criteria = req
            .ticket
            .as_ref()
            .map(|t| {
                t.acceptance_ids
                    .iter()
                    .map(|a| a.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default();

        Ok(Self {
            role: req.role,
            project_id: req.project_id,
            ticket_id,
            base_sha: req.base_sha,
            policy_revision: req.policy_revision,
            ticket_revision,
            acceptance_criteria,
            contract_refs: req.contract_refs,
            context_window_tokens: req.context_window_tokens,
            reserved_completion_tokens: req.reserved_completion_tokens,
            total_estimated_tokens,
            token_estimator: TOKEN_ESTIMATOR_NAME.to_string(),
            prefix_digest,
            layers: kept,
            omitted_layer_titles,
        })
    }

    pub fn validate_revisions(
        &self,
        expected_policy_revision: u32,
        expected_ticket_revision: Option<u32>,
    ) -> Result<()> {
        if self.policy_revision != expected_policy_revision {
            return Err(HarnessError::StateConflict(format!(
                "stale policy revision in task context: manifest={}, expected={expected_policy_revision}",
                self.policy_revision
            )));
        }
        if let Some(expected_rev) = expected_ticket_revision
            && self.ticket_revision != Some(expected_rev)
        {
            return Err(HarnessError::StateConflict(format!(
                "stale ticket revision in task context: manifest={:?}, expected={expected_rev}",
                self.ticket_revision
            )));
        }
        Ok(())
    }

    /// Renders deterministic context text ordered from stable prefix layers to dynamic delta layers.
    pub fn render_prompt_block(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "[OhMyFAVE Task Context Manifest | role={} | project={} | ticket={} | base_sha={} | policy_rev={} | ticket_rev={} | prefix_digest={}]\n",
            self.role,
            self.project_id,
            self.ticket_id
                .as_ref()
                .map(|t| t.as_str())
                .unwrap_or("none"),
            self.base_sha,
            self.policy_revision,
            self.ticket_revision
                .map(|r| r.to_string())
                .unwrap_or_else(|| "none".into()),
            self.prefix_digest
        ));
        if !self.acceptance_criteria.is_empty() {
            out.push_str(&format!(
                "Acceptance Criteria IDs: {}\n",
                self.acceptance_criteria.join(", ")
            ));
        }
        if !self.contract_refs.is_empty() {
            out.push_str(&format!(
                "Contract Snapshots: {}\n",
                self.contract_refs.join(", ")
            ));
        }
        for layer in &self.layers {
            let phase = if layer.stable_for_prefix {
                "prefix"
            } else {
                "dynamic"
            };
            out.push_str(&format!(
                "\n## {} [{} | {:?}]\n{}\n",
                layer.title, phase, layer.kind, layer.content
            ));
        }
        out
    }

    pub fn referenced_paths(&self) -> BTreeSet<PathBuf> {
        self.layers
            .iter()
            .flat_map(|l| l.source_paths.iter().cloned())
            .collect()
    }
}

/// Caches task context manifests by `(base_sha, policy_revision, role)` and supports path invalidation.
#[derive(Debug, Default)]
pub struct ManifestCache {
    entries: BTreeMap<(String, u32, Role), TaskContextManifest>,
    hits: u64,
    misses: u64,
}

impl ManifestCache {
    pub fn get_or_build<F>(
        &mut self,
        key: (String, u32, Role),
        build: F,
    ) -> Result<TaskContextManifest>
    where
        F: FnOnce() -> Result<TaskContextManifest>,
    {
        if let Some(cached) = self.entries.get(&key) {
            self.hits += 1;
            return Ok(cached.clone());
        }
        self.misses += 1;
        let built = build()?;
        self.entries.insert(key, built.clone());
        Ok(built)
    }

    pub fn invalidate_for_paths(&mut self, changed_paths: &[PathBuf]) -> usize {
        if changed_paths.is_empty() {
            return 0;
        }
        let changed: BTreeSet<&Path> = changed_paths.iter().map(PathBuf::as_path).collect();
        let before = self.entries.len();
        self.entries.retain(|_, manifest| {
            !manifest
                .referenced_paths()
                .iter()
                .any(|p| changed.contains(p.as_path()))
        });
        before.saturating_sub(self.entries.len())
    }

    pub fn hits(&self) -> u64 {
        self.hits
    }

    pub fn misses(&self) -> u64 {
        self.misses
    }
}

pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.len().div_ceil(4).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::{
        AcceptanceId, CURRENT_SCHEMA_VERSION, PlanId, Priority, RequirementId, TicketScope,
        TicketStatus, VerificationExpectation, VerificationKind,
    };

    fn sample_ticket(rev: u32) -> Ticket {
        Ticket {
            schema_version: CURRENT_SCHEMA_VERSION,
            id: TicketId::new("TKT-101").expect("ticket id"),
            plan_id: PlanId::new("plan-1").expect("plan id"),
            revision: rev,
            title: "Implement auth token parser".into(),
            role: Role::BackEnd,
            priority: Priority::P1,
            requirement_ids: vec![RequirementId::new("REQ-001").expect("req id")],
            acceptance_ids: vec![
                AcceptanceId::new("AC-001").expect("ac1"),
                AcceptanceId::new("AC-002").expect("ac2"),
            ],
            description: "Scoped backend task".into(),
            dependencies: vec![],
            scope: TicketScope {
                write_paths: vec![],
                read_paths: vec![],
            },
            contract_refs: vec!["contracts/api.json@sha256:1234".into()],
            verification: vec![VerificationExpectation {
                acceptance_id: AcceptanceId::new("AC-001").expect("ac1"),
                kind: VerificationKind::Unit,
                expected: "cargo test".into(),
            }],
            deliverables: vec!["src/auth.rs".into()],
            out_of_scope: vec![],
            status: TicketStatus::Running,
        }
    }

    #[test]
    fn manifest_enforces_stable_prefix_and_rejects_oversized_mandatory_layers() {
        let big = "x".repeat(4000);
        let err = TaskContextManifest::build(ManifestBuildRequest {
            role: Role::BackEnd,
            project_id: ProjectId::new("proj-1").expect("proj id"),
            ticket: Some(sample_ticket(2)),
            base_sha: GitSha::new("abcdef1").expect("git sha"),
            policy_revision: 3,
            contract_refs: vec!["contracts/api.json@sha256:1234".into()],
            context_window_tokens: 1000,
            reserved_completion_tokens: 500,
            layers: vec![ContextLayerEntry::new(
                ContextLayerKind::WorkspaceInvariant,
                "Rules",
                big,
            )],
        })
        .expect_err("oversized mandatory layer must fail validation");
        assert!(matches!(err, HarnessError::Validation(_)));
    }

    #[test]
    fn manifest_prefix_digest_remains_stable_when_dynamic_delta_changes() {
        let base_layers = |delta: &str| {
            vec![
                ContextLayerEntry::new(
                    ContextLayerKind::WorkingDelta,
                    "Recent Diff",
                    delta.to_string(),
                )
                .with_source_paths(vec![PathBuf::from("src/lib.rs")]),
                ContextLayerEntry::new(
                    ContextLayerKind::WorkspaceInvariant,
                    "Invariants",
                    "Never bypass Rust gateway.",
                ),
                ContextLayerEntry::new(
                    ContextLayerKind::ContractSnapshot,
                    "API Contract",
                    "GET /health -> 200",
                ),
            ]
        };

        let m1 = TaskContextManifest::build(ManifestBuildRequest {
            role: Role::BackEnd,
            project_id: ProjectId::new("proj-1").expect("proj id"),
            ticket: Some(sample_ticket(1)),
            base_sha: GitSha::new("abcdef1").expect("git sha"),
            policy_revision: 1,
            contract_refs: vec!["contracts/api.json".into()],
            context_window_tokens: 16000,
            reserved_completion_tokens: 2048,
            layers: base_layers("diff v1"),
        })
        .expect("m1");

        let m2 = TaskContextManifest::build(ManifestBuildRequest {
            role: Role::BackEnd,
            project_id: ProjectId::new("proj-1").expect("proj id"),
            ticket: Some(sample_ticket(1)),
            base_sha: GitSha::new("abcdef1").expect("git sha"),
            policy_revision: 1,
            contract_refs: vec!["contracts/api.json".into()],
            context_window_tokens: 16000,
            reserved_completion_tokens: 2048,
            layers: base_layers("diff v2 much longer change"),
        })
        .expect("m2");

        assert_eq!(m1.prefix_digest, m2.prefix_digest);
        assert!(m1.layers[0].stable_for_prefix);
        assert!(!m1.layers.last().expect("last").stable_for_prefix);
        assert!(matches!(
            m1.validate_revisions(2, Some(1)),
            Err(HarnessError::StateConflict(_))
        ));
    }

    #[test]
    fn manifest_cache_invalidates_only_affected_paths() {
        let mut cache = ManifestCache::default();
        let make = |path: &str| {
            TaskContextManifest::build(ManifestBuildRequest {
                role: Role::BackEnd,
                project_id: ProjectId::new("proj-1").expect("proj id"),
                ticket: Some(sample_ticket(1)),
                base_sha: GitSha::new("abcdef1").expect("git sha"),
                policy_revision: 1,
                contract_refs: vec![],
                context_window_tokens: 8000,
                reserved_completion_tokens: 1024,
                layers: vec![
                    ContextLayerEntry::new(ContextLayerKind::WorkingDelta, "Delta", "code")
                        .with_source_paths(vec![PathBuf::from(path)]),
                ],
            })
        };

        let _ = cache
            .get_or_build(("abcdef1".into(), 1, Role::BackEnd), || make("src/auth.rs"))
            .expect("insert");
        let _ = cache
            .get_or_build(("abcdef1".into(), 1, Role::FrontEnd), || {
                make("web/app.tsx")
            })
            .expect("insert");
        let _ = cache
            .get_or_build(("abcdef1".into(), 1, Role::BackEnd), || {
                panic!("should hit cache")
            })
            .expect("hit");
        assert_eq!(cache.hits(), 1);

        let invalidated = cache.invalidate_for_paths(&[PathBuf::from("src/auth.rs")]);
        assert_eq!(invalidated, 1);
    }
}
