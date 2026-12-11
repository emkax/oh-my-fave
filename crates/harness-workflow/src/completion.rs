use std::collections::BTreeMap;

use harness_core::{
    AcceptanceId, ArtifactId, ArtifactStore, GitSha, HarnessError, ProjectId, Result, Role,
    SafePathPattern, Sha256Digest, Ticket, TicketId, VerificationResult,
};
use harness_policy::{DefaultPolicyEngine, PhaseProfile, RoleProfile};
use harness_store::LocalArtifactStore;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::specialists::poll_immediate;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionProposal {
    pub ticket_id: TicketId,
    pub ticket_revision: u32,
    pub role: Role,
    pub candidate_sha: GitSha,
    pub changed_paths: Vec<SafePathPattern>,
    pub artifact_hashes: BTreeMap<ArtifactId, Sha256Digest>,
    pub claimed_acceptance_ids: Vec<AcceptanceId>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum CompletionVerdict {
    Accepted {
        evidence_digest: Sha256Digest,
    },
    NeedsRepair {
        reasons: Vec<String>,
        iteration: u32,
        max_iterations: u32,
    },
    Incomplete {
        missing: Vec<String>,
    },
    Rejected {
        reason: String,
    },
}

/// Bounded per-ticket repair counter enforcing `PhaseProfile::max_repair_iterations`.
#[derive(Debug, Default, Clone)]
pub struct GateRepairTracker {
    iterations: BTreeMap<(TicketId, Role), u32>,
}

impl GateRepairTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_iterations(&self, ticket_id: &TicketId, role: Role) -> u32 {
        self.iterations
            .get(&(ticket_id.clone(), role))
            .copied()
            .unwrap_or(0)
    }

    pub fn record_failure(&mut self, ticket_id: &TicketId, role: Role) -> u32 {
        let next = self.current_iterations(ticket_id, role) + 1;
        self.iterations.insert((ticket_id.clone(), role), next);
        next
    }
}

pub struct CompletionEvalInput<'a> {
    pub project_id: &'a ProjectId,
    pub ticket: &'a Ticket,
    pub proposal: &'a CompletionProposal,
    pub phase_profile: &'a PhaseProfile,
    pub role_profile: &'a RoleProfile,
    pub artifacts: &'a LocalArtifactStore,
    pub recorded_verifications: &'a [VerificationResult],
    pub expected_candidate_sha: &'a GitSha,
}

/// Deterministic Rust completion gate: rejects prose-only stops, unverified claims,
/// stale-SHA verification, scope escapes, and tampered artifacts.
pub struct CompletionGate;

