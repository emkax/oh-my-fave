use std::path::{Path, PathBuf};
use std::process::Command;

use harness_core::{
    ArtifactId, ArtifactStore, GitSha, HandoffOutcome, HarnessError, PlanId, PlanRevision,
    PlanStatus, ProjectId, PutArtifactRequest, Result, Role, RunId, SafePathPattern, TicketId,
    VerificationRequest, VerificationResult,
};
use harness_github::{DraftPrSummary, GitHubOutboxPublisher, GitHubTransport};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, SqliteStore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::specialists::{SpecialistRunOutcome, poll_immediate};
use crate::verification::TrustedVerificationRunner;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPrPreview {
    pub title: String,
    pub head_branch: String,
    pub base_branch: String,
    pub commit_sha: GitSha,
    pub approved_externally: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPackage {
    pub project_id: ProjectId,
    pub plan_id: PlanId,
    pub plan_revision: u32,
    pub run_id: RunId,
    pub base_sha: GitSha,
    pub integration_sha: GitSha,
    pub integration_branch: String,
    pub included_tickets: Vec<TicketId>,
    pub changed_files: Vec<String>,
    pub gate_passed: bool,
    pub gate_log_artifact_id: ArtifactId,
    pub draft_pr_preview: DraftPrPreview,
    pub draft_pr: Option<DraftPrSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IntegrationOutcome {
    ReviewReady {
        package: Box<ReviewPackage>,
        package_artifact_id: ArtifactId,
        verification: VerificationResult,
    },
    ConflictBlocked {
        integration_branch: String,
        blocking_ticket_id: TicketId,
        conflicting_files: Vec<String>,
        message: String,
    },
    VerificationFailed {
        integration_sha: GitSha,
        integration_branch: String,
        verification: VerificationResult,
        package_artifact_id: ArtifactId,
    },
}

pub enum DraftPrTarget<'a, T: GitHubTransport> {
    LocalPreviewOnly {
        base_branch: String,
    },
    ApprovedGitHub {
        publisher: &'a GitHubOutboxPublisher<T>,
        approval: &'a harness_core::ApprovalRecord,
        base_branch: String,
    },
}

pub struct IntegrationRequest<'a> {
    pub repo_root: &'a Path,
    pub state_root: &'a Path,
    pub store: &'a SqliteStore,
    pub artifacts: &'a LocalArtifactStore,
    pub verification_runner: &'a TrustedVerificationRunner,
    pub plan: &'a PlanRevision,
    pub run_id: &'a RunId,
    pub base_sha: &'a GitSha,
    pub specialist_outcomes: &'a [SpecialistRunOutcome],
    pub verification_profiles: Vec<String>,
}

pub struct IntegrationCoordinator;

