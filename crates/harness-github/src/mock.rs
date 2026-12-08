use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use harness_core::{
    ApprovalRecord, BoxFuture, GitHubAdapter, GitHubMutationPreview, GitHubSyncReport,
    HarnessError, PlanRevision, Sha256Digest, TicketId,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockIssueRecord {
    pub issue_number: u64,
    pub node_id: String,
    pub project_item_id: Option<String>,
    pub ticket_id: TicketId,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct MockGitHubBehavior {
    pub simulate_timeout_after_first_create: bool,
    pub simulate_rate_limit: bool,
    pub inject_duplicate_marker: bool,
}

#[derive(Debug, Default)]
struct MockState {
    next_issue: u64,
    issues: BTreeMap<u64, MockIssueRecord>,
    timed_out_once: bool,
    behavior: MockGitHubBehavior,
}

/// Deterministic in-memory GitHub Issues & Projects v2 fake transport for offline tests.
#[derive(Debug, Clone, Default)]
pub struct MockGitHubAdapter {
    state: Arc<Mutex<MockState>>,
}

impl MockGitHubAdapter {
    pub fn new(behavior: MockGitHubBehavior) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                next_issue: 1,
                issues: BTreeMap::new(),
                timed_out_once: false,
                behavior,
            })),
        }
    }

    pub fn issue_count(&self) -> usize {
        self.state.lock().expect("lock").issues.len()
    }

    pub fn snapshot_issues(&self) -> Vec<MockIssueRecord> {
        self.state
            .lock()
            .expect("lock")
            .issues
            .values()
            .cloned()
            .collect()
    }

    pub fn marker_for(ticket_id: &TicketId) -> String {
        format!("<!-- harness:ticket-id={ticket_id} -->")
    }

    fn build_previews(plan: &PlanRevision) -> Vec<GitHubMutationPreview> {
        plan.tickets
            .iter()
            .map(|t| GitHubMutationPreview {
                ticket_id: t.id.clone(),
                action: "create_or_reconcile".into(),
                title: format!("[{}] {}", t.id, t.title),
                labels: vec![format!("role:{}", t.role), format!("{:?}", t.priority)],
                project_fields: vec![
                    ("Role".into(), t.role.to_string()),
                    ("Priority".into(), format!("{:?}", t.priority)),
                    ("Status".into(), "Todo".into()),
                ],
            })
            .collect()
    }
}

impl GitHubAdapter for MockGitHubAdapter {
    fn preview_sync<'a>(&'a self, plan: &'a PlanRevision) -> BoxFuture<'a, GitHubSyncReport> {
        Box::pin(async move {
            Ok(GitHubSyncReport {
                plan_id: plan.plan_id.clone(),
                dry_run: true,
                previews: Self::build_previews(plan),
                synced_issues: vec![],
                conflicts: vec![],
            })
        })
    }

    fn apply_sync<'a>(
        &'a self,
        plan: &'a PlanRevision,
        approval: &'a ApprovalRecord,
    ) -> BoxFuture<'a, GitHubSyncReport> {
        Box::pin(async move {
            if approval.consumed_at.is_some() {
                return Err(HarnessError::PolicyDenied(
                    "approval already consumed".into(),
                ));
            }
            if approval.expires_at < Utc::now() {
                return Err(HarnessError::PolicyDenied("approval expired".into()));
            }
            let expected_legacy =
                Sha256Digest::from_bytes(format!("{}:{}", plan.plan_id, plan.revision).as_bytes());
            if approval.canonical_arg_digest != plan.digest
                && approval.canonical_arg_digest != expected_legacy
            {
                return Err(HarnessError::PolicyDenied(
                    "approval digest mismatch for plan revision".into(),
                ));
            }

            let mut guard = self.state.lock().expect("lock");
            if guard.behavior.simulate_rate_limit {
                return Err(HarnessError::Runtime(
                    "GitHub API rate limit exceeded".into(),
                ));
            }

            let previews = Self::build_previews(plan);
            let mut synced_issues = Vec::new();
            let mut conflicts = Vec::new();

            for t in &plan.tickets {
                let marker = Self::marker_for(&t.id);
                let matching: Vec<u64> = guard
                    .issues
                    .iter()
                    .filter(|(_, rec)| rec.body.contains(&marker))
                    .map(|(num, _)| *num)
                    .collect();

                if matching.len() > 1 || guard.behavior.inject_duplicate_marker {
                    conflicts.push(format!("duplicate external marker for {}", t.id));
                    continue;
                }

                let issue_num = if let Some(existing) = matching.first() {
                    *existing
                } else {
                    let num = guard.next_issue;
                    guard.next_issue += 1;
                    let rec = MockIssueRecord {
                        issue_number: num,
                        node_id: format!("I_kwDO_{num}"),
                        project_item_id: Some(format!("PVTI_{num}")),
                        ticket_id: t.id.clone(),
                        title: format!("[{}] {}", t.id, t.title),
                        body: format!("{marker}\n\n{}", t.description),
                        labels: vec![format!("role:{}", t.role)],
                        fields: BTreeMap::from([
                            ("Role".into(), t.role.to_string()),
                            ("Status".into(), "Todo".into()),
                        ]),
                    };
                    guard.issues.insert(num, rec);

                    if guard.behavior.simulate_timeout_after_first_create && !guard.timed_out_once {
                        guard.timed_out_once = true;
                        return Err(HarnessError::Runtime(
                            "simulated timeout after remote issue creation".into(),
                        ));
                    }
                    num
                };

                synced_issues.push((t.id.clone(), issue_num));
            }

            Ok(GitHubSyncReport {
                plan_id: plan.plan_id.clone(),
                dry_run: false,
                previews,
                synced_issues,
                conflicts,
            })
        })
    }
}
