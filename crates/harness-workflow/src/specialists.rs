use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use chrono::Utc;
use harness_core::{
    ArtifactId, ArtifactStore, Capability, CommandExecutionEvidence, ContractSchema, GitSha,
    Handoff, HandoffOutcome, HarnessError, PlanRevision, ProjectId, PutArtifactRequest, Result,
    Role, RunId, SafePathPattern, SessionId, Sha256Digest, Ticket, TicketStatus,
    validate_against_schema,
};
use harness_policy::DefaultPolicyEngine;
use harness_store::{LocalArtifactStore, SqliteStore};
use harness_workspace::{
    AcquireWorktreeRequest, CommandBroker, CommandOutput, CommandProfile, ExecutionBoundary,
    FsBroker, SessionIdentity, WorktreeHandle, WorktreeManager, resolve_confined_path,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) fn poll_immediate<T>(mut fut: harness_core::BoxFuture<'_, T>) -> Result<T> {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    match fut.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(res) => res,
        std::task::Poll::Pending => Err(HarnessError::Runtime(
            "unexpected pending artifact store future".into(),
        )),
    }
}

/// Toolkit exposed to a specialist executor backed strictly by policy-enforced brokers.
pub struct SpecialistToolkit<'a> {
    fs: FsBroker<'a, DefaultPolicyEngine>,
    commands: CommandBroker<'a, DefaultPolicyEngine>,
    artifacts: &'a LocalArtifactStore,
    project_id: &'a ProjectId,
    run_id: &'a RunId,
    role: Role,
    base_sha: &'a GitSha,
    recorded_evidence: Vec<CommandExecutionEvidence>,
    recorded_artifacts: Vec<ArtifactId>,
}

impl<'a> SpecialistToolkit<'a> {
    pub fn read_file(&self, rel_path: &str) -> Result<String> {
        self.fs.read_file(rel_path)
    }

    pub fn write_file(&self, rel_path: &str, content: &str) -> Result<()> {
        let cap = match self.role {
            Role::BackEnd => Capability::WriteBackendSource,
            Role::FrontEnd => Capability::WriteFrontendSource,
            Role::Testing => Capability::WriteTestArtifacts,
            _ => {
                return Err(HarnessError::PolicyDenied(format!(
                    "role {} is not permitted to write source files",
                    self.role
                )));
            }
        };
        self.fs.write_file(cap, rel_path, content, None)
    }

    pub fn patch_file(&self, rel_path: &str, target: &str, replacement: &str) -> Result<()> {
        let cap = match self.role {
            Role::BackEnd => Capability::WriteBackendSource,
            Role::FrontEnd => Capability::WriteFrontendSource,
            Role::Testing => Capability::WriteTestArtifacts,
            _ => {
                return Err(HarnessError::PolicyDenied(format!(
                    "role {} is not permitted to patch source files",
                    self.role
                )));
            }
        };
        self.fs.patch_file(cap, rel_path, target, replacement, None)
    }

    pub fn list_dir(&self, rel_path: &str) -> Result<Vec<String>> {
        self.fs.list_dir(rel_path)
    }

    /// Runs an operator-configured command profile and stores its raw output as a content-addressed artifact.
    pub fn run_profile(
        &mut self,
        profile_name: &str,
        extra_args: &[String],
    ) -> Result<CommandOutput> {
        let out = self.commands.run_profile(profile_name, extra_args, &[])?;
        let log_body = format!(
            "profile: {}\nexit_code: {}\ntimed_out: {}\n\n--- STDOUT ---\n{}\n--- STDERR ---\n{}\n",
            out.profile, out.exit_code, out.timed_out, out.stdout, out.stderr
        );
        let rel = format!(
            "logs/{}/{}-{}.log",
            self.run_id.as_str(),
            self.role.as_str(),
            profile_name
        );
        let art = poll_immediate(self.artifacts.put_bytes(PutArtifactRequest {
            project_id: self.project_id,
            owner_role: self.role,
            run_id: self.run_id,
            relative_path: &rel,
            media_type: "text/plain",
            provenance: "command-broker",
            bytes: log_body.as_bytes(),
        }))?;
        self.recorded_artifacts.push(art.id.clone());
        self.recorded_evidence.push(CommandExecutionEvidence {
            profile: out.profile.clone(),
            exit_code: out.exit_code,
            log_artifact_id: art.id,
            passed: !out.timed_out && out.exit_code == 0,
        });
        Ok(out)
    }

