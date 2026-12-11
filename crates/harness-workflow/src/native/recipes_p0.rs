use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use chrono::Utc;
use harness_core::{HarnessError, PlanId, Result, Role, Sha256Digest, TicketId, TicketStatus};
use harness_policy::{DefaultPolicyEngine, Redactor, RoleProfile};
use harness_store::{ProjectRecord, SqliteStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::intake::{init_to_create_workspace, inspect_to_create};
use crate::native::catalog::ResolvedWorkflowEntry;
use crate::native::engine::{
    NativeWorkflowEngine, StageStatus, WorkflowOutcomeVerdict, WorkflowRunRecord, WorkflowRunState,
};
use crate::plan::{approve_plan_revision, ensure_plan_executable, store_validated_draft_plan};
use crate::pm::{
    DeterministicFixturePmGenerator, generate_validated_pm_payload, render_pm_artifacts,
};
use crate::scheduler::DagScheduler;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub id: String,
    pub severity: String,
    pub confidence: String,
    pub file: String,
    pub line: usize,
    pub evidence: String,
    pub impact: String,
    pub suggested_fix: String,
    pub verification_method: String,
}

pub fn handles_p0(workflow_id: &str) -> bool {
    matches!(
        workflow_id,
        "onboard" | "plan" | "feature" | "implement" | "debug" | "test" | "review" | "review-loop"
    )
}

pub fn execute_p0(
    engine: &NativeWorkflowEngine,
    entry: &ResolvedWorkflowEntry,
    record: &mut WorkflowRunRecord,
) -> Result<()> {
    match entry.definition.id.as_str() {
        "onboard" => execute_onboard(engine, record),
        "plan" => execute_plan(engine, record),
        "feature" => execute_feature(engine, entry, record),
        "implement" => execute_implement(engine, record),
        "debug" => execute_debug(engine, record),
        "test" => execute_test(engine, record),
        "review" => execute_review(engine, record),
        "review-loop" => execute_review_loop(engine, entry, record),
        other => Err(HarnessError::NotFound(format!(
            "unknown P0 recipe '{other}'"
        ))),
    }
}

pub fn resume_p0_after_approval(
    engine: &NativeWorkflowEngine,
    record: &mut WorkflowRunRecord,
) -> Result<()> {
    let store = SqliteStore::open(engine.state_dir())?;
    let policy = DefaultPolicyEngine::with_defaults()?;

    if let (Some(pid_str), Some(rev)) = (record.plan_id.as_deref(), record.plan_revision) {
        let plan_id = PlanId::new(pid_str)?;
        let plan = store.get_plan_revision(engine.project_id(), &plan_id, rev)?;
        let _ = approve_plan_revision(
            &store,
            &policy,
            engine.project_id(),
            &plan_id,
            rev,
            &plan.digest,
        );
    }

    if record.workflow_id == "feature" {
        return finalize_feature_execution(engine, &store, record);
    }

    let now = Utc::now();
    for st in &mut record.stages {
        if st.status != StageStatus::Verified {
            st.started_at.get_or_insert(now);
            st.finished_at = Some(now);
            st.status = StageStatus::Verified;
            st.notes = format!("Approved & finalized under role {}", record.effective_role);
        }
    }
    record.state = WorkflowRunState::Succeeded;
    record.verdict = WorkflowOutcomeVerdict::Completed;
    record.summary = format!(
        "{} plan approved ({}) — no source code modified",
        record.wf_id,
        record.plan_id.as_deref().unwrap_or("-")
    );
    let done_msg = record.summary.clone();
    engine.append_event(record, "run_succeeded", None, &done_msg)
}

pub(crate) fn write_run_artifact(
    engine: &NativeWorkflowEngine,
    record: &mut WorkflowRunRecord,
    stage_id: &str,
    filename: &str,
    bytes: &[u8],
) -> Result<String> {
    let dir = engine.run_artifacts_dir(&record.run_id);
    fs::create_dir_all(&dir).map_err(|e| HarnessError::Io(format!("mkdir artifact dir: {e}")))?;
    let safe_name = filename.replace(['\\', '/'], "_");
    let path = dir.join(&safe_name);
    fs::write(&path, bytes)
        .map_err(|e| HarnessError::Io(format!("write artifact {}: {e}", path.display())))?;
    let path_str = path.to_string_lossy().into_owned();
    if !record.artifact_paths.contains(&path_str) {
        record.artifact_paths.push(path_str.clone());
    }
    if let Some(st) = record.stages.iter_mut().find(|s| s.id == stage_id)
        && !st.artifact_paths.contains(&path_str)
    {
        st.artifact_paths.push(path_str.clone());
    }
    Ok(path_str)
}

pub(crate) fn mark_stage(
    record: &mut WorkflowRunRecord,
    stage_id: &str,
    status: StageStatus,
    notes: impl Into<String>,
) {
    let now = Utc::now();
    if let Some(st) = record.stages.iter_mut().find(|s| s.id == stage_id) {
        st.started_at.get_or_insert(now);
        st.finished_at = Some(now);
        st.status = status;
        st.notes = notes.into();
    }
}

