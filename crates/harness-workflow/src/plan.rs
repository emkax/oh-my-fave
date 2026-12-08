use std::collections::{BTreeMap, BTreeSet, VecDeque};

use harness_core::{
    AcceptanceId, GitSha, HarnessError, PlanId, PlanRevision, PlanStatus, ProjectId, RequirementId,
    Result, Role, Sha256Digest, TicketId, TicketStatus,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::SqliteStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPlanGraph {
    pub topological_order: Vec<TicketId>,
}

/// Validates dependency DAG (acyclic, no missing deps), AC coverage, role write scopes,
/// contract refs, and blocking open decisions.
pub fn validate_plan_graph(
    plan: &PlanRevision,
    policy: &DefaultPolicyEngine,
) -> Result<ValidatedPlanGraph> {
    for decision in &plan.open_decisions {
        if decision.blocking && !decision.resolved {
            return Err(HarnessError::Validation(format!(
                "blocking open decision '{}' must be resolved before approval: {}",
                decision.id, decision.question
            )));
        }
    }

    let req_set: BTreeSet<&RequirementId> = plan.requirements.iter().map(|r| &r.id).collect();
    let ac_set: BTreeSet<&AcceptanceId> = plan.acceptance_criteria.iter().map(|a| &a.id).collect();

    let mut tickets_by_id: BTreeMap<&TicketId, usize> = BTreeMap::new();
    for (idx, t) in plan.tickets.iter().enumerate() {
        t.validate()?;
        if tickets_by_id.insert(&t.id, idx).is_some() {
            return Err(HarnessError::Validation(format!(
                "duplicate ticket ID {}",
                t.id
            )));
        }

        for r in &t.requirement_ids {
            if !req_set.contains(r) {
                return Err(HarnessError::Validation(format!(
                    "ticket {} references missing requirement {r}",
                    t.id
                )));
            }
        }
        for ac in &t.acceptance_ids {
            if !ac_set.contains(ac) {
                return Err(HarnessError::Validation(format!(
                    "ticket {} references missing acceptance criterion {ac}",
                    t.id
                )));
            }
        }

        // Validate role write-scope ownership against role profile.
        let profile = policy.role_profile(t.role).ok_or_else(|| {
            HarnessError::Validation(format!("missing role profile for {}", t.role))
        })?;
        if t.role == Role::ProjectManager || t.role == Role::GodMode {
            return Err(HarnessError::Validation(format!(
                "ticket {} cannot assign implementation execution directly to {}",
                t.id, t.role
            )));
        }
        for wp in &t.scope.write_paths {
            let allowed = profile.allowed_write_globs.iter().any(|g| {
                if g.matches(wp.as_str()) {
                    return true;
                }
                if let Some(prefix) = g.as_str().strip_suffix("/**") {
                    wp.as_str() == prefix
                        || wp
                            .as_str()
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('/'))
                } else {
                    false
                }
            });
            if !allowed {
                return Err(HarnessError::PolicyDenied(format!(
                    "ticket {} assigns out-of-scope write path '{}' to role {}",
                    t.id, wp, t.role
                )));
            }
            if DefaultPolicyEngine::is_protected_path(wp.as_str()) {
                return Err(HarnessError::PolicyDenied(format!(
                    "ticket {} cannot target protected path '{}'",
                    t.id, wp
                )));
            }
        }
    }

    // Verify all ACs are covered by at least one ticket verification expectation.
    let verified_acs: BTreeSet<&AcceptanceId> = plan
        .tickets
        .iter()
        .flat_map(|t| t.verification.iter().map(|v| &v.acceptance_id))
        .collect();
    for ac in &ac_set {
        if !verified_acs.contains(ac) {
            return Err(HarnessError::Validation(format!(
                "acceptance criterion {ac} lacks planned verification in any ticket"
            )));
        }
    }

    // Kahn's topological sort to check missing dependencies and cycles deterministically.
    let mut in_degree: BTreeMap<&TicketId, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&TicketId, Vec<&TicketId>> = BTreeMap::new();
    for t in &plan.tickets {
        in_degree.insert(&t.id, t.dependencies.len());
        for dep in &t.dependencies {
            if !tickets_by_id.contains_key(dep) {
                return Err(HarnessError::Validation(format!(
                    "ticket {} depends on missing ticket {dep}",
                    t.id
                )));
            }
            dependents.entry(dep).or_default().push(&t.id);
        }
    }

    let mut queue: VecDeque<&TicketId> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&id, _)| id)
        .collect();

    let mut order = Vec::with_capacity(plan.tickets.len());
    while let Some(curr) = queue.pop_front() {
        order.push(curr.clone());
        if let Some(children) = dependents.get(curr) {
            let mut next_ready = Vec::new();
            for child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        next_ready.push(*child);
                    }
                }
            }
            next_ready.sort();
            for item in next_ready {
                queue.push_back(item);
            }
        }
    }

    if order.len() != plan.tickets.len() {
        return Err(HarnessError::Validation(
            "ticket dependency graph contains a cycle".into(),
        ));
    }

    Ok(ValidatedPlanGraph {
        topological_order: order,
    })
}