    pub fn base_sha(&self) -> &GitSha {
        self.base_sha
    }

    pub fn recorded_evidence(&self) -> &[CommandExecutionEvidence] {
        &self.recorded_evidence
    }

    pub fn recorded_artifacts(&self) -> &[ArtifactId] {
        &self.recorded_artifacts
    }

    pub fn store_screenshot_evidence(
        &mut self,
        relative_path: &str,
        png_bytes: &[u8],
    ) -> Result<ScreenshotEvidenceClaim> {
        if self.role != Role::FrontEnd {
            return Err(HarnessError::PolicyDenied(format!(
                "only FrontEnd may store UI screenshot evidence (got {})",
                self.role
            )));
        }
        let art = poll_immediate(self.artifacts.put_bytes(PutArtifactRequest {
            project_id: self.project_id,
            owner_role: self.role,
            run_id: self.run_id,
            relative_path,
            media_type: "image/png",
            provenance: "frontend-browser-preview",
            bytes: png_bytes,
        }))?;
        self.recorded_artifacts.push(art.id.clone());
        Ok(ScreenshotEvidenceClaim {
            artifact_id: art.id,
            expected_sha256: art.sha256,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiStateChecklist {
    pub loading: bool,
    pub empty: bool,
    pub error: bool,
    pub success: bool,
    pub accessibility_checked: bool,
}

impl UiStateChecklist {
    pub fn all_required_covered(&self) -> bool {
        self.loading && self.empty && self.error && self.success
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotEvidenceClaim {
    pub artifact_id: ArtifactId,
    pub expected_sha256: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontendEvidence {
    pub ui_states: UiStateChecklist,
    pub screenshots: Vec<ScreenshotEvidenceClaim>,
}

/// Output produced by an executor (either structured handoff JSON Value or raw proposal).
#[derive(Debug, Clone)]
pub struct SpecialistProposal {
    pub raw_handoff_json: Value,
    pub contract_revision_proposal: Option<String>,
    pub frontend_evidence: Option<FrontendEvidence>,
}

impl SpecialistProposal {
    pub fn with_handoff(raw_handoff_json: Value) -> Self {
        Self {
            raw_handoff_json,
            contract_revision_proposal: None,
            frontend_evidence: None,
        }
    }
}

/// Abstraction over real Pi RPC role session execution vs deterministic fixture executors.
pub trait RoleAgentExecutor: Send + Sync {
    fn execute_ticket(
        &self,
        ticket: &Ticket,
        plan: &PlanRevision,
        toolkit: &mut SpecialistToolkit<'_>,
        worktree_path: &Path,
    ) -> Result<SpecialistProposal>;
}

#[derive(Debug, Clone)]
pub struct SpecialistContext<'a> {
    pub store: &'a SqliteStore,
    pub artifacts: &'a LocalArtifactStore,
    pub policy: &'a DefaultPolicyEngine,
    pub worktree_mgr: &'a WorktreeManager,
    pub boundary: ExecutionBoundary,
    pub command_profiles: Vec<CommandProfile>,
    pub project_id: &'a ProjectId,
    pub run_id: &'a RunId,
    pub base_sha: &'a GitSha,
    pub attempt_no: u32,
    pub policy_revision: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistRunOutcome {
    pub ticket: Ticket,
    pub handoff: Handoff,
    pub branch_name: String,
    pub commit_sha: GitSha,
    pub contract_proposal_artifact: Option<ArtifactId>,
}

pub struct BackendRunner<E: RoleAgentExecutor> {
    executor: Arc<E>,
}

impl<E: RoleAgentExecutor> BackendRunner<E> {
    pub fn new(executor: Arc<E>) -> Self {
        Self { executor }
    }

    pub fn run(
        &self,
        ctx: &SpecialistContext<'_>,
        ticket: &Ticket,
        plan: &PlanRevision,
    ) -> Result<SpecialistRunOutcome> {
        if ticket.role != Role::BackEnd {
            return Err(HarnessError::PolicyDenied(format!(
                "BackendRunner cannot execute ticket {} owned by {}",
                ticket.id, ticket.role
            )));
        }
        execute_specialist_ticket(Role::BackEnd, &*self.executor, ctx, ticket, plan)
    }
}

pub struct FrontendRunner<E: RoleAgentExecutor> {
    executor: Arc<E>,
}

impl<E: RoleAgentExecutor> FrontendRunner<E> {
    pub fn new(executor: Arc<E>) -> Self {
        Self { executor }
    }

    pub fn run(
        &self,
        ctx: &SpecialistContext<'_>,
        ticket: &Ticket,
        plan: &PlanRevision,
    ) -> Result<SpecialistRunOutcome> {
        if ticket.role != Role::FrontEnd {
            return Err(HarnessError::PolicyDenied(format!(
                "FrontendRunner cannot execute ticket {} owned by {}",
                ticket.id, ticket.role
            )));
        }
        execute_specialist_ticket(Role::FrontEnd, &*self.executor, ctx, ticket, plan)
    }
}

pub(crate) fn execute_specialist_ticket<E: RoleAgentExecutor + ?Sized>(
    role: Role,
    executor: &E,
    ctx: &SpecialistContext<'_>,
    ticket: &Ticket,
    plan: &PlanRevision,
) -> Result<SpecialistRunOutcome> {
    if !matches!(
        ticket.status,
        TicketStatus::Approved | TicketStatus::Queued | TicketStatus::Running
    ) {
        return Err(HarnessError::StateConflict(format!(
            "ticket {} is {:?}, cannot start specialist execution",
            ticket.id, ticket.status
        )));
    }

    let handle = ctx.worktree_mgr.acquire_worktree(AcquireWorktreeRequest {
        project_id: ctx.project_id,
        run_id: ctx.run_id,
        ticket_id: &ticket.id,
        role,
        attempt_no: ctx.attempt_no,
        base_sha: ctx.base_sha,
        write_paths: ticket.scope.write_paths.clone(),
    })?;

    // Guarantee cleanup of worktree & lease on every exit path (branch remains preserved in Git).
    let res = run_inside_worktree(role, executor, ctx, ticket, plan, &handle);
    let _ = ctx.worktree_mgr.release_worktree(&handle);
    res
}

fn run_inside_worktree<E: RoleAgentExecutor + ?Sized>(
    role: Role,
    executor: &E,
    ctx: &SpecialistContext<'_>,
    ticket: &Ticket,
    plan: &PlanRevision,
    handle: &WorktreeHandle,
) -> Result<SpecialistRunOutcome> {
    let mut stored_ticket = ctx.store.get_ticket(ctx.project_id, &ticket.id)?;
    if stored_ticket.status == TicketStatus::Approved {
        stored_ticket = ctx.store.transition_ticket_cas(
            ctx.project_id,
            &ticket.id,
            stored_ticket.revision,
            TicketStatus::Queued,
        )?;
    }
    if stored_ticket.status == TicketStatus::Queued {
        stored_ticket = ctx.store.transition_ticket_cas(
            ctx.project_id,
            &ticket.id,
            stored_ticket.revision,
            TicketStatus::Running,
        )?;
    }

    let identity = SessionIdentity {
        project_id: ctx.project_id.clone(),
        run_id: ctx.run_id.clone(),
        session_id: SessionId::new(format!("sess-{}-{}", role.as_str(), ticket.id.as_str()))?,
        role,
        ticket_id: Some(ticket.id.clone()),
        policy_revision: ctx.policy_revision,
    };
    let fs_broker = FsBroker::new(&handle.worktree_path, ctx.policy, identity.clone());
    let cmd_broker = CommandBroker::new(
        &handle.worktree_path,
        ctx.policy,
        identity,
        ctx.command_profiles.clone(),
        ctx.boundary.clone(),
    )?;

    let mut toolkit = SpecialistToolkit {
        fs: fs_broker,
        commands: cmd_broker,
        artifacts: ctx.artifacts,
        project_id: ctx.project_id,
        run_id: ctx.run_id,
        role,
        base_sha: ctx.base_sha,
        recorded_evidence: Vec::new(),
        recorded_artifacts: Vec::new(),
    };

    if role == Role::FrontEnd {
        for contract_ref in &ticket.contract_refs {
            let resolved =
                resolve_confined_path(&handle.worktree_path, contract_ref).inspect_err(|_| {
                    let _ = ctx.store.transition_ticket_cas(
                        ctx.project_id,
                        &ticket.id,
                        stored_ticket.revision,
                        TicketStatus::Blocked,
                    );
                })?;
            if !resolved.is_file() {
                let _ = ctx.store.transition_ticket_cas(
                    ctx.project_id,
                    &ticket.id,
                    stored_ticket.revision,
                    TicketStatus::Blocked,
                );
                return Err(HarnessError::StateConflict(format!(
                    "frontend ticket {} blocked: missing agreed API contract '{}'",
                    ticket.id, contract_ref
                )));
            }
        }
    }

    let proposal = match executor.execute_ticket(ticket, plan, &mut toolkit, &handle.worktree_path)
    {
        Ok(p) => p,
        Err(err) => {
            let _ = ctx.store.transition_ticket_cas(
                ctx.project_id,
                &ticket.id,
                stored_ticket.revision,
                TicketStatus::Blocked,
            );
            return Err(err);
        }
    };

    // Validate structured JSON Handoff against handoff.v1.schema.json.
    validate_against_schema(ContractSchema::HandoffV1, &proposal.raw_handoff_json)?;
    let handoff: Handoff = serde_json::from_value(proposal.raw_handoff_json)
        .map_err(|e| HarnessError::Validation(format!("deserialize handoff: {e}")))?;

    if handoff.ticket_id != ticket.id || handoff.role != role || handoff.base_sha != *ctx.base_sha {
        return Err(HarnessError::Validation(format!(
            "handoff identity mismatch for ticket {} / role {role}",
            ticket.id
        )));
    }

    // Handle ContractRevisionProposed escalation cleanly without mutating sibling/contract files.
    if handoff.outcome == HandoffOutcome::ContractRevisionProposed {
        let note = proposal
            .contract_revision_proposal
            .unwrap_or_else(|| "Contract revision requested by specialist".into());
        let rel = format!("proposals/{}/contract-revision.md", ticket.id.as_str());
        let art = poll_immediate(ctx.artifacts.put_bytes(PutArtifactRequest {
            project_id: ctx.project_id,
            owner_role: role,
            run_id: ctx.run_id,
            relative_path: &rel,
            media_type: "text/markdown",
            provenance: "specialist-contract-proposal",
            bytes: note.as_bytes(),
        }))?;
        let blocked = ctx.store.transition_ticket_cas(
            ctx.project_id,
            &ticket.id,
            stored_ticket.revision,
            TicketStatus::Blocked,
        )?;
        return Ok(SpecialistRunOutcome {
            ticket: blocked,
            handoff,
            branch_name: handle.branch_name.clone(),
            commit_sha: ctx.base_sha.clone(),
            contract_proposal_artifact: Some(art.id),
        });
    }

    // Verify all changed files in the worktree (via git status) match ticket scope & declared changed_files.
    let actual_changed = list_worktree_changed_files(&handle.worktree_path)?;
    for path in &actual_changed {
        if DefaultPolicyEngine::is_protected_path(path) {
            return Err(HarnessError::PolicyDenied(format!(
                "specialist modified protected path '{path}'"
            )));
        }
        let in_ticket_scope = ticket.scope.write_paths.iter().any(|g| {
            let safe = SafePathPattern::new(path).ok();
            safe.as_ref().is_some_and(|_| glob_allows(g, path))
        });
        if !in_ticket_scope {
            return Err(HarnessError::PolicyDenied(format!(
                "specialist modified out-of-scope file '{path}' for ticket {}",
                ticket.id
            )));
        }
    }

    let declared: BTreeSet<&str> = handoff.changed_files.iter().map(|p| p.as_str()).collect();
    let actual: BTreeSet<&str> = actual_changed.iter().map(String::as_str).collect();
    if declared != actual {
        return Err(HarnessError::Validation(format!(
            "handoff changed_files ({declared:?}) does not match actual worktree diff ({actual:?})"
        )));
    }

    if handoff.outcome == HandoffOutcome::ReadyForIntegration {
        if handoff.tests.is_empty() || !handoff.tests.iter().any(|t| t.passed) {
            return Err(HarnessError::Validation(format!(
                "ticket {} cannot become ReadyForIntegration without at least one passing test run",
                ticket.id
            )));
        }
        for ev in &handoff.tests {
            let _ = ctx
                .store
                .get_artifact_ref(ctx.project_id, &ev.log_artifact_id)?;
        }
        if role == Role::FrontEnd {
            verify_frontend_evidence(ctx, &handoff, proposal.frontend_evidence.as_ref())?;
        }
    }

    let commit_sha = commit_worktree_changes(
        &handle.worktree_path,
        &format!(
            "feat({}): implement {} ({})",
            role.as_str(),
            ticket.id,
            Utc::now().timestamp()
        ),
        ctx.base_sha,
        !actual_changed.is_empty(),
    )?;

    if !actual_changed.is_empty()
        && handoff.head_sha != commit_sha
        && handoff.head_sha == *ctx.base_sha
    {
        // Note: specialist handoff is typically emitted before harness commits the worktree; commit_sha is recorded cleanly below.
    }

    let next_status = match handoff.outcome {
        HandoffOutcome::ReadyForIntegration => TicketStatus::ImplementationReady,
        HandoffOutcome::Blocked | HandoffOutcome::ContractRevisionProposed => TicketStatus::Blocked,
        HandoffOutcome::Failed => TicketStatus::Failed,
    };
    let final_ticket = ctx.store.transition_ticket_cas(
        ctx.project_id,
        &ticket.id,
        stored_ticket.revision,
        next_status,
    )?;

    let mut finalized_handoff = handoff;
    finalized_handoff.head_sha = commit_sha.clone();

    Ok(SpecialistRunOutcome {
        ticket: final_ticket,
        handoff: finalized_handoff,
        branch_name: handle.branch_name.clone(),
        commit_sha,
        contract_proposal_artifact: None,
    })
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

fn list_worktree_changed_files(wt: &Path) -> Result<Vec<String>> {
    let out = Command::new("git")
        .args(["status", "--porcelain", "-uall"])
        .current_dir(wt)
        .output()
        .map_err(|e| HarnessError::Io(format!("git status: {e}")))?;
    if !out.status.success() {
        return Err(HarnessError::Runtime(format!(
            "git status failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.len() > 3 {
            let path_part = line[3..].trim().trim_matches('"');
            let clean = path_part.split(" -> ").last().unwrap_or(path_part);
            files.push(clean.replace('\\', "/"));
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn commit_worktree_changes(
    wt: &Path,
    message: &str,
    base_sha: &GitSha,
    has_changes: bool,
) -> Result<GitSha> {
    if !has_changes {
        return Ok(base_sha.clone());
    }
    let add = Command::new("git")
        .args(["add", "-A"])
        .current_dir(wt)
        .output()
        .map_err(|e| HarnessError::Io(format!("git add: {e}")))?;
    if !add.status.success() {
        return Err(HarnessError::Runtime(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        )));
    }
    let commit = Command::new("git")
        .args([
            "-c",
            "user.name=Harness Specialist",
            "-c",
            "user.email=specialist@harness.local",
            "commit",
            "-m",
            message,
        ])
        .current_dir(wt)
        .output()
        .map_err(|e| HarnessError::Io(format!("git commit: {e}")))?;
    if !commit.status.success() {
        return Err(HarnessError::Runtime(format!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        )));
    }
    let rev = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(wt)
        .output()
        .map_err(|e| HarnessError::Io(format!("git rev-parse HEAD: {e}")))?;
    GitSha::new(String::from_utf8_lossy(&rev.stdout).trim())
}

fn verify_frontend_evidence(
    ctx: &SpecialistContext<'_>,
    handoff: &Handoff,
    evidence: Option<&FrontendEvidence>,
) -> Result<()> {
    let ev = evidence.ok_or_else(|| {
        HarnessError::Validation(format!(
            "frontend ticket {} requires UiStateChecklist and verified evidence",
            handoff.ticket_id
        ))
    })?;
    if !ev.ui_states.all_required_covered() {
        return Err(HarnessError::Validation(format!(
            "frontend ticket {} must cover loading, empty, error, and success UI states",
            handoff.ticket_id
        )));
    }
    for claim in &ev.screenshots {
        if !handoff.artifact_ids.contains(&claim.artifact_id) {
            return Err(HarnessError::Validation(format!(
                "screenshot claim {} missing from handoff.artifact_ids",
                claim.artifact_id
            )));
        }
        let meta = ctx
            .store
            .get_artifact_ref(ctx.project_id, &claim.artifact_id)?;
        if meta.owner_role != Role::FrontEnd {
            return Err(HarnessError::PolicyDenied(format!(
                "screenshot artifact {} not owned by FrontEnd",
                claim.artifact_id
            )));
        }
        let bytes = poll_immediate(ctx.artifacts.get_bytes(ctx.project_id, &claim.artifact_id))?;
        let actual_sha = Sha256Digest::from_bytes(&bytes);
        if actual_sha != claim.expected_sha256 {
            return Err(HarnessError::Validation(format!(
                "screenshot {} digest mismatch: expected {}, actual {actual_sha}",
                claim.artifact_id, claim.expected_sha256
            )));
        }
    }
    Ok(())
}
