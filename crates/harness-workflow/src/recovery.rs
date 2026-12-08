use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use chrono::Utc;
use harness_core::{
    ApprovalId, ApprovalRecord, DefectReport, GitSha, HarnessError, LeaseId, OperationId,
    PlanRevision, ProjectId, Result, Role, RunId, TicketId, TicketStatus,
};
use harness_store::{OutboxStatus, SqliteStore};
use serde::{Deserialize, Serialize};

pub const MAX_REPAIR_ATTEMPTS: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum RepairDecision {
    RequeuedForOwner {
        ticket_id: TicketId,
        owner_role: Role,
        attempt: u32,
        max_attempts: u32,
    },
    EscalatedToOperator {
        ticket_id: TicketId,
        attempts: u32,
        reason: String,
    },
}

/// Bounded defect-to-owner rework tracker preventing infinite agent repair loops.
#[derive(Debug, Default, Clone)]
pub struct RepairLoopTracker {
    attempts: BTreeMap<TicketId, u32>,
}

impl RepairLoopTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attempts_for(&self, ticket_id: &TicketId) -> u32 {
        self.attempts.get(ticket_id).copied().unwrap_or(0)
    }

    pub fn record_defect_and_decide(
        &mut self,
        store: &SqliteStore,
        project_id: &ProjectId,
        defect: &DefectReport,
    ) -> Result<RepairDecision> {
        if !matches!(defect.responsible_role, Role::BackEnd | Role::FrontEnd) {
            return Err(HarnessError::PolicyDenied(format!(
                "defect owner must be BackEnd or FrontEnd, got {}",
                defect.responsible_role
            )));
        }

        let ticket = store.get_ticket(project_id, &defect.ticket_id)?;
        let next_attempt = self.attempts_for(&defect.ticket_id) + 1;
        self.attempts.insert(defect.ticket_id.clone(), next_attempt);

        if next_attempt <= MAX_REPAIR_ATTEMPTS {
            if matches!(
                ticket.status,
                TicketStatus::Blocked
                    | TicketStatus::Failed
                    | TicketStatus::Running
                    | TicketStatus::Testing
            ) {
                store.transition_ticket_cas(
                    project_id,
                    &defect.ticket_id,
                    ticket.revision,
                    TicketStatus::Queued,
                )?;
            }
            Ok(RepairDecision::RequeuedForOwner {
                ticket_id: defect.ticket_id.clone(),
                owner_role: defect.responsible_role,
                attempt: next_attempt,
                max_attempts: MAX_REPAIR_ATTEMPTS,
            })
        } else {
            if !matches!(ticket.status, TicketStatus::Blocked | TicketStatus::Failed) {
                store.transition_ticket_cas(
                    project_id,
                    &defect.ticket_id,
                    ticket.revision,
                    TicketStatus::Blocked,
                )?;
            }
            Ok(RepairDecision::EscalatedToOperator {
                ticket_id: defect.ticket_id.clone(),
                attempts: next_attempt,
                reason: format!(
                    "repair cap ({MAX_REPAIR_ATTEMPTS}) exceeded on defect {}: {}",
                    defect.id, defect.summary
                ),
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashRecoveryReport {
    pub released_leases: Vec<LeaseId>,
    pub remaining_active_leases: Vec<LeaseId>,
    pub pending_outbox_ops: Vec<(OperationId, TicketId, OutboxStatus)>,
    pub invalidated_gates: usize,
    pub stale_approvals: Vec<ApprovalId>,
    pub stale_policy_runs: Vec<RunId>,
    pub worktrees_pruned: bool,
}

/// Reconciles SQLite leases, orphaned worktrees, outbox operations, SHA-bound QA gates,
/// stale approvals, and policy revisions after a crash or process restart.
pub fn reconcile_after_crash(
    store: &SqliteStore,
    repo_root: &Path,
    project_id: &ProjectId,
    plan: &PlanRevision,
    current_head_sha: &GitSha,
    active_policy_revision: u32,
    dead_run_ids: &[RunId],
) -> Result<CrashRecoveryReport> {
    let now = Utc::now();
    let mut released_leases = Vec::new();
    let mut remaining_active_leases = Vec::new();

    for lease in store.list_active_leases(project_id)? {
        if lease.expires_at < now || dead_run_ids.contains(&lease.run_id) {
            store.release_lease(project_id, &lease.id)?;
            released_leases.push(lease.id);
        } else {
            remaining_active_leases.push(lease.id);
        }
    }

    let worktrees_pruned = Command::new("git")
        .args(["worktree", "prune"])
        .current_dir(repo_root)
        .status()
        .is_ok_and(|s| s.success());

    let mut pending_outbox_ops = Vec::new();
    for op in store.list_outbox_ops(project_id, &plan.plan_id)? {
        if op.status != OutboxStatus::Succeeded {
            pending_outbox_ops.push((op.id, op.ticket_id, op.status));
        }
    }

    let mut invalidated_gates = 0usize;
    for t in &plan.tickets {
        invalidated_gates +=
            store.invalidate_gates_for_sha_change(project_id, &t.id, current_head_sha)?;
    }

    let mut stale_approvals = Vec::new();
    for apr in store.list_approvals(project_id)? {
        if apr.consumed_at.is_none() && is_approval_stale(&apr, plan, now) {
            stale_approvals.push(apr.id);
        }
    }

    let mut stale_policy_runs = Vec::new();
    for run in store.list_runs(project_id)? {
        if run.policy_revision != active_policy_revision
            && matches!(
                run.status,
                harness_core::RunStatus::Pending
                    | harness_core::RunStatus::Running
                    | harness_core::RunStatus::Paused
            )
        {
            stale_policy_runs.push(run.id);
        }
    }

    Ok(CrashRecoveryReport {
        released_leases,
        remaining_active_leases,
        pending_outbox_ops,
        invalidated_gates,
        stale_approvals,
        stale_policy_runs,
        worktrees_pruned,
    })
}

fn is_approval_stale(
    apr: &ApprovalRecord,
    plan: &PlanRevision,
    now: chrono::DateTime<Utc>,
) -> bool {
    apr.expires_at < now
        || apr.plan_id.as_ref() != Some(&plan.plan_id)
        || apr.plan_revision != Some(plan.revision)
        || apr.canonical_arg_digest != plan.digest
}

/// Validates that an approval is still fresh and valid for resuming an operation against `plan`.
pub fn validate_resume_approval(approval: &ApprovalRecord, plan: &PlanRevision) -> Result<()> {
    if approval.consumed_at.is_some() {
        return Err(HarnessError::ApprovalRequired(format!(
            "approval {} was already consumed; fresh operator re-approval required",
            approval.id
        )));
    }
    if is_approval_stale(approval, plan, Utc::now()) {
        return Err(HarnessError::ApprovalRequired(format!(
            "approval {} is stale (expired or bound to a different plan revision/digest); re-approval required",
            approval.id
        )));
    }
    Ok(())
}