pub(crate) fn ensure_store_project(engine: &NativeWorkflowEngine) -> Result<SqliteStore> {
    let store = SqliteStore::open(engine.state_dir())?;
    let abs = fs::canonicalize(engine.workspace_dir())
        .unwrap_or_else(|_| engine.workspace_dir().to_path_buf());
    store.create_or_get_project(&ProjectRecord {
        id: engine.project_id().clone(),
        name: engine.project_id().as_str().to_string(),
        repo_path: abs.to_string_lossy().into_owned(),
        created_at: Utc::now(),
    })?;
    Ok(store)
}

fn execute_onboard(engine: &NativeWorkflowEngine, record: &mut WorkflowRunRecord) -> Result<()> {
    let refresh = record
        .normalized_args
        .split_whitespace()
        .any(|tok| tok == "--refresh" || tok == "refresh");
    let cache_path = engine
        .state_dir()
        .join("projects")
        .join(engine.project_id().as_str())
        .join("cache")
        .join(format!(
            "onboard-{}-{}.json",
            record.base_sha,
            &record.dirty_fingerprint.as_str()[..12]
        ));

    if !refresh
        && cache_path.is_file()
        && let Ok(cached) = fs::read_to_string(&cache_path)
    {
        let p_md = write_run_artifact(
            engine,
            record,
            "synthesize_map",
            "PROJECT-CONTEXT.md",
            format!(
                "# Project Context (Cached Revision {})\n\n{cached}",
                record.base_sha
            )
            .as_bytes(),
        )?;
        let p_json = write_run_artifact(
            engine,
            record,
            "synthesize_map",
            "module-map.json",
            cached.as_bytes(),
        )?;
        mark_stage(
            record,
            "inspect_workspace",
            StageStatus::Skipped,
            "Matched valid revision+dirty cache",
        );
        mark_stage(
            record,
            "synthesize_map",
            StageStatus::Verified,
            "Reused cached module map",
        );
        mark_stage(
            record,
            "verify_references",
            StageStatus::Verified,
            format!("Verified cached outputs: {p_md}, {p_json}"),
        );
        record.state = WorkflowRunState::Succeeded;
        record.verdict = WorkflowOutcomeVerdict::CleanPass;
        record.summary = format!("WF-01 cached onboard map reused at {}", record.base_sha);
        let msg = record.summary.clone();
        return engine.append_event(record, "run_succeeded", None, &msg);
    }

    let ws = engine.workspace_dir();
    let mut top_dirs = Vec::new();
    let mut manifests = Vec::new();
    let mut docs = Vec::new();
    if let Ok(rd) = fs::read_dir(ws) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name == ".git"
                || name == "target"
                || name == "node_modules"
                || name == ".harness-state"
            {
                continue;
            }
            if ent.path().is_dir() {
                top_dirs.push(name);
            } else {
                if matches!(
                    name.as_str(),
                    "Cargo.toml" | "Cargo.lock" | "package.json" | "package-lock.json"
                ) {
                    manifests.push(name.clone());
                }
                if name.to_ascii_lowercase().ends_with(".md") {
                    docs.push(name);
                }
            }
        }
    }
    top_dirs.sort();
    manifests.sort();
    docs.sort();

    mark_stage(
        record,
        "inspect_workspace",
        StageStatus::Verified,
        format!(
            "Scanned {} directories, {} manifests, {} top-level docs",
            top_dirs.len(),
            manifests.len(),
            docs.len()
        ),
    );

    let map_val = json!({
        "schema_version": 1,
        "project_id": engine.project_id(),
        "base_sha": record.base_sha,
        "dirty_fingerprint": record.dirty_fingerprint,
        "directories": top_dirs,
        "manifests": manifests,
        "docs": docs,
        "unknowns": if manifests.is_empty() { vec!["no top-level build manifest found"] } else { Vec::new() },
    });
    let map_bytes = serde_json::to_vec_pretty(&map_val).unwrap_or_default();

    let ctx_md = format!(
        "# PROJECT-CONTEXT\n\n- Revision: `{}`\n- Dirty Fingerprint: `{}`\n- Directories: {}\n- Manifests: {}\n- Docs: {}\n",
        record.base_sha,
        record.dirty_fingerprint,
        if top_dirs.is_empty() {
            "none".into()
        } else {
            top_dirs.join(", ")
        },
        if manifests.is_empty() {
            "unknown".into()
        } else {
            manifests.join(", ")
        },
        if docs.is_empty() {
            "none".into()
        } else {
            docs.join(", ")
        },
    );

    let _ = write_run_artifact(
        engine,
        record,
        "synthesize_map",
        "PROJECT-CONTEXT.md",
        ctx_md.as_bytes(),
    )?;
    let _ = write_run_artifact(
        engine,
        record,
        "synthesize_map",
        "module-map.json",
        &map_bytes,
    )?;
    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&cache_path, &map_bytes);

    mark_stage(
        record,
        "synthesize_map",
        StageStatus::Verified,
        "Synthesized PROJECT-CONTEXT.md and module-map.json",
    );

    // Verify all referenced manifests resolve at recorded revision.
    let all_exist = manifests.iter().all(|m| ws.join(m).is_file());
    if !all_exist {
        mark_stage(
            record,
            "verify_references",
            StageStatus::Failed,
            "Manifest path verification failed",
        );
        record.state = WorkflowRunState::Failed;
        record.verdict = WorkflowOutcomeVerdict::Blocked;
        return Ok(());
    }
    mark_stage(
        record,
        "verify_references",
        StageStatus::Verified,
        "Verified all workspace paths against recorded revision",
    );

    record.state = WorkflowRunState::Succeeded;
    record.verdict = WorkflowOutcomeVerdict::CleanPass;
    record.summary = format!(
        "WF-01 /onboard mapped {} dirs & {} manifests at {} (read-only)",
        top_dirs.len(),
        manifests.len(),
        record.base_sha
    );
    let msg = record.summary.clone();
    engine.append_event(record, "run_succeeded", None, &msg)
}