impl CompletionGate {
    pub fn evaluate(
        input: CompletionEvalInput<'_>,
        repair_tracker: &mut GateRepairTracker,
    ) -> CompletionVerdict {
        if let Err(err) = input
            .phase_profile
            .validate_against_role_profile(input.role_profile)
        {
            return CompletionVerdict::Rejected {
                reason: format!("invalid phase policy envelope: {err}"),
            };
        }

        if input.proposal.ticket_id != input.ticket.id {
            return CompletionVerdict::Rejected {
                reason: format!(
                    "proposal ticket {} does not match {}",
                    input.proposal.ticket_id, input.ticket.id
                ),
            };
        }
        if input.proposal.role != input.ticket.role {
            return CompletionVerdict::Rejected {
                reason: format!(
                    "proposal role {} does not match ticket role {}",
                    input.proposal.role, input.ticket.role
                ),
            };
        }
        if input.proposal.ticket_revision != input.ticket.revision {
            return CompletionVerdict::Rejected {
                reason: format!(
                    "stale proposal ticket revision {} != expected {}",
                    input.proposal.ticket_revision, input.ticket.revision
                ),
            };
        }
        if &input.proposal.candidate_sha != input.expected_candidate_sha {
            return CompletionVerdict::Rejected {
                reason: format!(
                    "proposal candidate_sha {} != expected {}",
                    input.proposal.candidate_sha, input.expected_candidate_sha
                ),
            };
        }

        // Reject protected paths and any path outside ticket + role write scope immediately.
        for path in &input.proposal.changed_paths {
            let p_str = path.as_str();
            if DefaultPolicyEngine::is_protected_path(p_str) {
                return CompletionVerdict::Rejected {
                    reason: format!("proposal modified protected path '{p_str}'"),
                };
            }
            let in_ticket_scope = input
                .ticket
                .scope
                .write_paths
                .iter()
                .any(|glob| glob.matches(p_str));
            let in_role_scope = input.role_profile.allowed_write_globs.is_empty()
                || input
                    .role_profile
                    .allowed_write_globs
                    .iter()
                    .any(|glob| glob.matches(p_str));
            if !in_ticket_scope || !in_role_scope {
                return CompletionVerdict::Rejected {
                    reason: format!(
                        "proposal path '{p_str}' escapes authorized scope for {} ({})",
                        input.ticket.id, input.ticket.role
                    ),
                };
            }
        }

        let mut missing = Vec::new();
        if input.proposal.summary.trim().is_empty() {
            missing.push("non-empty completion summary".into());
        }
        if matches!(
            input.ticket.role,
            Role::BackEnd | Role::FrontEnd | Role::Testing
        ) && input.proposal.changed_paths.is_empty()
        {
            missing.push("at least one scoped changed_path".into());
        }
        if input.proposal.artifact_hashes.is_empty() {
            missing.push("at least one SHA-256 verified artifact".into());
        }
        for req_ac in &input.ticket.acceptance_ids {
            if !input.proposal.claimed_acceptance_ids.contains(req_ac) {
                missing.push(format!("acceptance criterion coverage for {req_ac}"));
            }
        }
        if !missing.is_empty() {
            return CompletionVerdict::Incomplete { missing };
        }

        // Verify cryptographic SHA-256 integrity of every referenced artifact in LocalArtifactStore.
        for (art_id, expected_sha) in &input.proposal.artifact_hashes {
            match poll_immediate(input.artifacts.get_bytes(input.project_id, art_id)) {
                Ok(bytes) => {
                    let actual_sha = Sha256Digest::from_bytes(&bytes);
                    if &actual_sha != expected_sha {
                        return CompletionVerdict::Rejected {
                            reason: format!(
                                "artifact {art_id} hash mismatch: proposal={}, store={actual_sha}",
                                expected_sha
                            ),
                        };
                    }
                }
                Err(err) => {
                    return CompletionVerdict::Rejected {
                        reason: format!("artifact {art_id} verification failed: {err}"),
                    };
                }
            }
        }

        // Verify independent test execution strictly against expected_candidate_sha.
        let matching_verifs: Vec<&VerificationResult> = input
            .recorded_verifications
            .iter()
            .filter(|v| {
                v.ticket_id == input.ticket.id
                    && &v.git_sha == input.expected_candidate_sha
                    && v.invalidated_by_sha.is_none()
            })
            .collect();

        if matching_verifs.is_empty() {
            return CompletionVerdict::Rejected {
                reason: format!(
                    "no valid VerificationResult recorded for {} at candidate_sha {}",
                    input.ticket.id, input.expected_candidate_sha
                ),
            };
        }

        let failing: Vec<String> = matching_verifs
            .iter()
            .filter(|v| !v.passed)
            .map(|v| format!("profile '{}' exited with {}", v.profile, v.exit_code))
            .collect();
        if !failing.is_empty() {
            let iter = repair_tracker.record_failure(&input.ticket.id, input.ticket.role);
            let max_iterations = input.phase_profile.max_repair_iterations;
            if iter <= max_iterations {
                return CompletionVerdict::NeedsRepair {
                    reasons: failing,
                    iteration: iter,
                    max_iterations,
                };
            }
            return CompletionVerdict::Rejected {
                reason: format!(
                    "repair loop budget exhausted ({iter} > {max_iterations}): {}",
                    failing.join("; ")
                ),
            };
        }

        if let Some(ref req_prof) = input.phase_profile.verification_profile
            && !matching_verifs
                .iter()
                .any(|v| v.passed && v.profile == *req_prof)
        {
            return CompletionVerdict::Rejected {
                reason: format!(
                    "missing passing verification for required profile '{req_prof}' at {}",
                    input.expected_candidate_sha
                ),
            };
        }

        let evidence_payload = json!({
            "ticket_id": input.ticket.id,
            "ticket_revision": input.ticket.revision,
            "candidate_sha": input.expected_candidate_sha,
            "artifacts": input.proposal.artifact_hashes,
            "verifications": matching_verifs
                .iter()
                .map(|v| (&v.profile, v.exit_code, &v.log_artifact_id))
                .collect::<Vec<_>>(),
        });
        let evidence_digest =
            Sha256Digest::from_bytes(&serde_json::to_vec(&evidence_payload).unwrap_or_default());

        CompletionVerdict::Accepted { evidence_digest }
    }
}

/// Typed inter-role handoff bound strictly to ticket revision, base SHA, and contract digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredRoleHandoff {
    pub from_role: Role,
    pub to_role: Role,
    pub ticket_id: TicketId,
    pub ticket_revision: u32,
    pub base_sha: GitSha,
    pub contract_digest: Sha256Digest,
    pub changed_paths: Vec<SafePathPattern>,
    pub produced_artifacts: Vec<ArtifactId>,
    pub summary: String,
}

impl StructuredRoleHandoff {
    pub fn validate_freshness(
        &self,
        expected_ticket_revision: u32,
        expected_contract_digest: &Sha256Digest,
        expected_base_sha: &GitSha,
    ) -> Result<()> {
        if self.ticket_revision != expected_ticket_revision {
            return Err(HarnessError::StateConflict(format!(
                "stale handoff ticket revision for {}: handoff={}, expected={expected_ticket_revision}",
                self.ticket_id, self.ticket_revision
            )));
        }
        if &self.contract_digest != expected_contract_digest {
            return Err(HarnessError::StateConflict(format!(
                "contract digest drift on handoff from {} to {} for {}",
                self.from_role, self.to_role, self.ticket_id
            )));
        }
        if &self.base_sha != expected_base_sha {
            return Err(HarnessError::StateConflict(format!(
                "base SHA drift on handoff for {}: handoff={}, expected={expected_base_sha}",
                self.ticket_id, self.base_sha
            )));
        }
        Ok(())
    }
}