/// Persists a validated draft plan revision in SQLite.
pub fn store_validated_draft_plan(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    plan: &PlanRevision,
) -> Result<ValidatedPlanGraph> {
    let graph = validate_plan_graph(plan, policy)?;
    store.save_plan_revision(plan)?;
    Ok(graph)
}

/// Approves a draft plan revision only after checking digest match, graph validity, and
/// absence of blocking unresolved open decisions. Approved revisions are immutable.
pub fn approve_plan_revision(
    store: &SqliteStore,
    policy: &DefaultPolicyEngine,
    project_id: &ProjectId,
    plan_id: &PlanId,
    revision: u32,
    expected_digest: &Sha256Digest,
) -> Result<PlanRevision> {
    let draft = store.get_plan_revision(project_id, plan_id, revision)?;
    if draft.status != PlanStatus::Draft {
        return Err(HarnessError::StateConflict(format!(
            "plan {plan_id} rev {revision} is {:?}, cannot re-approve or mutate approved revision",
            draft.status
        )));
    }
    if &draft.digest != expected_digest {
        return Err(HarnessError::StateConflict(format!(
            "plan digest mismatch: expected {expected_digest}, got {}",
            draft.digest
        )));
    }
    validate_plan_graph(&draft, policy)?;
    store.approve_plan_revision_cas(project_id, plan_id, revision)
}

/// Ensures a plan revision is actively `Approved` (not Draft, Superseded, or Rejected) before execution.
pub fn ensure_plan_executable(
    store: &SqliteStore,
    project_id: &ProjectId,
    plan_id: &PlanId,
    revision: u32,
) -> Result<PlanRevision> {
    let plan = store.get_plan_revision(project_id, plan_id, revision)?;
    if plan.status != PlanStatus::Approved {
        return Err(HarnessError::StateConflict(format!(
            "plan {plan_id} rev {revision} is {:?}, not approved for execution",
            plan.status
        )));
    }
    Ok(plan)
}

/// Invalidates stale downstream tickets and gate results when requirements change to a new revision.
pub fn invalidate_on_plan_revision_change(
    store: &SqliteStore,
    project_id: &ProjectId,
    new_head_sha: &GitSha,
) -> Result<usize> {
    let mut blocked_count = 0usize;
    for t in store.list_tickets(project_id)? {
        let _ = store.invalidate_gates_for_sha_change(project_id, &t.id, new_head_sha)?;
        if matches!(
            t.status,
            TicketStatus::Approved
                | TicketStatus::Queued
                | TicketStatus::ImplementationReady
                | TicketStatus::Testing
        ) {
            store.transition_ticket_cas(project_id, &t.id, t.revision, TicketStatus::Blocked)?;
            blocked_count += 1;
        }
    }
    Ok(blocked_count)
}
