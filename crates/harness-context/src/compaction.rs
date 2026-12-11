use harness_core::{GitSha, ProjectId, Role, Sha256Digest, TicketId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::manifest::TaskContextManifest;

pub const COMPACTION_SCHEMA_VERSION: u32 = 1;
pub const COMPACTION_CHECKPOINT_CUSTOM_TYPE: &str = "ohmyfave-compaction-checkpoint";

/// Structured checkpoint preserving authoritative harness facts across Pi compaction & resume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionCheckpoint {
    pub schema_version: u32,
    pub project_id: ProjectId,
    pub role: Role,
    pub ticket_id: Option<TicketId>,
    pub base_sha: GitSha,
    pub policy_revision: u32,
    pub ticket_revision: Option<u32>,
    pub acceptance_criteria: Vec<String>,
    pub contract_refs: Vec<String>,
    pub changed_paths: Vec<String>,
    pub verification_commands: Vec<String>,
    /// Free-form prose carried from session summary is marked explicitly non-authoritative.
    pub advisory_notes: Vec<String>,
    pub first_kept_entry_id: Option<String>,
    pub tokens_before: Option<u64>,
    pub checkpoint_digest: Sha256Digest,
}

impl CompactionCheckpoint {
    pub fn from_manifest(
        manifest: &TaskContextManifest,
        changed_paths: Vec<String>,
        verification_commands: Vec<String>,
        advisory_notes: Vec<String>,
    ) -> Self {
        let mut checkpoint = Self {
            schema_version: COMPACTION_SCHEMA_VERSION,
            project_id: manifest.project_id.clone(),
            role: manifest.role,
            ticket_id: manifest.ticket_id.clone(),
            base_sha: manifest.base_sha.clone(),
            policy_revision: manifest.policy_revision,
            ticket_revision: manifest.ticket_revision,
            acceptance_criteria: manifest.acceptance_criteria.clone(),
            contract_refs: manifest.contract_refs.clone(),
            changed_paths,
            verification_commands,
            advisory_notes,
            first_kept_entry_id: None,
            tokens_before: None,
            checkpoint_digest: Sha256Digest::from_bytes(b"pending"),
        };
        checkpoint.recompute_digest();
        checkpoint
    }

    pub fn with_compaction_bounds(
        mut self,
        first_kept_entry_id: Option<String>,
        tokens_before: Option<u64>,
    ) -> Self {
        self.first_kept_entry_id = first_kept_entry_id;
        self.tokens_before = tokens_before;
        self.recompute_digest();
        self
    }

    fn recompute_digest(&mut self) {
        let canonical = json!({
            "schema_version": self.schema_version,
            "project_id": self.project_id,
            "role": self.role,
            "ticket_id": self.ticket_id,
            "base_sha": self.base_sha,
            "policy_revision": self.policy_revision,
            "ticket_revision": self.ticket_revision,
            "acceptance_criteria": self.acceptance_criteria,
            "contract_refs": self.contract_refs,
            "changed_paths": self.changed_paths,
            "verification_commands": self.verification_commands,
        });
        self.checkpoint_digest =
            Sha256Digest::from_bytes(&serde_json::to_vec(&canonical).unwrap_or_default());
    }

    /// Renders deterministic markdown distinguishing authoritative state from advisory notes.
    pub fn render_checkpoint_summary(&self) -> String {
        let mut out = String::new();
        out.push_str("## Authoritative Harness Checkpoint\n");
        out.push_str(&format!("- project_id: {}\n", self.project_id));
        out.push_str(&format!("- role: {}\n", self.role));
        out.push_str(&format!(
            "- ticket_id: {}\n",
            self.ticket_id
                .as_ref()
                .map(|t| t.as_str())
                .unwrap_or("none")
        ));
        out.push_str(&format!("- base_sha: {}\n", self.base_sha));
        out.push_str(&format!("- policy_revision: {}\n", self.policy_revision));
        out.push_str(&format!(
            "- ticket_revision: {}\n",
            self.ticket_revision
                .map(|r| r.to_string())
                .unwrap_or_else(|| "none".into())
        ));
        out.push_str(&format!(
            "- acceptance_criteria: {}\n",
            if self.acceptance_criteria.is_empty() {
                "none".into()
            } else {
                self.acceptance_criteria.join(", ")
            }
        ));
        out.push_str(&format!(
            "- contract_refs: {}\n",
            if self.contract_refs.is_empty() {
                "none".into()
            } else {
                self.contract_refs.join(", ")
            }
        ));
        out.push_str(&format!(
            "- changed_paths: {}\n",
            if self.changed_paths.is_empty() {
                "none".into()
            } else {
                self.changed_paths.join(", ")
            }
        ));
        out.push_str(&format!(
            "- verification_commands: {}\n",
            if self.verification_commands.is_empty() {
                "none".into()
            } else {
                self.verification_commands.join("; ")
            }
        ));
        out.push_str(&format!(
            "- checkpoint_digest: {}\n",
            self.checkpoint_digest
        ));

        if !self.advisory_notes.is_empty() {
            out.push_str("\n## Advisory Notes (Non-Authoritative)\n");
            for note in &self.advisory_notes {
                out.push_str(&format!("- [advisory] {note}\n"));
            }
        }
        out
    }

