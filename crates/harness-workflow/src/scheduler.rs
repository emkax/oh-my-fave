use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use harness_core::{
    HarnessError, PlanRevision, PlanStatus, Result, Role, Ticket, TicketId, TicketStatus,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, SqliteStore};
use harness_workspace::{CommandProfile, ExecutionBoundary, WorktreeManager, patterns_overlap};
use serde::{Deserialize, Serialize};

use crate::specialists::{
    BackendRunner, FrontendRunner, RoleAgentExecutor, SpecialistContext, SpecialistRunOutcome,
};

pub const DEFAULT_MAX_CONCURRENCY: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyBatch {
    pub selected: Vec<TicketId>,
    pub blocked_by_dependency: Vec<(TicketId, TicketId)>,
    pub waiting_on_contract: Vec<TicketId>,
    pub deferred_due_to_conflict_or_cap: Vec<TicketId>,
}

/// Deterministic dependency, contract, priority, and disjoint-scope DAG scheduler.
pub struct DagScheduler;

impl DagScheduler {
    /// Propagates failures/blocks from prerequisite tickets to downstream `Approved`/`Queued` children.
    pub fn propagate_blocked_dependents(
        store: &SqliteStore,
        plan: &PlanRevision,
    ) -> Result<Vec<(TicketId, TicketId)>> {
        if plan.status != PlanStatus::Approved {
            return Err(HarnessError::StateConflict(format!(
                "plan {} rev {} is {:?}, cannot schedule",
                plan.plan_id, plan.revision, plan.status
            )));
        }

        let tickets_vec = store.list_tickets(&plan.project_id)?;
        let by_id: BTreeMap<TicketId, Ticket> =
            tickets_vec.into_iter().map(|t| (t.id.clone(), t)).collect();
        let mut newly_blocked = Vec::new();

        for plan_tkt in &plan.tickets {
            let Some(curr) = by_id.get(&plan_tkt.id) else {
                continue;
            };
            if !matches!(
                curr.status,
                TicketStatus::Approved | TicketStatus::Queued | TicketStatus::ImplementationReady
            ) {
                continue;
            }
            for dep_id in &curr.dependencies {
                if let Some(dep) = by_id.get(dep_id)
                    && matches!(
                        dep.status,
                        TicketStatus::Blocked | TicketStatus::Failed | TicketStatus::Canceled
                    )
                {
                    if matches!(curr.status, TicketStatus::Approved | TicketStatus::Queued) {
                        store.transition_ticket_cas(
                            &plan.project_id,
                            &curr.id,
                            curr.revision,
                            TicketStatus::Blocked,
                        )?;
                    }
                    newly_blocked.push((curr.id.clone(), dep_id.clone()));
                    break;
                }
            }
        }
        Ok(newly_blocked)
    }

