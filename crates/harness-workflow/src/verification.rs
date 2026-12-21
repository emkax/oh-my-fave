use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;
use harness_core::{
    AcceptanceId, ArtifactId, ArtifactStore, BoxFuture, CURRENT_SCHEMA_VERSION, DefectId,
    DefectReport, DefectSeverity, EvidenceKind, GitSha, HarnessError, ProjectId,
    PutArtifactRequest, Result, Role, SessionId, Ticket, TicketId, TicketStatus,
    VerificationRequest, VerificationResult, VerificationRunner,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, SqliteStore};
use harness_workspace::{CommandBroker, CommandProfile, ExecutionBoundary, SessionIdentity};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::specialists::poll_immediate;

/// Independent trusted verification runner executing configured test profiles on an exact Git SHA.
#[derive(Clone)]
pub struct TrustedVerificationRunner {
    repo_root: PathBuf,
    state_root: PathBuf,
    store: SqliteStore,
    artifacts: LocalArtifactStore,
    policy: DefaultPolicyEngine,
    profiles: Vec<CommandProfile>,
    boundary: ExecutionBoundary,
    evidence_kind: EvidenceKind,
    extra_env_allow: Vec<(String, String)>,
    policy_revision: u32,
}

#[derive(Clone)]
pub struct TrustedVerificationConfig {
    pub repo_root: PathBuf,
    pub state_root: PathBuf,
    pub store: SqliteStore,
    pub artifacts: LocalArtifactStore,
    pub policy: DefaultPolicyEngine,
    pub profiles: Vec<CommandProfile>,
    pub boundary: ExecutionBoundary,
    pub evidence_kind: EvidenceKind,
    pub extra_env_allow: Vec<(String, String)>,
    pub policy_revision: u32,
}

impl TrustedVerificationRunner {
    pub fn new(cfg: TrustedVerificationConfig) -> Self {
        Self {
            repo_root: cfg.repo_root,
            state_root: cfg.state_root,
            store: cfg.store,
            artifacts: cfg.artifacts,
            policy: cfg.policy,
            profiles: cfg.profiles,
            boundary: cfg.boundary,
            evidence_kind: cfg.evidence_kind,
            extra_env_allow: cfg.extra_env_allow,
            policy_revision: cfg.policy_revision,
        }
    }