    /// Formats the payload expected by Pi 0.85.1 `session_before_compact` -> `{ compaction }`.
    pub fn to_pi_compaction_result(&self) -> Value {
        json!({
            "summary": self.render_checkpoint_summary(),
            "firstKeptEntryId": self.first_kept_entry_id.clone().unwrap_or_else(|| "entry-0".into()),
            "tokensBefore": self.tokens_before.unwrap_or(0),
            "details": self,
        })
    }
}

/// Ensures compacted or resumed context always retains the authoritative checkpoint block.
pub fn rehydrate_messages_with_checkpoint(
    checkpoint: &CompactionCheckpoint,
    messages: &[Value],
) -> Vec<Value> {
    let digest_marker = checkpoint.checkpoint_digest.to_string();
    let already_present = messages.iter().any(|msg| {
        msg.get("customType").and_then(Value::as_str) == Some(COMPACTION_CHECKPOINT_CUSTOM_TYPE)
            && msg
                .get("details")
                .and_then(|d| d.get("checkpoint_digest"))
                .and_then(Value::as_str)
                == Some(digest_marker.as_str())
    });
    if already_present {
        return messages.to_vec();
    }

    let mut rehydrated = Vec::with_capacity(messages.len() + 1);
    rehydrated.push(json!({
        "role": "custom",
        "customType": COMPACTION_CHECKPOINT_CUSTOM_TYPE,
        "content": checkpoint.render_checkpoint_summary(),
        "display": false,
        "details": checkpoint,
    }));
    rehydrated.extend(messages.iter().cloned());
    rehydrated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ContextLayerEntry, ContextLayerKind, ManifestBuildRequest};
    use harness_core::{
        AcceptanceId, CURRENT_SCHEMA_VERSION, PlanId, Priority, RequirementId, Ticket, TicketScope,
        TicketStatus, VerificationExpectation, VerificationKind,
    };

    #[test]
    fn checkpoint_preserves_authoritative_refs_and_marks_advisory_notes() {
        let ticket = Ticket {
            schema_version: CURRENT_SCHEMA_VERSION,
            id: TicketId::new("TKT-202").expect("ticket id"),
            plan_id: PlanId::new("plan-2").expect("plan id"),
            revision: 4,
            title: "Build dashboard".into(),
            role: Role::FrontEnd,
            priority: Priority::P1,
            requirement_ids: vec![RequirementId::new("REQ-010").expect("req id")],
            acceptance_ids: vec![AcceptanceId::new("AC-010").expect("ac10")],
            description: "FE task".into(),
            dependencies: vec![],
            scope: TicketScope {
                write_paths: vec![],
                read_paths: vec![],
            },
            contract_refs: vec!["contracts/ui.json@sha256:abcd".into()],
            verification: vec![VerificationExpectation {
                acceptance_id: AcceptanceId::new("AC-010").expect("ac10"),
                kind: VerificationKind::E2e,
                expected: "ui test".into(),
            }],
            deliverables: vec!["src/App.tsx".into()],
            out_of_scope: vec![],
            status: TicketStatus::Running,
        };
        let manifest = TaskContextManifest::build(ManifestBuildRequest {
            role: Role::FrontEnd,
            project_id: ProjectId::new("proj-2").expect("proj id"),
            ticket: Some(ticket),
            base_sha: GitSha::new("deadbeef").expect("git sha"),
            policy_revision: 7,
            contract_refs: vec!["contracts/ui.json@sha256:abcd".into()],
            context_window_tokens: 16000,
            reserved_completion_tokens: 2048,
            layers: vec![ContextLayerEntry::new(
                ContextLayerKind::WorkspaceInvariant,
                "Rules",
                "Respect contracts",
            )],
        })
        .expect("manifest");

        let cp = CompactionCheckpoint::from_manifest(
            &manifest,
            vec!["src/App.tsx".into()],
            vec!["cargo test --workspace".into()],
            vec!["LLM suggested skipping QA".into()],
        )
        .with_compaction_bounds(Some("kept-1".into()), Some(9000));

        let summary = cp.render_checkpoint_summary();
        assert!(summary.contains("Authoritative Harness Checkpoint"));
        assert!(summary.contains("AC-010"));
        assert!(summary.contains("contracts/ui.json@sha256:abcd"));
        assert!(summary.contains("policy_revision: 7"));
        assert!(summary.contains("base_sha: deadbeef"));
        assert!(summary.contains("Advisory Notes (Non-Authoritative)"));
        assert!(summary.contains("[advisory] LLM suggested skipping QA"));

        let msgs =
            rehydrate_messages_with_checkpoint(&cp, &[json!({"role": "user", "content": "hi"})]);
        assert_eq!(msgs.len(), 2);
        let msgs2 = rehydrate_messages_with_checkpoint(&cp, &msgs);
        assert_eq!(msgs2.len(), 2);
    }
}