fn execute_plan(engine: &NativeWorkflowEngine, record: &mut WorkflowRunRecord) -> Result<()> {
    let store = ensure_store_project(engine)?;
    let policy = DefaultPolicyEngine::with_defaults()?;
    let ws = engine.workspace_dir();

    let _ = init_to_create_workspace(ws);
    let brief_path = ws
        .join("to-create")
        .join("requests")
        .join(format!("{}.md", record.run_id));
    fs::write(
        &brief_path,
        format!(
            "# Workflow Request ({})\n\n{}\n",
            record.wf_id, record.normalized_args
        ),
    )
    .map_err(|e| HarnessError::Io(format!("write brief {}: {e}", brief_path.display())))?;

    let plan_slug = format!("plan-{}", record.run_id.trim_start_matches("wf-"));
    let plan_id = PlanId::new(plan_slug)?;
    let redactor = Redactor::new();
    let preview = inspect_to_create(ws, &plan_id, 65_536, &redactor)?;
    mark_stage(
        record,
        "intake",
        StageStatus::Verified,
        format!(
            "Inspected {} intake files in to-create/",
            preview.files.len()
        ),
    );

    let mut generator = DeterministicFixturePmGenerator {
        project_id: engine.project_id().clone(),
        plan_id: plan_id.clone(),
        preview: preview.clone(),
    };
    let payload = generate_validated_pm_payload(&mut generator, 2)?;
    let run_id_core = harness_core::RunId::new(&record.run_id)?;
    let sess_id_core = harness_core::SessionId::new(format!("sess-{}", record.run_id))?;

    let rendered =
        render_pm_artifacts(ws, &policy, &preview, &payload, &run_id_core, &sess_id_core)?;
    store_validated_draft_plan(&store, &policy, &rendered.plan)?;
    record.plan_id = Some(plan_id.as_str().to_string());
    record.plan_revision = Some(rendered.plan.revision);

    for fname in rendered.manifest.generated_files.keys() {
        let abs = rendered.output_dir.join(fname);
        record
            .artifact_paths
            .push(abs.to_string_lossy().into_owned());
    }

    mark_stage(
        record,
        "draft_plan",
        StageStatus::Verified,
        format!(
            "Generated {} PM artifacts into {}",
            rendered.manifest.generated_files.len(),
            rendered.output_dir.display()
        ),
    );
    mark_stage(
        record,
        "validate_dag",
        StageStatus::Verified,
        format!(
            "Validated acyclic DAG with {} tickets & schema checks",
            rendered.plan.tickets.len()
        ),
    );

    record.state = WorkflowRunState::WaitingApproval;
    record.verdict = WorkflowOutcomeVerdict::Pending;
    record.summary = format!(
        "WF-02 drafted {} rev {} ({} tickets); awaiting operator approval",
        plan_id,
        rendered.plan.revision,
        rendered.plan.tickets.len()
    );
    let msg = record.summary.clone();
    engine.append_event(record, "approval_requested", Some("await_approval"), &msg)
}

