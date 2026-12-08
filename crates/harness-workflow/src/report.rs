use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use harness_core::{
    AcceptanceId, ArtifactId, EvidenceKind, GitSha, HarnessError, PlanId, PlanRevision, ProjectId,
    RequirementId, Result, Role, RunId, RunStatus, Sha256Digest, TicketId, TicketStatus,
};
use harness_github::DraftPrSummary;
use harness_policy::{CostEstimate, Redactor};
use harness_store::SqliteStore;
use serde::{Deserialize, Serialize};

use crate::integration::ReviewPackage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    OfflineMock,
    LocalVerified,
    LiveService,
}

impl ExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecutionMode::OfflineMock => "offline-mock",
            ExecutionMode::LocalVerified => "local-verified",
            ExecutionMode::LiveService => "live-service",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionLabel {
    ReviewReady,
    Blocked,
    Done,
}

impl CompletionLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            CompletionLabel::ReviewReady => "review-ready",
            CompletionLabel::Blocked => "blocked",
            CompletionLabel::Done => "done",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateEvidenceSummary {
    pub profile: String,
    pub exit_code: i32,
    pub git_sha: GitSha,
    pub log_artifact_id: ArtifactId,
    pub log_sha256: Option<Sha256Digest>,
    pub passed: bool,
    pub evidence_kind: EvidenceKind,
    pub invalidated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceabilityEntry {
    pub requirement_id: RequirementId,
    pub acceptance_id: AcceptanceId,
    pub ticket_id: TicketId,
    pub role: Role,
    pub ticket_status: TicketStatus,
    pub commit_sha: Option<GitSha>,
    pub gate: Option<GateEvidenceSummary>,
    pub github_issue_number: Option<u64>,
    pub draft_pr_number: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySummary {
    pub total_events: usize,
    pub allowed: usize,
    pub denied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub plan_id: Option<PlanId>,
    pub role: Role,
    pub run_status: RunStatus,
    pub execution_mode: ExecutionMode,
    pub completion_label: CompletionLabel,
    pub cost_estimate: String,
    pub elapsed_seconds: i64,
    pub integration_sha: Option<GitSha>,
    pub draft_pr: Option<DraftPrSummary>,
    pub traceability: Vec<TraceabilityEntry>,
    pub policy_summary: PolicySummary,
    pub unresolved_issues: Vec<String>,
    pub next_actions: Vec<String>,
    pub generated_at: DateTime<Utc>,
}

pub struct RunReportParams<'a> {
    pub store: &'a SqliteStore,
    pub project_id: &'a ProjectId,
    pub run_id: &'a RunId,
    pub plan: Option<&'a PlanRevision>,
    pub review_package: Option<&'a ReviewPackage>,
    pub commit_by_ticket: &'a BTreeMap<TicketId, GitSha>,
    pub execution_mode: ExecutionMode,
    pub cost: CostEstimate,
    pub extra_unresolved: Vec<String>,
}

impl RunReport {
    pub fn build_from_store(params: RunReportParams<'_>) -> Result<Self> {
        let run = params.store.get_run(params.project_id, params.run_id)?;
        let tickets = params.store.list_tickets(params.project_id)?;
        let mappings: BTreeMap<TicketId, u64> = params
            .store
            .list_github_mappings(params.project_id)?
            .into_iter()
            .map(|m| (m.ticket_id, m.issue_number))
            .collect();
        let events = params
            .store
            .list_tool_events(params.project_id, params.run_id)?;

        let allowed = events.iter().filter(|e| e.decision == "allow").count();
        let denied = events
            .iter()
            .filter(|e| e.decision == "deny" || e.decision == "needs_approval")
            .count();

        let integration_sha = params.review_package.map(|p| p.integration_sha.clone());
        let draft_pr = params.review_package.and_then(|p| p.draft_pr.clone());

        let mut traceability = Vec::new();
        let mut unresolved = params.extra_unresolved;

        let ticket_list: Vec<_> = if let Some(p) = params.plan {
            let mut merged = Vec::new();
            let by_id: BTreeMap<TicketId, _> =
                tickets.into_iter().map(|t| (t.id.clone(), t)).collect();
            for pt in &p.tickets {
                merged.push(by_id.get(&pt.id).cloned().unwrap_or_else(|| pt.clone()));
            }
            merged
        } else {
            tickets
        };

        for t in &ticket_list {
            let gates = params.store.list_gate_results(params.project_id, &t.id)?;
            let gate_summary = gates.last().map(|(vr, inv)| {
                let log_sha = params
                    .store
                    .get_artifact_ref(params.project_id, &vr.log_artifact_id)
                    .ok()
                    .map(|a| a.sha256);
                GateEvidenceSummary {
                    profile: vr.profile.clone(),
                    exit_code: vr.exit_code,
                    git_sha: vr.git_sha.clone(),
                    log_artifact_id: vr.log_artifact_id.clone(),
                    log_sha256: log_sha,
                    passed: vr.passed,
                    evidence_kind: vr.evidence_kind,
                    invalidated: inv.is_some(),
                }
            });

            if matches!(t.status, TicketStatus::Blocked | TicketStatus::Failed) {
                unresolved.push(format!("Ticket {} is {:?}", t.id, t.status));
            }
            if let Some(ref g) = gate_summary
                && (!g.passed || g.invalidated)
            {
                unresolved.push(format!(
                    "Ticket {} verification gate '{}' on {} passed={} invalidated={}",
                    t.id, g.profile, g.git_sha, g.passed, g.invalidated
                ));
            }

            let commit_sha = params
                .commit_by_ticket
                .get(&t.id)
                .cloned()
                .or_else(|| integration_sha.clone());
            let issue_num = mappings.get(&t.id).copied();
            let pr_num = draft_pr.as_ref().map(|pr| pr.number);

            let req_id = t.requirement_ids.first().cloned().ok_or_else(|| {
                HarnessError::Validation(format!("ticket {} missing req id", t.id))
            })?;
            for ac_id in &t.acceptance_ids {
                traceability.push(TraceabilityEntry {
                    requirement_id: req_id.clone(),
                    acceptance_id: ac_id.clone(),
                    ticket_id: t.id.clone(),
                    role: t.role,
                    ticket_status: t.status,
                    commit_sha: commit_sha.clone(),
                    gate: gate_summary.clone(),
                    github_issue_number: issue_num,
                    draft_pr_number: pr_num,
                });
            }
        }

        let any_blocked_or_failed = ticket_list
            .iter()
            .any(|t| matches!(t.status, TicketStatus::Blocked | TicketStatus::Failed))
            || matches!(
                run.status,
                RunStatus::Blocked | RunStatus::Failed | RunStatus::Canceled
            )
            || !unresolved.is_empty();

        let all_done =
            !ticket_list.is_empty() && ticket_list.iter().all(|t| t.status == TicketStatus::Done);

        let completion_label = if any_blocked_or_failed {
            CompletionLabel::Blocked
        } else if all_done && draft_pr.as_ref().is_some_and(|p| !p.draft) {
            CompletionLabel::Done
        } else {
            CompletionLabel::ReviewReady
        };

        let cost_estimate = match params.cost {
            CostEstimate::Unknown { .. } => "unknown".to_string(),
            CostEstimate::KnownMicrodollars { amount } => {
                format!("${:.6}", amount as f64 / 1_000_000.0)
            }
        };

        let mut next_actions = Vec::new();
        if !unresolved.is_empty() {
            next_actions.push("Resolve blocked tickets/gates and rerun verification".into());
        } else if completion_label == CompletionLabel::ReviewReady {
            next_actions
                .push("Operator review package ready; approve merge/release manually".into());
        }

        let now = Utc::now();
        let elapsed_seconds = (now - run.created_at).num_seconds().max(0);

        Ok(Self {
            project_id: params.project_id.clone(),
            run_id: params.run_id.clone(),
            plan_id: params
                .plan
                .map(|p| p.plan_id.clone())
                .or(run.plan_id.clone()),
            role: run.role,
            run_status: run.status,
            execution_mode: params.execution_mode,
            completion_label,
            cost_estimate,
            elapsed_seconds,
            integration_sha,
            draft_pr,
            traceability,
            policy_summary: PolicySummary {
                total_events: events.len(),
                allowed,
                denied,
            },
            unresolved_issues: unresolved,
            next_actions,
            generated_at: now,
        })
    }

    pub fn render_json_redacted(&self, redactor: &Redactor) -> Result<String> {
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| HarnessError::Validation(format!("serialize RunReport: {e}")))?;
        Ok(redactor.redact_str(&raw))
    }

    pub fn render_markdown_redacted(&self, redactor: &Redactor) -> String {
        let mut md = format!(
            "# Software House Harness Report (`{}`)\n\n- **Project**: `{}`\n- **Plan**: `{}`\n- **Execution Mode**: `{}`\n- **Completion Label**: `{}`\n- **Run Status**: `{:?}`\n- **Cost Estimate**: `{}`\n- **Elapsed Seconds**: {}\n- **Integration SHA**: `{}`\n- **Policy Events**: total={}, allowed={}, denied={}\n\n## Traceability Matrix\n\n| REQ | AC | Ticket | Role | Status | Commit SHA | Gate Evidence | GitHub Issue | Draft PR |\n|---|---|---|---|---|---|---|---|---|\n",
            self.run_id,
            self.project_id,
            self.plan_id.as_ref().map(|p| p.as_str()).unwrap_or("none"),
            self.execution_mode.as_str(),
            self.completion_label.as_str(),
            self.run_status,
            self.cost_estimate,
            self.elapsed_seconds,
            self.integration_sha
                .as_ref()
                .map(|s| s.as_str())
                .unwrap_or("none"),
            self.policy_summary.total_events,
            self.policy_summary.allowed,
            self.policy_summary.denied,
        );

        for row in &self.traceability {
            let sha_s = row
                .commit_sha
                .as_ref()
                .map(|s| &s.as_str()[..8.min(s.as_str().len())])
                .unwrap_or("-");
            let gate_s = match &row.gate {
                Some(g) => format!(
                    "{} pass={} inv={} log={}",
                    g.profile, g.passed, g.invalidated, g.log_artifact_id
                ),
                None => "none".into(),
            };
            let issue_s = row
                .github_issue_number
                .map(|n| format!("#{n}"))
                .unwrap_or_else(|| "local/none".into());
            let pr_s = row
                .draft_pr_number
                .map(|n| format!("#{n} (draft)"))
                .unwrap_or_else(|| "local/none".into());
            md.push_str(&format!(
                "| {} | {} | {} | {} | {:?} | {} | {} | {} | {} |\n",
                row.requirement_id,
                row.acceptance_id,
                row.ticket_id,
                row.role,
                row.ticket_status,
                sha_s,
                gate_s,
                issue_s,
                pr_s
            ));
        }

        if !self.unresolved_issues.is_empty() {
            md.push_str("\n## Unresolved Issues\n\n");
            for item in &self.unresolved_issues {
                md.push_str(&format!("- {item}\n"));
            }
        }
        if !self.next_actions.is_empty() {
            md.push_str("\n## Next Actions\n\n");
            for act in &self.next_actions {
                md.push_str(&format!("- {act}\n"));
            }
        }

        redactor.redact_str(&md)
    }
}
