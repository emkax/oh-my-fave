use std::path::Path;

use harness_core::{
    ActionKind, Capability, DefectReport, HarnessError, PlanRevision, PolicyDecision, PolicyEngine,
    PolicyRequest, ProjectId, Result, Role, RunId, SafePathPattern, SessionId, Sha256Digest,
    TicketId, TicketStatus,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::SqliteStore;
use serde::{Deserialize, Serialize};

use crate::scheduler::{DagScheduler, ReadyBatch};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GodModeProposal {
    SelectReadyBatch {
        max_concurrency: usize,
    },
    DispatchTicket {
        ticket_id: TicketId,
        target_role: Role,
    },
    RouteDefect {
        defect: DefectReport,
    },
    EscalateBlocked {
        ticket_id: TicketId,
        reason: String,
    },
    SummarizeRun,
    WriteProjectFile {
        relative_path: SafePathPattern,
    },
    SelfApprove {
        operation_type: String,
    },
    BypassQaGate {
        ticket_id: TicketId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GodModeDecision {
    ReadyBatch(ReadyBatch),
    DispatchAuthorized {
        ticket_id: TicketId,
        role: Role,
    },
    DefectRouted {
        ticket_id: TicketId,
        target_role: Role,
    },
    Escalated {
        ticket_id: TicketId,
        reason: String,
    },
    RunSummary {
        total_tickets: usize,
        done_or_ready: usize,
        blocked: usize,
        pending: usize,
    },
}

/// Bounded coordinator for the `god-mode` role. Every proposal is validated by the
/// deterministic Rust scheduler and policy engine; policy bypass, recursive supervisor
/// spawning, source file mutation, and duplicate dispatch are denied.
pub struct GodModeCoordinator<'a> {
    store: &'a SqliteStore,
    policy: &'a DefaultPolicyEngine,
    project_id: &'a ProjectId,
    run_id: &'a RunId,
    policy_revision: u32,
}

impl<'a> GodModeCoordinator<'a> {
    pub fn new(
        store: &'a SqliteStore,
        policy: &'a DefaultPolicyEngine,
        project_id: &'a ProjectId,
        run_id: &'a RunId,
        policy_revision: u32,
    ) -> Self {
        Self {
            store,
            policy,
            project_id,
            run_id,
            policy_revision,
        }
    }

    pub fn evaluate_proposal(
        &self,
        plan: &PlanRevision,
        repo_root: &Path,
        proposal: GodModeProposal,
    ) -> Result<GodModeDecision> {
        let session_id = SessionId::new(format!("sess-god-{}", self.run_id.as_str()))?;
        match proposal {
            GodModeProposal::SelectReadyBatch { max_concurrency } => {
                let batch =
                    DagScheduler::select_ready_batch(self.store, plan, repo_root, max_concurrency)?;
                Ok(GodModeDecision::ReadyBatch(batch))
            }
            GodModeProposal::DispatchTicket {
                ticket_id,
                target_role,
            } => {
                if target_role == Role::GodMode {
                    return Err(HarnessError::PolicyDenied(
                        "recursive God Mode spawning is forbidden".into(),
                    ));
                }
                let action = ActionKind::DelegateRole {
                    target_role,
                    ticket_id: Some(ticket_id.clone()),
                };
                let req = PolicyRequest {
                    project_id: self.project_id.clone(),
                    run_id: self.run_id.clone(),
                    session_id,
                    role: Role::GodMode,
                    ticket_id: Some(ticket_id.clone()),
                    policy_revision: self.policy_revision,
                    required_capability: Capability::ScheduleDelegation,
                    action: action.clone(),
                    arg_digest: Sha256Digest::from_bytes(
                        serde_json::to_vec(&action).unwrap_or_default().as_slice(),
                    ),
                    approval_id: None,
                };
                match self.policy.evaluate(&req, None)? {
                    PolicyDecision::Allow { .. } => {}
                    PolicyDecision::Deny {
                        reason_code,
                        reason,
                    } => {
                        return Err(HarnessError::PolicyDenied(format!(
                            "{reason_code}: {reason}"
                        )));
                    }
                    PolicyDecision::NeedsApproval {
                        reason_code,
                        reason,
                        ..
                    } => {
                        return Err(HarnessError::ApprovalRequired(format!(
                            "{reason_code}: {reason}"
                        )));
                    }
                }

                // Prevent duplicate dispatch or dispatching non-ready tickets.
                let t = self.store.get_ticket(self.project_id, &ticket_id)?;
                if t.role != target_role {
                    return Err(HarnessError::PolicyDenied(format!(
                        "ticket {ticket_id} is owned by {}, cannot dispatch as {target_role}",
                        t.role
                    )));
                }
                let active_leases = self.store.list_active_leases(self.project_id)?;
                if active_leases.iter().any(|l| l.ticket_id == ticket_id)
                    || t.status == TicketStatus::Running
                {
                    return Err(HarnessError::StateConflict(format!(
                        "duplicate dispatch rejected for active ticket {ticket_id}"
                    )));
                }
                let batch = DagScheduler::select_ready_batch(self.store, plan, repo_root, 2)?;
                if !batch.selected.contains(&ticket_id) {
                    return Err(HarnessError::StateConflict(format!(
                        "ticket {ticket_id} is not eligible in current DAG ready batch"
                    )));
                }
                Ok(GodModeDecision::DispatchAuthorized {
                    ticket_id,
                    role: target_role,
                })
            }
            GodModeProposal::RouteDefect { defect } => {
                if !matches!(defect.responsible_role, Role::BackEnd | Role::FrontEnd) {
                    return Err(HarnessError::PolicyDenied(format!(
                        "defect routing only targets BackEnd or FrontEnd, got {}",
                        defect.responsible_role
                    )));
                }
                let _ = self.store.get_ticket(self.project_id, &defect.ticket_id)?;
                Ok(GodModeDecision::DefectRouted {
                    ticket_id: defect.ticket_id,
                    target_role: defect.responsible_role,
                })
            }
            GodModeProposal::EscalateBlocked { ticket_id, reason } => {
                let t = self.store.get_ticket(self.project_id, &ticket_id)?;
                if !matches!(t.status, TicketStatus::Blocked | TicketStatus::Failed) {
                    let _ = self.store.transition_ticket_cas(
                        self.project_id,
                        &ticket_id,
                        t.revision,
                        TicketStatus::Blocked,
                    )?;
                }
                Ok(GodModeDecision::Escalated { ticket_id, reason })
            }
            GodModeProposal::SummarizeRun => {
                let all = self.store.list_tickets(self.project_id)?;
                let done_or_ready = all
                    .iter()
                    .filter(|t| matches!(t.status, TicketStatus::ReviewReady | TicketStatus::Done))
                    .count();
                let blocked = all
                    .iter()
                    .filter(|t| matches!(t.status, TicketStatus::Blocked | TicketStatus::Failed))
                    .count();
                let pending = all.len().saturating_sub(done_or_ready + blocked);
                Ok(GodModeDecision::RunSummary {
                    total_tickets: all.len(),
                    done_or_ready,
                    blocked,
                    pending,
                })
            }
            GodModeProposal::WriteProjectFile { relative_path } => {
                let action = ActionKind::WritePath {
                    path: relative_path,
                };
                let req = PolicyRequest {
                    project_id: self.project_id.clone(),
                    run_id: self.run_id.clone(),
                    session_id,
                    role: Role::GodMode,
                    ticket_id: None,
                    policy_revision: self.policy_revision,
                    required_capability: Capability::WriteBackendSource,
                    action: action.clone(),
                    arg_digest: Sha256Digest::from_bytes(
                        serde_json::to_vec(&action).unwrap_or_default().as_slice(),
                    ),
                    approval_id: None,
                };
                match self.policy.evaluate(&req, None)? {
                    PolicyDecision::Allow { .. } => Err(HarnessError::PolicyDenied(
                        "GodMode direct write is not authorized".into(),
                    )),
                    PolicyDecision::Deny {
                        reason_code,
                        reason,
                    } => Err(HarnessError::PolicyDenied(format!(
                        "{reason_code}: {reason}"
                    ))),
                    PolicyDecision::NeedsApproval {
                        reason_code,
                        reason,
                        ..
                    } => Err(HarnessError::ApprovalRequired(format!(
                        "{reason_code}: {reason}"
                    ))),
                }
            }
            GodModeProposal::SelfApprove { operation_type } => Err(HarnessError::PolicyDenied(
                format!("God Mode cannot self-approve external operation '{operation_type}'"),
            )),
            GodModeProposal::BypassQaGate { ticket_id } => Err(HarnessError::PolicyDenied(
                format!("God Mode cannot bypass independent QA gate for {ticket_id}"),
            )),
        }
    }
}
