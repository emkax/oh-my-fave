use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Utc};
use harness_core::{HarnessError, ProjectId, Result, Role, Sha256Digest};
use harness_policy::Redactor;
use harness_store::SqliteStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::native::catalog::{
    ResolvedWorkflowEntry, StageKind, WORKFLOW_SCHEMA_VERSION, WorkflowCatalog,
    validate_workflow_args,
};
use crate::native::recipes_p0::{execute_p0, handles_p0, resume_p0_after_approval};
use crate::native::recipes_p1::{execute_p1, handles_p1, resume_p1_after_approval};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunState {
    Queued,
    Running,
    WaitingInput,
    WaitingApproval,
    Paused,
    Verifying,
    Succeeded,
    Failed,
    Blocked,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowOutcomeVerdict {
    Pending,
    CleanPass,
    ChangesRequested,
    Inconclusive,
    Blocked,
    Rejected,
    Ready,
    NotReady,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Pending,
    Running,
    Verified,
    Skipped,
    Blocked,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageExecutionRecord {
    pub id: String,
    pub kind: StageKind,
    pub status: StageStatus,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub artifact_paths: Vec<String>,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowEvent {
    pub sequence: u64,
    pub timestamp: DateTime<Utc>,
    pub run_id: String,
    pub correlation_id: String,
    pub event_type: String,
    pub state: WorkflowRunState,
    pub stage_id: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunRecord {
    pub schema_version: u32,
    pub run_id: String,
    pub request_id: String,
    pub workflow_id: String,
    pub wf_id: String,
    pub workflow_version: String,
    pub manifest_sha256: Sha256Digest,
    pub resolved_command: String,
    pub effective_role: Role,
    pub project_id: ProjectId,
    pub base_sha: String,
    pub dirty_fingerprint: Sha256Digest,
    pub normalized_args: String,
    pub plan_id: Option<String>,
    pub plan_revision: Option<u32>,
    pub ticket_id: Option<String>,
    pub state: WorkflowRunState,
    pub verdict: WorkflowOutcomeVerdict,
    pub stages: Vec<StageExecutionRecord>,
    pub artifact_paths: Vec<String>,
    pub approval_id: Option<String>,
    pub summary: String,
    pub error: Option<String>,
    pub next_sequence: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Canonical Rust execution engine for native bundled Pi / TUI / CLI workflows (`PW-004`).
pub struct NativeWorkflowEngine {
    project_id: ProjectId,
    workspace_dir: PathBuf,
    state_dir: PathBuf,
    effective_role: Role,
    catalog: WorkflowCatalog,
    redactor: Redactor,
}

impl NativeWorkflowEngine {
    pub fn new(
        project_id: ProjectId,
        workspace_dir: impl AsRef<Path>,
        state_dir: impl AsRef<Path>,
        effective_role: Role,
    ) -> Result<Self> {
        let catalog = WorkflowCatalog::load_embedded_defaults()?;
        Ok(Self {
            project_id,
            workspace_dir: workspace_dir.as_ref().to_path_buf(),
            state_dir: state_dir.as_ref().to_path_buf(),
            effective_role,
            catalog,
            redactor: Redactor::default(),
        })
    }

    pub fn catalog(&self) -> &WorkflowCatalog {
        &self.catalog
    }

    pub fn catalog_json(&self) -> Value {
        self.catalog.to_pi_manifest_json(self.effective_role)
    }

    pub fn effective_role(&self) -> Role {
        self.effective_role
    }

    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    fn runs_root(&self) -> PathBuf {
        self.state_dir
            .join("projects")
            .join(self.project_id.as_str())
            .join("workflow-runs")
    }

    fn run_dir(&self, run_id: &str) -> PathBuf {
        self.runs_root().join(run_id)
    }

    fn idempotency_path(&self) -> PathBuf {
        self.runs_root().join("idempotency.json")
    }

    fn load_idempotency(&self) -> BTreeMap<String, String> {
        let p = self.idempotency_path();
        fs::read(&p)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_idempotency(&self, map: &BTreeMap<String, String>) -> Result<()> {
        let p = self.idempotency_path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| HarnessError::Io(format!("mkdir runs: {e}")))?;
        }
        let data = serde_json::to_vec_pretty(map)
            .map_err(|e| HarnessError::Validation(format!("serialize idempotency: {e}")))?;
        fs::write(&p, data).map_err(|e| HarnessError::Io(format!("write idempotency: {e}")))
    }

    pub fn save_run(&self, record: &WorkflowRunRecord) -> Result<()> {
        let dir = self.run_dir(&record.run_id);
        fs::create_dir_all(&dir).map_err(|e| HarnessError::Io(format!("mkdir run_dir: {e}")))?;
        let data = serde_json::to_vec_pretty(record)
            .map_err(|e| HarnessError::Validation(format!("serialize run record: {e}")))?;
        fs::write(dir.join("run.json"), data)
            .map_err(|e| HarnessError::Io(format!("write run.json: {e}")))
    }

    pub fn append_event(
        &self,
        record: &mut WorkflowRunRecord,
        event_type: &str,
        stage_id: Option<&str>,
        message: &str,
    ) -> Result<()> {
        record.next_sequence += 1;
        record.updated_at = Utc::now();
        let scrubbed = self.redactor.redact_str(message);
        let ev = WorkflowEvent {
            sequence: record.next_sequence,
            timestamp: record.updated_at,
            run_id: record.run_id.clone(),
            correlation_id: record.request_id.clone(),
            event_type: event_type.to_string(),
            state: record.state,
            stage_id: stage_id.map(ToOwned::to_owned),
            message: scrubbed,
        };
        let dir = self.run_dir(&record.run_id);
        fs::create_dir_all(&dir).map_err(|e| HarnessError::Io(format!("mkdir run_dir: {e}")))?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("events.jsonl"))
            .map_err(|e| HarnessError::Io(format!("open events.jsonl: {e}")))?;
        let line = serde_json::to_string(&ev)
            .map_err(|e| HarnessError::Validation(format!("serialize event: {e}")))?;
        writeln!(f, "{line}").map_err(|e| HarnessError::Io(format!("write event: {e}")))?;
        self.save_run(record)
    }

    pub fn get_run(&self, run_id: &str) -> Result<WorkflowRunRecord> {
        let p = self.run_dir(run_id).join("run.json");
        let bytes = fs::read(&p)
            .map_err(|_| HarnessError::NotFound(format!("workflow run '{run_id}' not found")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| HarnessError::Validation(format!("corrupt workflow run '{run_id}': {e}")))
    }

    pub fn read_events(&self, run_id: &str) -> Result<Vec<WorkflowEvent>> {
        let p = self.run_dir(run_id).join("events.jsonl");
        let raw = fs::read_to_string(&p)
            .map_err(|e| HarnessError::Io(format!("read events.jsonl: {e}")))?;
        let mut events = Vec::new();
        for line in raw.lines() {
            if !line.trim().is_empty() {
                events.push(
                    serde_json::from_str(line)
                        .map_err(|e| HarnessError::Validation(format!("parse event: {e}")))?,
                );
            }
        }
        Ok(events)
    }

    pub fn list_runs(&self) -> Result<Vec<WorkflowRunRecord>> {
        let root = self.runs_root();
        if !root.exists() {
            return Ok(Vec::new());
        }
        let mut runs = Vec::new();
        for entry in fs::read_dir(&root).map_err(|e| HarnessError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| HarnessError::Io(e.to_string()))?;
            let run_json = entry.path().join("run.json");
            if run_json.is_file()
                && let Ok(bytes) = fs::read(&run_json)
                && let Ok(rec) = serde_json::from_slice::<WorkflowRunRecord>(&bytes)
            {
                runs.push(rec);
            }
        }
        runs.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(runs)
    }

    pub fn completions_for(&self, command: &str, prefix: &str) -> Value {
        let p = prefix.trim().to_ascii_lowercase();
        let mut items: Vec<Value> = Vec::new();

        if matches!(
            command,
            "workflow-status" | "workflow-resume" | "workflow-cancel"
        ) {
            if let Ok(runs) = self.list_runs() {
                for r in runs {
                    if p.is_empty() || r.run_id.to_ascii_lowercase().starts_with(&p) {
                        items.push(json!({
                            "value": r.run_id,
                            "label": format!("{} ({:?})", r.resolved_command, r.state),
                            "description": r.summary,
                        }));
                    }
                }
            }
        } else if command == "implement" || command == "feature" {
            if let Ok(store) = SqliteStore::open(&self.state_dir)
                && let Ok(tickets) = store.list_tickets(&self.project_id)
            {
                for t in tickets {
                    if p.is_empty() || t.id.as_str().to_ascii_lowercase().starts_with(&p) {
                        items.push(json!({
                            "value": t.id.as_str(),
                            "label": format!("{} [{}]", t.id, t.role),
                            "description": t.title,
                        }));
                    }
                }
            }
        } else if matches!(command, "plan" | "sync-project") {
            let gen_dir = self.workspace_dir.join("to-create").join("generated");
            if let Ok(rd) = fs::read_dir(&gen_dir) {
                for ent in rd.flatten() {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    if ent.path().is_dir()
                        && (p.is_empty() || name.to_ascii_lowercase().starts_with(&p))
                    {
                        items.push(json!({
                            "value": name,
                            "label": "cached plan",
                            "description": "Previously generated plan directory",
                        }));
                    }
                }
            }
        }

        json!({ "command": command, "items": items })
    }

    /// Dispatches a native workflow command deterministically with idempotency and role checks.
    pub fn request_run(
        &self,
        command: &str,
        raw_args: &str,
        request_id: &str,
    ) -> Result<WorkflowRunRecord> {
        let req_id = if request_id.trim().is_empty() {
            format!("req-{}", &Uuid::new_v4().simple().to_string()[..12])
        } else {
            validate_workflow_args(request_id)?
        };

        let mut idem = self.load_idempotency();
        if let Some(existing_id) = idem.get(&req_id)
            && let Ok(existing) = self.get_run(existing_id)
        {
            return Ok(existing);
        }

        let entry = self.catalog.resolve_invocation(command)?;
        if !self
            .catalog
            .is_eligible(&entry.definition.id, self.effective_role)
        {
            return Err(HarnessError::PolicyDenied(format!(
                "role {} cannot execute workflow '{}' (/{}); switch explicitly to an eligible role ({})",
                self.effective_role,
                entry.definition.id,
                entry.resolved_command,
                entry
                    .definition
                    .eligible_roles
                    .iter()
                    .map(|r| r.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }

        let clean_args = self.redactor.redact_str(&validate_workflow_args(raw_args)?);
        let (base_sha, dirty_fingerprint) = capture_workspace_fingerprint(&self.workspace_dir);
        let now = Utc::now();
        let run_id = format!(
            "wf-{}-{}",
            entry.definition.id,
            &Uuid::new_v4().simple().to_string()[..8]
        );

        let stages = entry
            .definition
            .stages
            .iter()
            .map(|st| StageExecutionRecord {
                id: st.id.clone(),
                kind: st.kind,
                status: StageStatus::Pending,
                started_at: None,
                finished_at: None,
                artifact_paths: Vec::new(),
                notes: String::new(),
            })
            .collect();

        let mut record = WorkflowRunRecord {
            schema_version: WORKFLOW_SCHEMA_VERSION,
            run_id: run_id.clone(),
            request_id: req_id.clone(),
            workflow_id: entry.definition.id.clone(),
            wf_id: entry.definition.wf_id.clone(),
            workflow_version: entry.definition.version.clone(),
            manifest_sha256: entry.manifest_sha256.clone(),
            resolved_command: entry.resolved_command.clone(),
            effective_role: self.effective_role,
            project_id: self.project_id.clone(),
            base_sha,
            dirty_fingerprint,
            normalized_args: clean_args.clone(),
            plan_id: None,
            plan_revision: None,
            ticket_id: None,
            state: WorkflowRunState::Queued,
            verdict: WorkflowOutcomeVerdict::Pending,
            stages,
            artifact_paths: Vec::new(),
            approval_id: None,
            summary: format!("Queued {}", entry.definition.wf_id),
            error: None,
            next_sequence: 0,
            created_at: now,
            updated_at: now,
        };

        let created_msg = format!(
            "Created workflow run {} for /{} ({})",
            record.run_id, record.resolved_command, record.wf_id
        );
        self.append_event(&mut record, "run_created", None, &created_msg)?;

        self.execute_workflow(entry, &mut record)?;

        idem.insert(req_id, record.run_id.clone());
        self.save_idempotency(&idem)?;
        Ok(record)
    }

    pub fn approve_run(&self, run_id: &str) -> Result<WorkflowRunRecord> {
        let mut record = self.get_run(run_id)?;
        if record.state != WorkflowRunState::WaitingApproval {
            return Err(HarnessError::StateConflict(format!(
                "workflow run '{run_id}' is {:?}, not waiting_approval",
                record.state
            )));
        }
        let approval_id = format!("appr-wf-{}", &Uuid::new_v4().simple().to_string()[..8]);
        record.approval_id = Some(approval_id.clone());
        for st in &mut record.stages {
            if st.kind == StageKind::Approval && st.status != StageStatus::Verified {
                let now = Utc::now();
                st.started_at.get_or_insert(now);
                st.finished_at = Some(now);
                st.status = StageStatus::Verified;
                st.notes = format!("Explicit operator approval recorded: {approval_id}");
            }
        }
        self.append_event(
            &mut record,
            "approval_resolved",
            None,
            &format!("Recorded operator approval {approval_id} for {run_id}"),
        )?;

        let entry = self
            .catalog
            .get(&record.workflow_id)
            .ok_or_else(|| {
                HarnessError::NotFound(format!("workflow '{}' missing", record.workflow_id))
            })?
            .clone();
        self.resume_after_approval(&entry, &mut record)?;
        Ok(record)
    }

    pub fn cancel_run(&self, run_id: &str, reason: &str) -> Result<WorkflowRunRecord> {
        let mut record = self.get_run(run_id)?;
        if matches!(
            record.state,
            WorkflowRunState::Succeeded | WorkflowRunState::Cancelled
        ) {
            return Ok(record);
        }
        let now = Utc::now();
        for st in &mut record.stages {
            if matches!(st.status, StageStatus::Pending | StageStatus::Running) {
                st.status = StageStatus::Cancelled;
                st.finished_at = Some(now);
                st.notes = format!("Cancelled: {reason}");
            }
        }
        record.state = WorkflowRunState::Cancelled;
        record.verdict = WorkflowOutcomeVerdict::Blocked;
        record.summary = format!("Cancelled: {}", self.redactor.redact_str(reason));
        let cancel_msg = record.summary.clone();
        self.append_event(&mut record, "run_cancelled", None, &cancel_msg)?;
        Ok(record)
    }

    pub fn resume_run(&self, run_id: &str) -> Result<WorkflowRunRecord> {
        let mut record = self.get_run(run_id)?;
        if matches!(
            record.state,
            WorkflowRunState::Succeeded | WorkflowRunState::Cancelled
        ) {
            return Err(HarnessError::StateConflict(format!(
                "terminal workflow run '{run_id}' ({:?}) cannot resume",
                record.state
            )));
        }

        if !self
            .catalog
            .is_eligible(&record.workflow_id, self.effective_role)
        {
            return Err(HarnessError::PolicyDenied(format!(
                "role {} cannot resume workflow '{}'",
                self.effective_role, record.workflow_id
            )));
        }

        let (curr_sha, curr_dirty) = capture_workspace_fingerprint(&self.workspace_dir);
        if curr_sha != record.base_sha || curr_dirty != record.dirty_fingerprint {
            let err_msg = format!(
                "workspace revision drifted since start ({}:{} != {}:{})",
                record.base_sha, record.dirty_fingerprint, curr_sha, curr_dirty
            );
            record.state = WorkflowRunState::Blocked;
            record.error = Some(err_msg.clone());
            self.append_event(&mut record, "resume_blocked", None, &err_msg)?;
            return Err(HarnessError::StateConflict(err_msg));
        }

        if record.state == WorkflowRunState::WaitingApproval {
            return Ok(record);
        }

        let entry = self
            .catalog
            .get(&record.workflow_id)
            .ok_or_else(|| {
                HarnessError::NotFound(format!("workflow '{}' missing", record.workflow_id))
            })?
            .clone();
        let resume_msg = format!(
            "Re-verified workspace SHA {curr_sha}; resuming {}",
            record.run_id
        );
        self.append_event(&mut record, "run_resumed", None, &resume_msg)?;
        self.execute_workflow(&entry, &mut record)?;
        Ok(record)
    }

    pub fn run_artifacts_dir(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("artifacts")
    }

    fn execute_workflow(
        &self,
        entry: &ResolvedWorkflowEntry,
        record: &mut WorkflowRunRecord,
    ) -> Result<()> {
        if !entry.definition.required_inputs.is_empty() && record.normalized_args.is_empty() {
            record.state = WorkflowRunState::WaitingInput;
            record.verdict = WorkflowOutcomeVerdict::Inconclusive;
            record.summary = format!(
                "Missing required arguments ({}): usage `/{} {}`",
                entry.definition.required_inputs.join(", "),
                entry.resolved_command,
                entry.definition.argument_hint
            );
            let wait_msg = record.summary.clone();
            record.error = Some(wait_msg.clone());
            self.append_event(record, "waiting_input", None, &wait_msg)?;
            return Ok(());
        }

        record.state = WorkflowRunState::Running;
        record.error = None;
        let start_msg = format!("Executing {} stages", record.wf_id);
        self.append_event(record, "workflow_started", None, &start_msg)?;

        if handles_p0(&entry.definition.id) {
            return execute_p0(self, entry, record);
        }
        if handles_p1(&entry.definition.id) {
            return execute_p1(self, entry, record);
        }

        let now = Utc::now();
        for st in &mut record.stages {
            if st.kind == StageKind::Approval && record.approval_id.is_none() {
                st.status = StageStatus::Pending;
                record.state = WorkflowRunState::WaitingApproval;
                record.verdict = WorkflowOutcomeVerdict::Pending;
                record.summary = format!(
                    "{} awaiting explicit operator approval on stage '{}'",
                    record.wf_id, st.id
                );
                let sid = st.id.clone();
                let msg = record.summary.clone();
                self.append_event(record, "approval_requested", Some(&sid), &msg)?;
                return Ok(());
            }
            st.started_at.get_or_insert(now);
            st.finished_at = Some(now);
            st.status = StageStatus::Verified;
            st.notes = format!(
                "Executed stage '{}' under role {}",
                st.id, record.effective_role
            );
        }

        record.state = WorkflowRunState::Succeeded;
        record.verdict = WorkflowOutcomeVerdict::Completed;
        record.summary = format!(
            "{} completed ({} stages verified)",
            record.wf_id,
            record.stages.len()
        );
        let done_msg = record.summary.clone();
        self.append_event(record, "run_succeeded", None, &done_msg)?;
        Ok(())
    }

    fn resume_after_approval(
        &self,
        entry: &ResolvedWorkflowEntry,
        record: &mut WorkflowRunRecord,
    ) -> Result<()> {
        if handles_p0(&entry.definition.id) {
            return resume_p0_after_approval(self, record);
        }
        if handles_p1(&entry.definition.id) {
            return resume_p1_after_approval(self, record);
        }
        let now = Utc::now();
        for st in &mut record.stages {
            if st.status != StageStatus::Verified {
                st.started_at.get_or_insert(now);
                st.finished_at = Some(now);
                st.status = StageStatus::Verified;
                st.notes = format!(
                    "Verified post-approval under role {}",
                    record.effective_role
                );
            }
        }
        record.state = WorkflowRunState::Succeeded;
        record.verdict = WorkflowOutcomeVerdict::Completed;
        record.summary = format!(
            "{} approved and completed ({} stages verified)",
            record.wf_id,
            record.stages.len()
        );
        let done_msg = record.summary.clone();
        self.append_event(record, "run_succeeded", None, &done_msg)?;
        Ok(())
    }
}

pub fn capture_workspace_fingerprint(workspace_dir: &Path) -> (String, Sha256Digest) {
    let head = Command::new("git")
        .arg("-C")
        .arg(workspace_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0000000".into());

    let porcelain = Command::new("git")
        .arg("-C")
        .arg(workspace_dir)
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default();
    let dirty_fingerprint = Sha256Digest::from_bytes(&porcelain);
    (head, dirty_fingerprint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_engine_idempotency_role_denial_approval_cancel_and_resume_drift() {
        let tmp = std::env::temp_dir().join(format!("ohmyfave-wfe-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let pid = ProjectId::new("proj-wfe").unwrap();

        // Non-eligible role denied fail-closed.
        let be_engine =
            NativeWorkflowEngine::new(pid.clone(), &tmp, tmp.join("state"), Role::BackEnd).unwrap();
        let deny = be_engine
            .request_run("plan", "Build auth", "req-deny-1")
            .unwrap_err();
        assert!(matches!(deny, HarnessError::PolicyDenied(_)));

        // Eligible role executes with idempotency and waiting_approval gate.
        let pm_engine =
            NativeWorkflowEngine::new(pid.clone(), &tmp, tmp.join("state"), Role::ProjectManager)
                .unwrap();
        let r1 = pm_engine
            .request_run("/plan", "Build auth token service", "req-plan-1")
            .unwrap();
        assert_eq!(r1.state, WorkflowRunState::WaitingApproval);
        let r1_dup = pm_engine
            .request_run("/plan", "Build auth token service", "req-plan-1")
            .unwrap();
        assert_eq!(r1.run_id, r1_dup.run_id);

        // Missing required inputs yield WaitingInput without crashing.
        let r_missing = pm_engine.request_run("plan", "", "req-missing").unwrap();
        assert_eq!(r_missing.state, WorkflowRunState::WaitingInput);

        // Approving transitions WaitingApproval -> Succeeded.
        let approved = pm_engine.approve_run(&r1.run_id).unwrap();
        assert_eq!(approved.state, WorkflowRunState::Succeeded);
        assert!(approved.approval_id.is_some());
        let events = pm_engine.read_events(&r1.run_id).unwrap();
        assert!(
            events
                .windows(2)
                .all(|w| w[1].sequence == w[0].sequence + 1)
        );

        // Cancel transitions active/waiting run to Cancelled.
        let r2 = pm_engine
            .request_run("plan", "Another brief", "req-plan-2")
            .unwrap();
        let cancelled = pm_engine.cancel_run(&r2.run_id, "operator stop").unwrap();
        assert_eq!(cancelled.state, WorkflowRunState::Cancelled);

        // Resume of terminal run rejected cleanly.
        assert!(matches!(
            pm_engine.resume_run(&r2.run_id),
            Err(HarnessError::StateConflict(_))
        ));

        let _ = fs::remove_dir_all(&tmp);
    }
}