impl IntegrationCoordinator {
    /// Integrates completed specialist branches onto a dedicated staging branch in an isolated
    /// worktree (leaving primary checkout untouched), audits diffs against approved scopes, runs
    /// independent QA on the integrated SHA, and emits a persisted `ReviewPackage` (and optional
    /// approval-gated draft PR). Never pushes or merges PRs.
    pub async fn integrate<T: GitHubTransport>(
        req: IntegrationRequest<'_>,
        draft_pr_target: DraftPrTarget<'_, T>,
    ) -> Result<IntegrationOutcome> {
        if req.plan.status != PlanStatus::Approved {
            return Err(HarnessError::StateConflict(format!(
                "plan {} rev {} is {:?}; integration requires Approved plan",
                req.plan.plan_id, req.plan.revision, req.plan.status
            )));
        }
        if req.specialist_outcomes.is_empty() {
            return Err(HarnessError::Validation(
                "integration requires at least one specialist outcome".into(),
            ));
        }

        let staging_branch = format!("harness/integration/{}", sanitize_slug(req.run_id.as_str()));
        let staging_wt = req.state_root.join("integration-worktrees").join(format!(
            "{}-{}",
            req.run_id.as_str(),
            Uuid::new_v4().simple()
        ));
        if let Some(parent) = staging_wt.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| HarnessError::Io(format!("create staging parent: {e}")))?;
        }

        let wt_str = staging_wt.to_string_lossy().to_string();
        git_cmd(
            req.repo_root,
            &[
                "worktree",
                "add",
                "-B",
                &staging_branch,
                &wt_str,
                req.base_sha.as_str(),
            ],
        )?;
        let _cleanup = StagingWorktreeGuard {
            repo_root: req.repo_root.to_path_buf(),
            wt_path: staging_wt.clone(),
        };

        // Order outcomes deterministically by ticket order / TicketId.
        let mut ordered: Vec<&SpecialistRunOutcome> = req
            .specialist_outcomes
            .iter()
            .filter(|o| o.handoff.outcome == HandoffOutcome::ReadyForIntegration)
            .collect();
        ordered.sort_by(|a, b| a.ticket.id.cmp(&b.ticket.id));

        if ordered.is_empty() {
            return Err(HarnessError::StateConflict(
                "no ReadyForIntegration specialist outcomes to integrate".into(),
            ));
        }

        let mut included_tickets = Vec::new();
        for outcome in &ordered {
            let merge = Command::new("git")
                .args([
                    "-c",
                    "user.name=Harness Integrator",
                    "-c",
                    "user.email=integrator@harness.local",
                    "merge",
                    "--no-ff",
                    "-m",
                    &format!("integrate({}): {}", outcome.ticket.id, outcome.branch_name),
                    outcome.commit_sha.as_str(),
                ])
                .current_dir(&staging_wt)
                .output()
                .map_err(|e| HarnessError::Io(format!("git merge: {e}")))?;

            if !merge.status.success() {
                let unmerged = git_cmd(&staging_wt, &["diff", "--name-only", "--diff-filter=U"])
                    .unwrap_or_default();
                let conflicting_files: Vec<String> = unmerged
                    .lines()
                    .map(|s| s.trim().replace('\\', "/"))
                    .filter(|s| !s.is_empty())
                    .collect();
                let _ = Command::new("git")
                    .args(["merge", "--abort"])
                    .current_dir(&staging_wt)
                    .status();
                return Ok(IntegrationOutcome::ConflictBlocked {
                    integration_branch: staging_branch,
                    blocking_ticket_id: outcome.ticket.id.clone(),
                    conflicting_files,
                    message: format!(
                        "merge conflict integrating {} ({})",
                        outcome.ticket.id, outcome.branch_name
                    ),
                });
            }
            included_tickets.push(outcome.ticket.id.clone());
        }

        let integration_sha = GitSha::new(git_cmd(&staging_wt, &["rev-parse", "HEAD"])?.trim())?;

        // Audit integrated diff against union of approved ticket write scopes and protected paths.
        let diff_raw = git_cmd(
            &staging_wt,
            &[
                "diff",
                "--name-only",
                req.base_sha.as_str(),
                integration_sha.as_str(),
            ],
        )?;
        let changed_files: Vec<String> = diff_raw
            .lines()
            .map(|l| l.trim().replace('\\', "/"))
            .filter(|l| !l.is_empty())
            .collect();

        let union_globs: Vec<&SafePathPattern> = ordered
            .iter()
            .flat_map(|o| o.ticket.scope.write_paths.iter())
            .collect();
        for path in &changed_files {
            if DefaultPolicyEngine::is_protected_path(path) {
                return Err(HarnessError::PolicyDenied(format!(
                    "integration diff touched protected path '{path}'"
                )));
            }
            let allowed = union_globs.iter().any(|g| glob_allows(g, path));
            if !allowed {
                return Err(HarnessError::PolicyDenied(format!(
                    "integration diff modified out-of-scope file '{path}'"
                )));
            }
        }

        // Release staging worktree before independent QA checks out integration_sha cleanly.
        drop(_cleanup);

        // Invalidate stale gates across included tickets if integration created a new SHA, then verify exact integration SHA.
        for tid in &included_tickets {
            let _ = req.store.invalidate_gates_for_sha_change(
                &req.plan.project_id,
                tid,
                &integration_sha,
            )?;
        }

        let primary_ticket = ordered[0].ticket.clone();
        let verification = req.verification_runner.verify_sync(VerificationRequest {
            project_id: req.plan.project_id.clone(),
            run_id: req.run_id.clone(),
            ticket: primary_ticket,
            git_sha: integration_sha.clone(),
            worktree_path: staging_wt.to_string_lossy().into_owned(),
            profiles: req.verification_profiles,
            handoff: Some(ordered[0].handoff.clone()),
        })?;

        let base_branch = match &draft_pr_target {
            DraftPrTarget::LocalPreviewOnly { base_branch }
            | DraftPrTarget::ApprovedGitHub { base_branch, .. } => base_branch.clone(),
        };

        let preview = DraftPrPreview {
            title: format!(
                "[Draft] {} rev {} ({})",
                req.plan.plan_id,
                req.plan.revision,
                &integration_sha.as_str()[..8]
            ),
            head_branch: staging_branch.clone(),
            base_branch: base_branch.clone(),
            commit_sha: integration_sha.clone(),
            approved_externally: matches!(draft_pr_target, DraftPrTarget::ApprovedGitHub { .. }),
        };

        let draft_pr = if verification.passed {
            match draft_pr_target {
                DraftPrTarget::LocalPreviewOnly { .. } => None,
                DraftPrTarget::ApprovedGitHub {
                    publisher,
                    approval,
                    base_branch,
                } => {
                    let body = format!(
                        "Integrated SHA: `{}`\nTickets: {}\nGate Log: `{}`\n",
                        integration_sha,
                        included_tickets
                            .iter()
                            .map(|t| t.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        verification.log_artifact_id
                    );
                    let pr = publisher
                        .create_draft_pr(
                            req.plan,
                            approval,
                            &staging_branch,
                            &base_branch,
                            &preview.title,
                            &body,
                        )
                        .await?;
                    Some(pr)
                }
            }
        } else {
            None
        };

        let package = ReviewPackage {
            project_id: req.plan.project_id.clone(),
            plan_id: req.plan.plan_id.clone(),
            plan_revision: req.plan.revision,
            run_id: req.run_id.clone(),
            base_sha: req.base_sha.clone(),
            integration_sha: integration_sha.clone(),
            integration_branch: staging_branch.clone(),
            included_tickets,
            changed_files,
            gate_passed: verification.passed,
            gate_log_artifact_id: verification.log_artifact_id.clone(),
            draft_pr_preview: preview,
            draft_pr,
        };

        let pkg_bytes = serde_json::to_vec_pretty(&package)
            .map_err(|e| HarnessError::Validation(format!("serialize ReviewPackage: {e}")))?;
        let pkg_art = poll_immediate(req.artifacts.put_bytes(PutArtifactRequest {
            project_id: &req.plan.project_id,
            owner_role: Role::GodMode,
            run_id: req.run_id,
            relative_path: &format!("review/{}/review-package.json", req.run_id.as_str()),
            media_type: "application/json",
            provenance: "integration-coordinator",
            bytes: &pkg_bytes,
        }))?;

        if verification.passed {
            Ok(IntegrationOutcome::ReviewReady {
                package: Box::new(package),
                package_artifact_id: pkg_art.id,
                verification,
            })
        } else {
            Ok(IntegrationOutcome::VerificationFailed {
                integration_sha,
                integration_branch: staging_branch,
                verification,
                package_artifact_id: pkg_art.id,
            })
        }
    }
}

struct StagingWorktreeGuard {
    repo_root: PathBuf,
    wt_path: PathBuf,
}

impl Drop for StagingWorktreeGuard {
    fn drop(&mut self) {
        let wt_str = self.wt_path.to_string_lossy().to_string();
        let _ = git_cmd(&self.repo_root, &["worktree", "remove", "--force", &wt_str]);
        let _ = git_cmd(&self.repo_root, &["worktree", "prune"]);
    }
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn glob_allows(glob: &SafePathPattern, path: &str) -> bool {
    if glob.matches(path) {
        return true;
    }
    if let Some(prefix) = glob.as_str().strip_suffix("/**") {
        path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    } else {
        false
    }
}

fn git_cmd(cwd: &Path, args: &[&str]) -> Result<String> {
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