    pub fn verify_sync(&self, req: VerificationRequest) -> Result<VerificationResult> {
        if req.profiles.is_empty() {
            return Err(HarnessError::StateConflict(format!(
                "verification blocked for {}: no test profiles configured",
                req.ticket.id
            )));
        }

        // Reject missing profile definitions immediately (never pass without configured test suite).
        for p in &req.profiles {
            if !self.profiles.iter().any(|cfg| &cfg.name == p) {
                return Err(HarnessError::StateConflict(format!(
                    "verification blocked for {}: missing command profile '{p}'",
                    req.ticket.id
                )));
            }
        }

        let verif_wt = self.state_root.join("verif-worktrees").join(format!(
            "{}-{}",
            req.ticket.id,
            Uuid::new_v4().simple()
        ));
        if let Some(parent) = verif_wt.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| HarnessError::Io(format!("create verif parent: {e}")))?;
        }

        let wt_str = verif_wt.to_string_lossy().to_string();
        run_git_cmd(
            &self.repo_root,
            &["worktree", "add", "--detach", &wt_str, req.git_sha.as_str()],
        )?;
        let _cleanup = VerifWorktreeGuard {
            repo_root: self.repo_root.clone(),
            wt_path: verif_wt.clone(),
        };

        // Confirm exact SHA inside the clean verification worktree.
        let checked_sha = run_git_cmd(&verif_wt, &["rev-parse", "HEAD"])?;
        if checked_sha.trim() != req.git_sha.as_str() {
            return Err(HarnessError::StateConflict(format!(
                "verification SHA mismatch: expected {}, got {}",
                req.git_sha,
                checked_sha.trim()
            )));
        }

        let identity = SessionIdentity {
            project_id: req.project_id.clone(),
            run_id: req.run_id.clone(),
            session_id: SessionId::new(format!("sess-testing-{}", req.ticket.id))?,
            role: Role::Testing,
            ticket_id: Some(req.ticket.id.clone()),
            policy_revision: self.policy_revision,
        };
        let broker = CommandBroker::new(
            &verif_wt,
            &self.policy,
            identity,
            self.profiles.clone(),
            self.boundary.clone(),
        )?;

        let mut combined_log = format!(
            "ticket: {}\ncommit_sha: {}\nprofiles: {:?}\n",
            req.ticket.id, req.git_sha, req.profiles
        );
        let mut all_passed = true;
        let mut final_exit_code = 0i32;
        let mut defects = Vec::new();

        for profile_name in &req.profiles {
            let out = broker.run_profile(profile_name, &[], &self.extra_env_allow)?;
            combined_log.push_str(&format!(
                "\n=== PROFILE {profile_name} (exit={}, timed_out={}) ===\n--- STDOUT ---\n{}\n--- STDERR ---\n{}\n",
                out.exit_code, out.timed_out, out.stdout, out.stderr
            ));
            if out.timed_out || out.exit_code != 0 {
                all_passed = false;
                if final_exit_code == 0 {
                    final_exit_code = if out.timed_out { -1 } else { out.exit_code };
                }
                defects.push(DefectReport {
                    id: DefectId::new(format!(
                        "def-{}",
                        &Uuid::new_v4().simple().to_string()[..12]
                    ))?,
                    ticket_id: req.ticket.id.clone(),
                    responsible_role: req.ticket.role,
                    severity: DefectSeverity::High,
                    summary: format!(
                        "Independent verification profile '{profile_name}' failed on {}",
                        req.git_sha
                    ),
                    reproduction: format!(
                        "Run profile '{profile_name}' at SHA {} (exit {})",
                        req.git_sha, out.exit_code
                    ),
                    acceptance_id: req.ticket.acceptance_ids.first().cloned(),
                });
            }
        }

        let log_rel = format!(
            "verification/{}/{}-{}.log",
            req.run_id.as_str(),
            req.ticket.id.as_str(),
            &req.git_sha.as_str()[..8]
        );
        let log_art = poll_immediate(self.artifacts.put_bytes(PutArtifactRequest {
            project_id: &req.project_id,
            owner_role: Role::Testing,
            run_id: &req.run_id,
            relative_path: &log_rel,
            media_type: "text/plain",
            provenance: "trusted-verification-runner",
            bytes: combined_log.as_bytes(),
        }))?;

        let result = VerificationResult {
            schema_version: CURRENT_SCHEMA_VERSION,
            ticket_id: req.ticket.id.clone(),
            run_id: req.run_id,
            git_sha: req.git_sha,
            profile: req.profiles.join(","),
            exit_code: final_exit_code,
            log_artifact_id: log_art.id,
            passed: all_passed,
            evidence_kind: self.evidence_kind,
            invalidated_by_sha: None,
            defects,
            recorded_at: Utc::now(),
        };

        let gate_id = format!(
            "gate-{}-{}",
            req.ticket.id.as_str(),
            &Uuid::new_v4().simple().to_string()[..12]
        );
        self.store
            .save_gate_result(&gate_id, &req.project_id, &result)?;

        Ok(result)
    }
}

impl VerificationRunner for TrustedVerificationRunner {
    fn run_verification(&self, req: VerificationRequest) -> BoxFuture<'_, VerificationResult> {
        Box::pin(async move { self.verify_sync(req) })
    }
}

struct VerifWorktreeGuard {
    repo_root: PathBuf,
    wt_path: PathBuf,
}

impl Drop for VerifWorktreeGuard {
    fn drop(&mut self) {
        let wt_str = self.wt_path.to_string_lossy().to_string();
        let _ = run_git_cmd(&self.repo_root, &["worktree", "remove", "--force", &wt_str]);
        let _ = run_git_cmd(&self.repo_root, &["worktree", "prune"]);
    }
}