    /// Deterministically selects the next parallelizable ready batch honoring priorities,
    /// completed dependencies, agreed contracts, active leases, and disjoint write scopes.
    pub fn select_ready_batch(
        store: &SqliteStore,
        plan: &PlanRevision,
        repo_root: &Path,
        max_concurrency: usize,
    ) -> Result<ReadyBatch> {
        if plan.status != PlanStatus::Approved {
            return Err(HarnessError::StateConflict(format!(
                "plan {} rev {} is {:?}, cannot select ready tickets",
                plan.plan_id, plan.revision, plan.status
            )));
        }
        let cap = max_concurrency.clamp(1, DEFAULT_MAX_CONCURRENCY);

        let blocked_by_dependency = Self::propagate_blocked_dependents(store, plan)?;
        let tickets_vec = store.list_tickets(&plan.project_id)?;
        let by_id: BTreeMap<TicketId, Ticket> =
            tickets_vec.into_iter().map(|t| (t.id.clone(), t)).collect();
        let active_leases = store.list_active_leases(&plan.project_id)?;

        let active_ticket_ids: BTreeSet<&TicketId> =
            active_leases.iter().map(|l| &l.ticket_id).collect();
        let mut held_patterns: Vec<&harness_core::SafePathPattern> = active_leases
            .iter()
            .flat_map(|l| l.write_paths.iter())
            .collect();

        let mut candidates: Vec<&Ticket> = by_id
            .values()
            .filter(|t| matches!(t.status, TicketStatus::Approved | TicketStatus::Queued))
            .collect();
        candidates.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

        let mut selected = Vec::new();
        let mut waiting_on_contract = Vec::new();
        let mut deferred = Vec::new();

        for t in candidates {
            if active_ticket_ids.contains(&t.id) {
                deferred.push(t.id.clone());
                continue;
            }
            if t.role == Role::Testing {
                // Testing runs after integration, never alongside specialist implementation.
                continue;
            }
            let deps_satisfied = t.dependencies.iter().all(|dep_id| {
                by_id.get(dep_id).is_some_and(|d| {
                    matches!(
                        d.status,
                        TicketStatus::ImplementationReady
                            | TicketStatus::ReviewReady
                            | TicketStatus::Done
                    )
                })
            });
            if !deps_satisfied {
                continue;
            }

            // Contract gate: any declared contract_refs must exist in repo_root before dispatch.
            let contracts_ready = t
                .contract_refs
                .iter()
                .all(|rel| !rel.contains("..") && repo_root.join(rel).is_file());
            if !contracts_ready {
                waiting_on_contract.push(t.id.clone());
                continue;
            }

            if selected.len() >= cap {
                deferred.push(t.id.clone());
                continue;
            }

            let overlaps_held = t
                .scope
                .write_paths
                .iter()
                .any(|wp| held_patterns.iter().any(|hp| patterns_overlap(wp, hp)));
            if overlaps_held {
                deferred.push(t.id.clone());
                continue;
            }

            held_patterns.extend(t.scope.write_paths.iter());
            selected.push(t.id.clone());
        }

        Ok(ReadyBatch {
            selected,
            blocked_by_dependency,
            waiting_on_contract,
            deferred_due_to_conflict_or_cap: deferred,
        })
    }

    /// Executes a disjoint ready batch concurrently across bounded worker threads, returning
    /// deterministic outcomes sorted by `TicketId`.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_batch_parallel<B, F>(
        store: &SqliteStore,
        artifacts: &LocalArtifactStore,
        policy: &DefaultPolicyEngine,
        worktree_mgr: &WorktreeManager,
        boundary: &ExecutionBoundary,
        command_profiles: &[CommandProfile],
        plan: &PlanRevision,
        run_id: &harness_core::RunId,
        base_sha: &harness_core::GitSha,
        attempt_no: u32,
        policy_revision: u32,
        batch: &ReadyBatch,
        be_executor: Arc<B>,
        fe_executor: Arc<F>,
    ) -> Result<Vec<SpecialistRunOutcome>>
    where
        B: RoleAgentExecutor + 'static,
        F: RoleAgentExecutor + 'static,
    {
        let mut tickets_to_run = Vec::with_capacity(batch.selected.len());
        for tid in &batch.selected {
            let t = store.get_ticket(&plan.project_id, tid)?;
            tickets_to_run.push(t);
        }

        let results: Vec<Result<SpecialistRunOutcome>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(tickets_to_run.len());
            for ticket in &tickets_to_run {
                let be_exec = Arc::clone(&be_executor);
                let fe_exec = Arc::clone(&fe_executor);
                handles.push(scope.spawn(move || {
                    let ctx = SpecialistContext {
                        store,
                        artifacts,
                        policy,
                        worktree_mgr,
                        boundary: boundary.clone(),
                        command_profiles: command_profiles.to_vec(),
                        project_id: &plan.project_id,
                        run_id,
                        base_sha,
                        attempt_no,
                        policy_revision,
                    };
                    match ticket.role {
                        Role::BackEnd => BackendRunner::new(be_exec).run(&ctx, ticket, plan),
                        Role::FrontEnd => FrontendRunner::new(fe_exec).run(&ctx, ticket, plan),
                        other => Err(HarnessError::PolicyDenied(format!(
                            "scheduler cannot dispatch specialist role {other}"
                        ))),
                    }
                }));
            }

            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(HarnessError::Runtime("worker thread panicked".into()))
                    })
                })
                .collect()
        });

        let mut outcomes = Vec::with_capacity(results.len());
        for res in results {
            outcomes.push(res?);
        }
        outcomes.sort_by(|a, b| a.ticket.id.cmp(&b.ticket.id));
        Ok(outcomes)
    }
}