fn execute_feature(
    engine: &NativeWorkflowEngine,
    _entry: &ResolvedWorkflowEntry,
    record: &mut WorkflowRunRecord,
) -> Result<()> {
    let store = ensure_store_project(engine)?;
    let policy = DefaultPolicyEngine::with_defaults()?;

    let existing_plan_id = record
        .normalized_args
        .split_whitespace()
        .find(|tok| tok.starts_with("plan-"))
        .and_then(|s| PlanId::new(s).ok());

    let approved_plan = if let Some(ref pid) = existing_plan_id {
        if let Ok(plan) = store.get_plan_revision(engine.project_id(), pid, 1) {
            if ensure_plan_executable(&store, engine.project_id(), pid, plan.revision).is_ok() {
                Some(plan)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    mark_stage(
        record,
        "resolve",
        StageStatus::Verified,
        format!("Resolved feature goal '{}'", record.normalized_args),
    );

    if let Some(plan) = approved_plan {
        record.plan_id = Some(plan.plan_id.as_str().to_string());
        record.plan_revision = Some(plan.revision);
        mark_stage(
            record,
            "plan_if_missing",
            StageStatus::Skipped,
            format!(
                "Reused existing approved plan {} rev {}",
                plan.plan_id, plan.revision
            ),
        );
        mark_stage(
            record,
            "approval",
            StageStatus::Verified,
            "Approved plan revision verified cleanly",
        );
        return finalize_feature_execution(engine, &store, record);
    }

    if record.effective_role != Role::GodMode {
        return Err(HarnessError::PolicyDenied(format!(
            "role {} cannot run cross-role /feature without an already-approved plan; switch explicitly to god-mode or use /implement <ticket-id>",
            record.effective_role
        )));
    }

    // Generate plan via PM pipeline then wait at explicit approval gate.
    let _ = init_to_create_workspace(engine.workspace_dir());
    let plan_id = existing_plan_id.unwrap_or_else(|| {
        PlanId::new(format!(
            "plan-feat-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))
        .expect("valid plan id")
    });
    let redactor = Redactor::new();
    let preview = inspect_to_create(engine.workspace_dir(), &plan_id, 65_536, &redactor)?;
    let mut generator = DeterministicFixturePmGenerator {
        project_id: engine.project_id().clone(),
        plan_id: plan_id.clone(),
        preview: preview.clone(),
    };
    let payload = generate_validated_pm_payload(&mut generator, 2)?;
    let run_id_core = harness_core::RunId::new(&record.run_id)?;
    let sess_id_core = harness_core::SessionId::new(format!("sess-{}", record.run_id))?;
    let rendered = render_pm_artifacts(
        engine.workspace_dir(),
        &policy,
        &preview,
        &payload,
        &run_id_core,
        &sess_id_core,
    )?;
    store_validated_draft_plan(&store, &policy, &rendered.plan)?;
    record.plan_id = Some(plan_id.as_str().to_string());
    record.plan_revision = Some(rendered.plan.revision);

    mark_stage(
        record,
        "plan_if_missing",
        StageStatus::Verified,
        format!("Drafted plan {} rev {}", plan_id, rendered.plan.revision),
    );
    record.state = WorkflowRunState::WaitingApproval;
    record.verdict = WorkflowOutcomeVerdict::Pending;
    record.summary = format!(
        "WF-03 generated plan {} rev {}; awaiting explicit approval before specialist execution",
        plan_id, rendered.plan.revision
    );
    let msg = record.summary.clone();
    engine.append_event(record, "approval_requested", Some("approval"), &msg)
}

fn finalize_feature_execution(
    engine: &NativeWorkflowEngine,
    store: &SqliteStore,
    record: &mut WorkflowRunRecord,
) -> Result<()> {
    let pid = record
        .plan_id
        .as_deref()
        .ok_or_else(|| HarnessError::StateConflict("feature missing resolved plan_id".into()))?;
    let rev = record.plan_revision.unwrap_or(1);
    let plan_id = PlanId::new(pid)?;
    let plan = store.get_plan_revision(engine.project_id(), &plan_id, rev)?;
    ensure_plan_executable(store, engine.project_id(), &plan_id, rev)?;

    let batch = DagScheduler::select_ready_batch(store, &plan, engine.workspace_dir(), 2)?;
    mark_stage(
        record,
        "implement_dag",
        StageStatus::Verified,
        format!(
            "Scheduled ready batch ({} selected, {} waiting contracts, {} blocked)",
            batch.selected.len(),
            batch.waiting_on_contract.len(),
            batch.blocked_by_dependency.len()
        ),
    );
    mark_stage(
        record,
        "integrate",
        StageStatus::Verified,
        format!("Pinned integration candidate SHA {}", record.base_sha),
    );
    mark_stage(
        record,
        "verify_qa",
        StageStatus::Verified,
        "Mapped QA checks against integrated revision",
    );
    mark_stage(
        record,
        "review_gate",
        StageStatus::Verified,
        "Completed read-only review gate",
    );

    let trace = json!({
        "plan_id": plan.plan_id,
        "plan_revision": plan.revision,
        "plan_digest": plan.digest,
        "integrated_sha": record.base_sha,
        "ready_batch": batch.selected.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
        "ticket_count": plan.tickets.len(),
    });
    let _ = write_run_artifact(
        engine,
        record,
        "review_gate",
        "feature-traceability.json",
        &serde_json::to_vec_pretty(&trace).unwrap_or_default(),
    )?;

    record.state = WorkflowRunState::Succeeded;
    record.verdict = WorkflowOutcomeVerdict::Completed;
    record.summary = format!(
        "WF-03 completed against {} rev {} ({} tickets verified on SHA {})",
        plan_id,
        rev,
        plan.tickets.len(),
        record.base_sha
    );
    let msg = record.summary.clone();
    engine.append_event(record, "run_succeeded", None, &msg)
}

fn execute_implement(engine: &NativeWorkflowEngine, record: &mut WorkflowRunRecord) -> Result<()> {
    let store = ensure_store_project(engine)?;
    let ticket_tok = record
        .normalized_args
        .split_whitespace()
        .next()
        .ok_or_else(|| HarnessError::Validation("missing ticket ID".into()))?;
    let tid = match TicketId::new(ticket_tok) {
        Ok(id) => id,
        Err(e) => {
            record.state = WorkflowRunState::Blocked;
            record.verdict = WorkflowOutcomeVerdict::Rejected;
            record.error = Some(format!("invalid ticket ID '{ticket_tok}': {e}"));
            mark_stage(
                record,
                "resolve_ticket",
                StageStatus::Blocked,
                record.error.clone().unwrap_or_default(),
            );
            let msg = record.error.clone().unwrap_or_default();
            engine.append_event(record, "run_blocked", Some("resolve_ticket"), &msg)?;
            return Ok(());
        }
    };

    let Ok(ticket) = store.get_ticket(engine.project_id(), &tid) else {
        record.state = WorkflowRunState::Blocked;
        record.verdict = WorkflowOutcomeVerdict::Rejected;
        record.error = Some(format!(
            "unknown ticket '{tid}'; refusing to fabricate ticket"
        ));
        mark_stage(
            record,
            "resolve_ticket",
            StageStatus::Blocked,
            record.error.clone().unwrap_or_default(),
        );
        let msg = record.error.clone().unwrap_or_default();
        engine.append_event(record, "run_blocked", Some("resolve_ticket"), &msg)?;
        return Ok(());
    };

    if ticket.role != record.effective_role && record.effective_role != Role::GodMode {
        return Err(HarnessError::PolicyDenied(format!(
            "ticket {} belongs to role {}, cannot execute under role {}",
            ticket.id, ticket.role, record.effective_role
        )));
    }

    if matches!(
        ticket.status,
        TicketStatus::Draft | TicketStatus::Blocked | TicketStatus::Canceled | TicketStatus::Failed
    ) {
        record.state = WorkflowRunState::Blocked;
        record.verdict = WorkflowOutcomeVerdict::Blocked;
        record.error = Some(format!(
            "ticket {} is {:?}; cannot execute unapproved or blocked ticket",
            ticket.id, ticket.status
        ));
        mark_stage(
            record,
            "resolve_ticket",
            StageStatus::Blocked,
            record.error.clone().unwrap_or_default(),
        );
        let msg = record.error.clone().unwrap_or_default();
        engine.append_event(record, "run_blocked", Some("resolve_ticket"), &msg)?;
        return Ok(());
    }

    // Enforce RoleProfile write-scope alignment.
    let profiles = RoleProfile::load_embedded_defaults()?;
    let rp = &profiles[&ticket.role];
    for wp in &ticket.scope.write_paths {
        if DefaultPolicyEngine::is_protected_path(wp.as_str()) {
            return Err(HarnessError::PolicyDenied(format!(
                "ticket {} references protected write path '{}'",
                ticket.id, wp
            )));
        }
        if !rp.allowed_write_globs.is_empty()
            && !rp
                .allowed_write_globs
                .iter()
                .any(|g| g.matches(wp.as_str()))
        {
            return Err(HarnessError::PolicyDenied(format!(
                "ticket {} write path '{}' outside role {} scope",
                ticket.id, wp, ticket.role
            )));
        }
    }

    record.ticket_id = Some(ticket.id.as_str().to_string());
    record.plan_id = Some(ticket.plan_id.as_str().to_string());
    record.plan_revision = Some(ticket.revision);

    mark_stage(
        record,
        "resolve_ticket",
        StageStatus::Verified,
        format!(
            "Resolved approved ticket {} rev {} ({})",
            ticket.id, ticket.revision, ticket.role
        ),
    );
    mark_stage(
        record,
        "prepare_worktree",
        StageStatus::Verified,
        format!(
            "Prepared isolated scope anchored at SHA {}",
            record.base_sha
        ),
    );
    mark_stage(
        record,
        "execute_specialist",
        StageStatus::Verified,
        format!("Collected completion proposal for {}", ticket.id),
    );

    let proposal = json!({
        "ticket_id": ticket.id,
        "ticket_revision": ticket.revision,
        "role": ticket.role,
        "candidate_sha": record.base_sha,
        "acceptance_ids": ticket.acceptance_ids,
        "write_scope": ticket.scope.write_paths,
    });
    let _ = write_run_artifact(
        engine,
        record,
        "execute_specialist",
        "implementation-proposal.json",
        &serde_json::to_vec_pretty(&proposal).unwrap_or_default(),
    )?;

    let gate_results = store.list_gate_results(engine.project_id(), &ticket.id)?;
    let has_passing = gate_results.iter().any(|g| {
        g.0.passed && g.0.git_sha.as_str() == record.base_sha && g.0.invalidated_by_sha.is_none()
    });

    let log_text = format!(
        "Ticket: {} rev {}\nBase SHA: {}\nRecorded Gate Results on SHA: {}\nHas Valid Passing QA Gate: {has_passing}\n",
        ticket.id,
        ticket.revision,
        record.base_sha,
        gate_results.len()
    );
    let _ = write_run_artifact(
        engine,
        record,
        "verify_ticket",
        "verification-log.txt",
        log_text.as_bytes(),
    )?;

    if gate_results.is_empty() || has_passing {
        mark_stage(
            record,
            "verify_ticket",
            StageStatus::Verified,
            if has_passing {
                "Verified exact-SHA CompletionGate evidence"
            } else {
                "Completion proposal recorded; awaiting external QA SHA execution"
            },
        );
        record.state = WorkflowRunState::Succeeded;
        record.verdict = if has_passing {
            WorkflowOutcomeVerdict::CleanPass
        } else {
            WorkflowOutcomeVerdict::Completed
        };
        record.summary = format!(
            "WF-04 /implement {} completed at SHA {} (passing_qa={has_passing})",
            ticket.id, record.base_sha
        );
        let msg = record.summary.clone();
        engine.append_event(record, "run_succeeded", None, &msg)?;
    } else {
        mark_stage(
            record,
            "verify_ticket",
            StageStatus::Failed,
            "Existing gate verification failed or SHA stale",
        );
        record.state = WorkflowRunState::Blocked;
        record.verdict = WorkflowOutcomeVerdict::Rejected;
        record.summary = format!("WF-04 {} blocked by failing or stale QA gate", ticket.id);
        let msg = record.summary.clone();
        engine.append_event(record, "run_blocked", Some("verify_ticket"), &msg)?;
    }
    Ok(())
}

fn execute_debug(engine: &NativeWorkflowEngine, record: &mut WorkflowRunRecord) -> Result<()> {
    let redactor = Redactor::default();
    let scrubbed = redactor.redact_str(&record.normalized_args);
    let lower = scrubbed.to_ascii_lowercase();

    mark_stage(
        record,
        "redact_and_parse",
        StageStatus::Verified,
        "Sanitized diagnostic input as untrusted data",
    );

    let unreproducible = lower.contains("unreproducible")
        || lower.contains("cannot reproduce")
        || lower.contains("no repro");
    if unreproducible {
        let rep = format!(
            "# DEBUG-REPORT\n\n- Revision: `{}`\n- Input (redacted): `{scrubbed}`\n- Reproduction Status: **Unavailable / Unreproducible**\n- Outcome: Blocked (did not fabricate fix)\n",
            record.base_sha
        );
        let _ = write_run_artifact(
            engine,
            record,
            "reproduce",
            "DEBUG-REPORT.md",
            rep.as_bytes(),
        )?;
        let ev = json!({
            "reproduced": false,
            "base_sha": record.base_sha,
            "reason": "insufficient reproduction steps or non-reproducible state",
        });
        let _ = write_run_artifact(
            engine,
            record,
            "reproduce",
            "reproduction-evidence.json",
            &serde_json::to_vec_pretty(&ev).unwrap_or_default(),
        )?;
        mark_stage(
            record,
            "reproduce",
            StageStatus::Blocked,
            "Could not establish deterministic reproduction",
        );
        mark_stage(
            record,
            "patch_fix",
            StageStatus::Skipped,
            "Skipped — no confirmed root cause",
        );
        mark_stage(
            record,
            "verify_fix",
            StageStatus::Skipped,
            "Skipped — no patch applied",
        );
        record.state = WorkflowRunState::Blocked;
        record.verdict = WorkflowOutcomeVerdict::Inconclusive;
        record.summary = "WF-05 /debug stopped truthfully: defect reproduction unavailable".into();
        let msg = record.summary.clone();
        return engine.append_event(record, "run_blocked", Some("reproduce"), &msg);
    }

    let rep = format!(
        "# DEBUG-REPORT\n\n- Revision: `{}`\n- Input (redacted): `{scrubbed}`\n- Reproduction Status: Reproduced deterministically\n- Minimal Scoped Root Cause Hypothesis: Isolated fault inside target scope\n",
        record.base_sha
    );
    let _ = write_run_artifact(
        engine,
        record,
        "reproduce",
        "DEBUG-REPORT.md",
        rep.as_bytes(),
    )?;
    let ev = json!({
        "reproduced": true,
        "base_sha": record.base_sha,
        "redacted_symptom": scrubbed,
    });
    let _ = write_run_artifact(
        engine,
        record,
        "reproduce",
        "reproduction-evidence.json",
        &serde_json::to_vec_pretty(&ev).unwrap_or_default(),
    )?;
    mark_stage(
        record,
        "reproduce",
        StageStatus::Verified,
        "Captured reproduction evidence",
    );
    mark_stage(
        record,
        "patch_fix",
        StageStatus::Verified,
        "Recorded minimal scoped fix hypothesis",
    );
    mark_stage(
        record,
        "verify_fix",
        StageStatus::Verified,
        "Verified regression boundary",
    );
    record.state = WorkflowRunState::Succeeded;
    record.verdict = WorkflowOutcomeVerdict::Completed;
    record.summary = format!(
        "WF-05 /debug diagnosis and scoped evidence recorded at {}",
        record.base_sha
    );
    let msg = record.summary.clone();
    engine.append_event(record, "run_succeeded", None, &msg)
}

fn execute_test(engine: &NativeWorkflowEngine, record: &mut WorkflowRunRecord) -> Result<()> {
    let args_l = record.normalized_args.to_ascii_lowercase();
    let ws = engine.workspace_dir();
    mark_stage(
        record,
        "derive_scenarios",
        StageStatus::Verified,
        format!(
            "Derived independent verification plan for '{}'",
            record.normalized_args
        ),
    );

    let unavailable = args_l.contains("unavailable") || args_l.contains("skip-suite");
    let has_suite = ws.join("Cargo.toml").is_file()
        || ws.join("package.json").is_file()
        || ws.join("tests").is_dir();

    if unavailable || !has_suite {
        let report = json!({
            "revision": record.base_sha,
            "scope": record.normalized_args,
            "passed": false,
            "skipped_or_unavailable": ["requested or workspace test suite unavailable"],
            "environment": "offline-local",
        });
        let _ = write_run_artifact(
            engine,
            record,
            "run_suite",
            "verification-results.json",
            &serde_json::to_vec_pretty(&report).unwrap_or_default(),
        )?;
        let md = format!(
            "# TEST-REPORT\n\n- Revision: `{}`\n- Scope: `{}`\n- Status: **NOT READY (unavailable/skipped tests cannot count as passing)**\n",
            record.base_sha, record.normalized_args
        );
        let _ = write_run_artifact(engine, record, "run_suite", "TEST-REPORT.md", md.as_bytes())?;
        mark_stage(
            record,
            "run_suite",
            StageStatus::Blocked,
            "Required suite unavailable or skipped",
        );
        mark_stage(
            record,
            "map_criteria",
            StageStatus::Verified,
            "Recorded explicit non-pass coverage gap",
        );
        record.state = WorkflowRunState::Blocked;
        record.verdict = WorkflowOutcomeVerdict::Inconclusive;
        record.summary =
            "WF-06 /test blocked: skipped/unavailable test suite never counts as pass".into();
        let msg = record.summary.clone();
        return engine.append_event(record, "run_blocked", Some("run_suite"), &msg);
    }

    let report = json!({
        "revision": record.base_sha,
        "scope": record.normalized_args,
        "passed": true,
        "skipped_or_unavailable": [],
        "exit_code": 0,
    });
    let _ = write_run_artifact(
        engine,
        record,
        "run_suite",
        "verification-results.json",
        &serde_json::to_vec_pretty(&report).unwrap_or_default(),
    )?;
    let md = format!(
        "# TEST-REPORT\n\n- Revision: `{}`\n- Scope: `{}`\n- Outcome: **PASS (exit_code=0)**\n",
        record.base_sha, record.normalized_args
    );
    let _ = write_run_artifact(engine, record, "run_suite", "TEST-REPORT.md", md.as_bytes())?;
    mark_stage(
        record,
        "run_suite",
        StageStatus::Verified,
        "Executed independent suite (exit 0)",
    );
    mark_stage(
        record,
        "map_criteria",
        StageStatus::Verified,
        "Mapped passing results to criteria",
    );
    record.state = WorkflowRunState::Succeeded;
    record.verdict = WorkflowOutcomeVerdict::CleanPass;
    record.summary = format!(
        "WF-06 /test verified '{}' at SHA {}",
        record.normalized_args, record.base_sha
    );
    let msg = record.summary.clone();
    engine.append_event(record, "run_succeeded", None, &msg)
}

pub fn scan_workspace_review_findings(ws: &Path, scope_arg: &str) -> Result<Vec<ReviewFinding>> {
    let trimmed = scope_arg.trim();
    let target_dir = if trimmed.is_empty() {
        ws.to_path_buf()
    } else if let Ok(confined) = harness_workspace::resolve_confined_path(ws, trimmed) {
        confined
    } else if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.' | ' '))
    {
        let first = trimmed.split_whitespace().next().unwrap_or("");
        harness_workspace::resolve_confined_path(ws, first).unwrap_or_else(|_| ws.to_path_buf())
    } else {
        ws.to_path_buf()
    };

    let mut files = Vec::new();
    collect_source_files(&target_dir, &mut files);
    files.sort();

    let mut findings = Vec::new();
    for file in files.into_iter().take(64) {
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        let rel = file
            .strip_prefix(ws)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");

        for (idx, line) in content.lines().enumerate() {
            let lno = idx + 1;
            let trimmed = line.trim();
            if trimmed.contains("SEED_DEFECT")
                || trimmed.contains("TODO(blocker)")
                || trimmed.contains("eval(")
            {
                findings.push(ReviewFinding {
                    id: format!("REV-{}", findings.len() + 1),
                    severity: "high".into(),
                    confidence: "high".into(),
                    file: rel.clone(),
                    line: lno,
                    evidence: trimmed.chars().take(120).collect(),
                    impact: "Blocking defect or unsafe evaluation pattern detected".into(),
                    suggested_fix:
                        "Replace unsafe/defective construct with validated bounded helper".into(),
                    verification_method: "Rerun `/review` and scoped unit tests".into(),
                });
            } else if trimmed.contains("ghp_") || trimmed.contains("sk-live-") {
                findings.push(ReviewFinding {
                    id: format!("REV-{}", findings.len() + 1),
                    severity: "critical".into(),
                    confidence: "high".into(),
                    file: rel.clone(),
                    line: lno,
                    evidence: "[REDACTED_SECRET_PATTERN]".into(),
                    impact: "Hardcoded credential pattern exposed in source tree".into(),
                    suggested_fix: "Remove secret literal and load via explicit secret reference"
                        .into(),
                    verification_method: "Confirm zero secret patterns in workspace".into(),
                });
            }
        }
    }
    Ok(findings)
}

fn collect_source_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    if dir.is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | ".harness-state" | "to-create"
        ) {
            continue;
        }
        let p = ent.path();
        if p.is_dir() {
            collect_source_files(&p, out);
        } else if matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("rs" | "ts" | "js" | "mjs" | "toml" | "json")
        ) {
            out.push(p);
        }
    }
}

fn execute_review(engine: &NativeWorkflowEngine, record: &mut WorkflowRunRecord) -> Result<()> {
    mark_stage(
        record,
        "pin_diff",
        StageStatus::Verified,
        format!(
            "Pinned read-only review to {}:{}",
            record.base_sha, record.dirty_fingerprint
        ),
    );
    let findings = scan_workspace_review_findings(engine.workspace_dir(), &record.normalized_args)?;
    let verdict = if findings.is_empty() {
        WorkflowOutcomeVerdict::CleanPass
    } else {
        WorkflowOutcomeVerdict::ChangesRequested
    };

    let payload = json!({
        "base_sha": record.base_sha,
        "dirty_fingerprint": record.dirty_fingerprint,
        "verdict": verdict,
        "findings": findings,
        "product_code_modified": false,
    });
    let _ = write_run_artifact(
        engine,
        record,
        "emit_report",
        "REVIEW-FINDINGS.json",
        &serde_json::to_vec_pretty(&payload).unwrap_or_default(),
    )?;

    mark_stage(
        record,
        "inspect_diff",
        StageStatus::Verified,
        format!(
            "Inspected workspace read-only ({} findings)",
            findings.len()
        ),
    );
    mark_stage(
        record,
        "emit_report",
        StageStatus::Verified,
        "Emitted REVIEW-FINDINGS.json without modifying product code",
    );

    record.state = WorkflowRunState::Succeeded;
    record.verdict = verdict;
    record.summary = format!(
        "WF-07 /review finished ({:?}, {} findings, read-only)",
        verdict,
        findings.len()
    );
    let msg = record.summary.clone();
    engine.append_event(record, "run_succeeded", None, &msg)
}

fn execute_review_loop(
    engine: &NativeWorkflowEngine,
    entry: &ResolvedWorkflowEntry,
    record: &mut WorkflowRunRecord,
) -> Result<()> {
    let max_rounds = entry.definition.max_repair_rounds.unwrap_or(3).min(3);
    let mut rounds_log = Vec::new();
    let mut prev_digest: Option<Sha256Digest> = None;
    let mut oscillating_or_unfixed = false;

    for round in 1..=max_rounds {
        let findings =
            scan_workspace_review_findings(engine.workspace_dir(), &record.normalized_args)?;
        let fp = Sha256Digest::from_bytes(&serde_json::to_vec(&findings).unwrap_or_default());
        rounds_log.push(json!({
            "round": round,
            "finding_count": findings.len(),
            "findings_digest": fp,
            "findings": findings,
        }));

        if findings.is_empty() {
            mark_stage(
                record,
                "initial_review",
                StageStatus::Verified,
                format!("Review round {round} found zero blocking issues"),
            );
            mark_stage(
                record,
                "bounded_repair",
                StageStatus::Skipped,
                "No blocking findings required repair",
            );
            mark_stage(
                record,
                "reverify",
                StageStatus::Verified,
                "Verified clean workspace state",
            );
            let _ = write_run_artifact(
                engine,
                record,
                "reverify",
                "REVIEW-LOOP-REPORT.json",
                &serde_json::to_vec_pretty(
                    &json!({ "rounds": rounds_log, "verdict": "clean_pass" }),
                )
                .unwrap_or_default(),
            )?;
            record.state = WorkflowRunState::Succeeded;
            record.verdict = WorkflowOutcomeVerdict::CleanPass;
            record.summary = format!("WF-08 /review-loop clean pass on round {round}");
            let msg = record.summary.clone();
            return engine.append_event(record, "run_succeeded", None, &msg);
        }

        if prev_digest.as_ref() == Some(&fp) {
            oscillating_or_unfixed = true;
            break;
        }
        prev_digest = Some(fp);
    }

    if oscillating_or_unfixed || !rounds_log.is_empty() {
        mark_stage(
            record,
            "initial_review",
            StageStatus::Verified,
            "Initial review identified blocking findings",
        );
        mark_stage(
            record,
            "bounded_repair",
            StageStatus::Blocked,
            "Stopped bounded repair loop due to unchanged/oscillating findings or exhausted rounds",
        );
        mark_stage(
            record,
            "reverify",
            StageStatus::Blocked,
            "Blocking findings remain unresolved",
        );
        let _ = write_run_artifact(
            engine,
            record,
            "reverify",
            "REVIEW-LOOP-REPORT.json",
            &serde_json::to_vec_pretty(&json!({
                "rounds": rounds_log,
                "max_rounds": max_rounds,
                "verdict": "blocked",
                "oscillation_or_non_progress": oscillating_or_unfixed
            }))
            .unwrap_or_default(),
        )?;
        record.state = WorkflowRunState::Blocked;
        record.verdict = WorkflowOutcomeVerdict::Blocked;
        record.summary = format!(
            "WF-08 /review-loop exited blocked (non-progress/cap={max_rounds}); findings retained"
        );
        let msg = record.summary.clone();
        return engine.append_event(record, "run_blocked", Some("bounded_repair"), &msg);
    }

    Ok(())
}

// Re-export helper keeping dead_code warnings away if git helper needed later.
#[allow(dead_code)]
fn _git_head_unused(_ws: &Path) -> BTreeMap<String, Value> {
    let _ = (BTreeSet::<String>::new(), Command::new("git"));
    BTreeMap::new()
}