/// Deterministic folder-structure compliance audit for a worktree or integrated SHA.
/// Enforces per-folder `.md` guides, non-empty content, and valid relative links.
pub fn verify_folder_structure_gate(
    worktree_root: &Path,
    role_filter: Option<Role>,
) -> Result<harness_context::StructureAuditReport> {
    let opts = harness_context::FolderScanOptions::default();
    let index = harness_context::FolderStructureIndex::scan(worktree_root, &opts)?;
    Ok(index.audit(role_filter))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateVerdict {
    Passed,
    Failed,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceVerificationRecord {
    pub acceptance_id: AcceptanceId,
    pub verdict: GateVerdict,
    pub git_sha: GitSha,
    pub log_artifact_id: Option<ArtifactId>,
    pub reason: String,
}

/// Evaluates ticket gates purely from durable verification store + content-addressed logs,
/// explicitly rejecting unverified agent prose claims.
pub struct TestingRunner;

impl TestingRunner {
    /// Verifies a ticket strictly against persisted `VerificationResult` + log artifact integrity
    /// on `expected_sha`. Any `agent_prose_claim` is treated as untrusted non-evidence.
    pub fn certify_ticket_on_sha(
        store: &SqliteStore,
        artifacts: &LocalArtifactStore,
        project_id: &ProjectId,
        ticket: &Ticket,
        expected_sha: &GitSha,
        _untrusted_agent_prose_claim: Option<&str>,
    ) -> Result<Vec<AcceptanceVerificationRecord>> {
        let rows = store.list_gate_results(project_id, &ticket.id)?;
        let active_matching: Vec<&VerificationResult> = rows
            .iter()
            .filter(|(vr, inv)| vr.git_sha == *expected_sha && inv.is_none())
            .map(|(vr, _)| vr)
            .collect();

        let Some(latest) = active_matching.last().copied() else {
            return Err(HarnessError::StateConflict(format!(
                "no valid non-invalidated verification gate exists for {} on SHA {}; agent prose cannot pass QA",
                ticket.id, expected_sha
            )));
        };

        // Verify content-addressed log artifact exists & integrity matches SHA-256.
        let _log_bytes = poll_immediate(artifacts.get_bytes(project_id, &latest.log_artifact_id))?;

        if !latest.passed || latest.exit_code != 0 {
            return Err(HarnessError::Validation(format!(
                "gate for {} on SHA {} failed (exit {}); defects={}",
                ticket.id,
                expected_sha,
                latest.exit_code,
                latest.defects.len()
            )));
        }

        let mut records = Vec::with_capacity(ticket.acceptance_ids.len());
        for ac in &ticket.acceptance_ids {
            records.push(AcceptanceVerificationRecord {
                acceptance_id: ac.clone(),
                verdict: GateVerdict::Passed,
                git_sha: expected_sha.clone(),
                log_artifact_id: Some(latest.log_artifact_id.clone()),
                reason: format!("verified by profile '{}' (exit 0)", latest.profile),
            });
        }
        Ok(records)
    }

    /// Invalidates stale SHA gates, transitions ticket through `Testing`, and routes pass/fail.
    pub fn verify_and_transition_ticket(
        runner: &TrustedVerificationRunner,
        store: &SqliteStore,
        req: VerificationRequest,
    ) -> Result<(Ticket, VerificationResult)> {
        let proj = req.project_id.clone();
        let tid = req.ticket.id.clone();
        let target_sha = req.git_sha.clone();

        // Invalidate any prior gates recorded against older commits.
        let _ = store.invalidate_gates_for_sha_change(&proj, &tid, &target_sha)?;

        let mut t = store.get_ticket(&proj, &tid)?;
        if t.status == TicketStatus::ImplementationReady {
            t = store.transition_ticket_cas(&proj, &tid, t.revision, TicketStatus::Testing)?;
        }
        if t.status != TicketStatus::Testing {
            return Err(HarnessError::StateConflict(format!(
                "ticket {tid} is {:?}, expected ImplementationReady or Testing",
                t.status
            )));
        }

        match runner.verify_sync(req) {
            Ok(vr) => {
                let next = if vr.passed {
                    TicketStatus::ReviewReady
                } else {
                    TicketStatus::Blocked
                };
                let updated = store.transition_ticket_cas(&proj, &tid, t.revision, next)?;
                Ok((updated, vr))
            }
            Err(err) => {
                let _ = store.transition_ticket_cas(&proj, &tid, t.revision, TicketStatus::Blocked);
                Err(err)
            }
        }
    }

    /// Maps missing or empty verification suites explicitly as Blocked records.
    pub fn blocked_matrix(
        ticket_id: &TicketId,
        acceptance_ids: &[AcceptanceId],
        git_sha: &GitSha,
        reason: &str,
    ) -> Vec<AcceptanceVerificationRecord> {
        acceptance_ids
            .iter()
            .map(|ac| AcceptanceVerificationRecord {
                acceptance_id: ac.clone(),
                verdict: GateVerdict::Blocked,
                git_sha: git_sha.clone(),
                log_artifact_id: None,
                reason: format!("ticket {ticket_id}: {reason}"),
            })
            .collect()
    }
}

fn run_git_cmd(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| HarnessError::Io(format!("git {:?}: {e}", args)))?;
    if !out.status.success() {
        return Err(HarnessError::Runtime(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}
