use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use harness_core::{
    ApprovalRecord, BoxFuture, GitHubAdapter, GitHubSyncReport, HarnessError, OperationId,
    PlanRevision, PlanStatus, Result, Sha256Digest, Ticket, TicketId,
};
use harness_store::{GitHubMappingRecord, OutboxOperationRecord, OutboxStatus, SqliteStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::client::{
    GitHubClient, GitHubHttpResponse, GitHubTransport, HttpMethod, ProjectSchema,
    RemoteIssueSummary, ResolvedProjectFieldValue, body_sha256, extract_ticket_markers,
    render_issue_body, resolve_ticket_project_fields, translate_labels,
};

#[derive(Debug, Clone)]
pub struct SyncPolicyConfig {
    pub max_rate_limit_retries: u32,
    pub backoff_base_ms: u64,
    pub report_output_path: Option<PathBuf>,
}

impl Default for SyncPolicyConfig {
    fn default() -> Self {
        Self {
            max_rate_limit_retries: 3,
            backoff_base_ms: 250,
            report_output_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTicketOutcome {
    pub ticket_id: TicketId,
    pub operation_id: OperationId,
    pub status: OutboxStatus,
    pub issue_number: Option<u64>,
    pub project_item_id: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPrSummary {
    pub number: u64,
    pub html_url: String,
    pub draft: bool,
    pub head_branch: String,
    pub base_branch: String,
}

pub struct GitHubOutboxPublisher<T: GitHubTransport> {
    client: GitHubClient<T>,
    store: Arc<SqliteStore>,
    config: SyncPolicyConfig,
}

impl<T: GitHubTransport> GitHubOutboxPublisher<T> {
    pub fn new(client: GitHubClient<T>, store: Arc<SqliteStore>, config: SyncPolicyConfig) -> Self {
        Self {
            client,
            store,
            config,
        }
    }

    pub fn client(&self) -> &GitHubClient<T> {
        &self.client
    }

    pub fn store(&self) -> &Arc<SqliteStore> {
        &self.store
    }

    pub async fn preview_sync(&self, plan: &PlanRevision) -> Result<GitHubSyncReport> {
        self.client.preview_sync(plan).await
    }

    /// Approval-gated durable publication and reconciliation for an approved plan revision.
    pub async fn apply_sync(
        &self,
        plan: &PlanRevision,
        approval: &ApprovalRecord,
    ) -> Result<GitHubSyncReport> {
        if plan.status != PlanStatus::Approved {
            return Err(HarnessError::StateConflict(format!(
                "plan {} rev {} is {:?}; only approved plans can sync to GitHub",
                plan.plan_id, plan.revision, plan.status
            )));
        }

        validate_and_consume_approval(&self.store, plan, approval, "github_sync")?;

        let schema = self.client.discover_project_schema().await?;
        let remote_issues = self.client.list_repo_issues().await?;
        let mut remote_by_marker: BTreeMap<String, Vec<&RemoteIssueSummary>> = BTreeMap::new();
        for issue in &remote_issues {
            for tid in extract_ticket_markers(&issue.body) {
                remote_by_marker.entry(tid).or_default().push(issue);
            }
        }

        let mut synced_issues = Vec::new();
        let mut conflicts = Vec::new();
        let mut outcomes = Vec::new();

        for ticket in &plan.tickets {
            let op_id =
                deterministic_op_id(&plan.project_id, &plan.plan_id, plan.revision, &ticket.id);
            let outcome = self
                .sync_single_ticket(
                    plan,
                    ticket,
                    &op_id,
                    &schema,
                    remote_by_marker
                        .get(ticket.id.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                )
                .await?;

            if let Some(issue_num) = outcome.issue_number
                && outcome.status == OutboxStatus::Succeeded
            {
                synced_issues.push((ticket.id.clone(), issue_num));
            } else if outcome.status != OutboxStatus::Succeeded {
                conflicts.push(format!(
                    "{} ({:?}): {}",
                    ticket.id, outcome.status, outcome.note
                ));
            }
            outcomes.push(outcome);
        }

        let report = GitHubSyncReport {
            plan_id: plan.plan_id.clone(),
            dry_run: false,
            previews: vec![],
            synced_issues,
            conflicts,
        };

        if let Some(path) = &self.config.report_output_path {
            write_sync_report(path, &report, &outcomes)?;
        }

        Ok(report)
    }

    /// Approval-gated draft pull request creation. Never auto-merges.
    pub async fn create_draft_pr(
        &self,
        plan: &PlanRevision,
        approval: &ApprovalRecord,
        head_branch: &str,
        base_branch: &str,
        title: &str,
        body: &str,
    ) -> Result<DraftPrSummary> {
        validate_and_consume_approval(&self.store, plan, approval, "create_draft_pr")?;
        let url = format!(
            "{}/repos/{}/{}/pulls",
            self.client.config().api_base_url,
            self.client.config().owner,
            self.client.config().repo
        );
        let payload = json!({
            "title": title,
            "head": head_branch,
            "base": base_branch,
            "body": body,
            "draft": true,
        });
        let resp = self
            .execute_with_backoff(HttpMethod::Post, &url, Some(payload))
            .await?;
        if resp.status >= 400 {
            return Err(HarnessError::Runtime(format!(
                "create draft PR failed HTTP {}: {}",
                resp.status, resp.body
            )));
        }
        let number = resp
            .body
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| HarnessError::Runtime("draft PR response missing number".into()))?;
        let html_url = resp
            .body
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let draft = resp
            .body
            .get("draft")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        Ok(DraftPrSummary {
            number,
            html_url,
            draft,
            head_branch: head_branch.to_string(),
            base_branch: base_branch.to_string(),
        })
    }

    async fn sync_single_ticket(
        &self,
        plan: &PlanRevision,
        ticket: &Ticket,
        op_id: &OperationId,
        schema: &ProjectSchema,
        remote_matches: &[&RemoteIssueSummary],
    ) -> Result<SyncTicketOutcome> {
        let desired_body = render_issue_body(ticket, plan);
        let desired_body_hash = body_sha256(&desired_body)?;
        let initial_payload = json!({
            "plan_revision": plan.revision,
            "desired_body_sha256": desired_body_hash.as_str(),
        });

        self.store.insert_outbox_op(&OutboxOperationRecord {
            id: op_id.clone(),
            project_id: plan.project_id.clone(),
            plan_id: plan.plan_id.clone(),
            ticket_id: ticket.id.clone(),
            kind: "github_ticket_sync".into(),
            status: OutboxStatus::Pending,
            revision: 0,
            attempts: 0,
            last_error: None,
            payload: initial_payload.clone(),
            updated_at: Utc::now(),
        })?;

        let existing_op = self
            .store
            .get_outbox_op(&plan.project_id, op_id)?
            .ok_or_else(|| HarnessError::NotFound(format!("outbox op missing: {op_id}")))?;
        if existing_op.status == OutboxStatus::Succeeded
            && let Some(mapping) = self
                .store
                .get_github_mapping(&plan.project_id, &ticket.id)?
            && mapping.last_synced_revision >= plan.revision
            && remote_matches.len() <= 1
        {
            if let Some(remote) = remote_matches.first()
                && let Some(prev_hash) = existing_op
                    .payload
                    .get("synced_body_sha256")
                    .and_then(Value::as_str)
            {
                let remote_hash = body_sha256(&remote.body)?;
                if remote_hash.as_str() != prev_hash {
                    let rev = self.store.update_outbox_cas(
                        &plan.project_id,
                        op_id,
                        existing_op.revision,
                        OutboxStatus::Conflict,
                        Some("remote issue edited externally; preserving human edits"),
                        &existing_op.payload,
                    )?;
                    let _ = rev;
                    return Ok(SyncTicketOutcome {
                        ticket_id: ticket.id.clone(),
                        operation_id: op_id.clone(),
                        status: OutboxStatus::Conflict,
                        issue_number: Some(remote.issue_number),
                        project_item_id: mapping.project_item_id,
                        note: "remote human edit detected; paused without overwriting".into(),
                    });
                }
            }
            return Ok(SyncTicketOutcome {
                ticket_id: ticket.id.clone(),
                operation_id: op_id.clone(),
                status: OutboxStatus::Succeeded,
                issue_number: Some(mapping.issue_number),
                project_item_id: mapping.project_item_id,
                note: "already synced at current revision (idempotent skip)".into(),
            });
        }

        let mut rev = existing_op.revision;
        rev = self.store.update_outbox_cas(
            &plan.project_id,
            op_id,
            rev,
            OutboxStatus::InFlight,
            None,
            &existing_op.payload,
        )?;

        if remote_matches.len() > 1 {
            self.store.update_outbox_cas(
                &plan.project_id,
                op_id,
                rev,
                OutboxStatus::Conflict,
                Some("multiple remote issues share harness ticket marker"),
                &existing_op.payload,
            )?;
            return Ok(SyncTicketOutcome {
                ticket_id: ticket.id.clone(),
                operation_id: op_id.clone(),
                status: OutboxStatus::Conflict,
                issue_number: None,
                project_item_id: None,
                note: format!(
                    "duplicate remote markers found ({} issues); paused safely",
                    remote_matches.len()
                ),
            });
        }

        let existing_mapping = self
            .store
            .get_github_mapping(&plan.project_id, &ticket.id)?;

        // Check remote human edit conflict if an issue already exists.
        if let Some(remote) = remote_matches.first()
            && let Some(prev_hash) =
                find_previous_synced_hash(&self.store, &plan.project_id, &plan.plan_id, &ticket.id)?
        {
            let remote_hash = body_sha256(&remote.body)?;
            if remote_hash.as_str() != prev_hash {
                self.store.update_outbox_cas(
                    &plan.project_id,
                    op_id,
                    rev,
                    OutboxStatus::Conflict,
                    Some("remote human edit conflict; preserving human text"),
                    &existing_op.payload,
                )?;
                return Ok(SyncTicketOutcome {
                    ticket_id: ticket.id.clone(),
                    operation_id: op_id.clone(),
                    status: OutboxStatus::Conflict,
                    issue_number: Some(remote.issue_number),
                    project_item_id: existing_mapping.and_then(|m| m.project_item_id),
                    note: "remote human edit detected; preserved without overwriting".into(),
                });
            }
        }

        let (issue_number, issue_node_id, reconciled_existing) = match remote_matches.first() {
            Some(remote) => (remote.issue_number, remote.node_id.clone(), true),
            None => match self.create_remote_issue(ticket, &desired_body).await {
                Ok(created) => created,
                Err(err) => {
                    let msg = err.to_string();
                    self.store.update_outbox_cas(
                        &plan.project_id,
                        op_id,
                        rev,
                        OutboxStatus::Failed,
                        Some(&msg),
                        &existing_op.payload,
                    )?;
                    return Ok(SyncTicketOutcome {
                        ticket_id: ticket.id.clone(),
                        operation_id: op_id.clone(),
                        status: OutboxStatus::Failed,
                        issue_number: None,
                        project_item_id: None,
                        note: msg,
                    });
                }
            },
        };

        let existing_item_id = remote_matches
            .first()
            .and_then(|r| r.project_item_id.clone())
            .or_else(|| existing_mapping.and_then(|m| m.project_item_id));

        let item_id = match existing_item_id {
            Some(id) => id,
            None => match self
                .add_project_item(&schema.project_node_id, &issue_node_id)
                .await
            {
                Ok(id) => id,
                Err(err) => {
                    let msg = err.to_string();
                    self.store.update_outbox_cas(
                        &plan.project_id,
                        op_id,
                        rev,
                        OutboxStatus::Failed,
                        Some(&msg),
                        &existing_op.payload,
                    )?;
                    return Ok(SyncTicketOutcome {
                        ticket_id: ticket.id.clone(),
                        operation_id: op_id.clone(),
                        status: OutboxStatus::Failed,
                        issue_number: Some(issue_number),
                        project_item_id: None,
                        note: msg,
                    });
                }
            },
        };

        let (resolved_fields, warnings) = resolve_ticket_project_fields(ticket, schema);
        for fv in &resolved_fields {
            if let Err(err) = self
                .update_project_field(&schema.project_node_id, &item_id, fv)
                .await
            {
                let msg = err.to_string();
                self.store.update_outbox_cas(
                    &plan.project_id,
                    op_id,
                    rev,
                    OutboxStatus::Failed,
                    Some(&msg),
                    &existing_op.payload,
                )?;
                return Ok(SyncTicketOutcome {
                    ticket_id: ticket.id.clone(),
                    operation_id: op_id.clone(),
                    status: OutboxStatus::Failed,
                    issue_number: Some(issue_number),
                    project_item_id: Some(item_id),
                    note: msg,
                });
            }
        }

        let synced_hash = remote_matches
            .first()
            .map(|r| body_sha256(&r.body))
            .transpose()?
            .unwrap_or(desired_body_hash);

        self.store.upsert_github_mapping(&GitHubMappingRecord {
            project_id: plan.project_id.clone(),
            ticket_id: ticket.id.clone(),
            issue_number,
            issue_node_id,
            project_item_id: Some(item_id.clone()),
            last_synced_revision: plan.revision,
            updated_at: Utc::now(),
        })?;

        let done_payload = json!({
            "plan_revision": plan.revision,
            "issue_number": issue_number,
            "project_item_id": item_id,
            "synced_body_sha256": synced_hash.as_str(),
            "field_warnings": warnings,
        });
        self.store.update_outbox_cas(
            &plan.project_id,
            op_id,
            rev,
            OutboxStatus::Succeeded,
            None,
            &done_payload,
        )?;

        Ok(SyncTicketOutcome {
            ticket_id: ticket.id.clone(),
            operation_id: op_id.clone(),
            status: OutboxStatus::Succeeded,
            issue_number: Some(issue_number),
            project_item_id: Some(item_id),
            note: if reconciled_existing {
                "reconciled existing remote issue via marker".into()
            } else {
                "created remote issue and updated project fields".into()
            },
        })
    }

    async fn create_remote_issue(
        &self,
        ticket: &Ticket,
        body: &str,
    ) -> Result<(u64, String, bool)> {
        let url = format!(
            "{}/repos/{}/{}/issues",
            self.client.config().api_base_url,
            self.client.config().owner,
            self.client.config().repo
        );
        let payload = json!({
            "title": format!("[{}] {}", ticket.id, ticket.title),
            "body": body,
            "labels": translate_labels(ticket),
        });
        let resp = self
            .execute_with_backoff(HttpMethod::Post, &url, Some(payload))
            .await?;
        if resp.status >= 400 {
            return Err(HarnessError::Runtime(format!(
                "create issue failed HTTP {}: {}",
                resp.status, resp.body
            )));
        }
        let num = resp
            .body
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| HarnessError::Runtime("create issue response missing number".into()))?;
        let node_id = resp
            .body
            .get("node_id")
            .and_then(Value::as_str)
            .ok_or_else(|| HarnessError::Runtime("create issue response missing node_id".into()))?
            .to_string();
        Ok((num, node_id, false))
    }

    async fn add_project_item(&self, project_node_id: &str, content_id: &str) -> Result<String> {
        let mutation = r#"
mutation($projectId: ID!, $contentId: ID!) {
  addProjectV2ItemById(input: {projectId: $projectId, contentId: $contentId}) {
    item {
      id
    }
  }
}
"#;
        let payload = json!({
            "query": mutation,
            "variables": {
                "projectId": project_node_id,
                "contentId": content_id,
            }
        });
        let resp = self
            .execute_with_backoff(
                HttpMethod::Post,
                &self.client.config().graphql_url,
                Some(payload),
            )
            .await?;
        if resp.status >= 400 {
            return Err(HarnessError::Runtime(format!(
                "addProjectV2ItemById HTTP {}: {}",
                resp.status, resp.body
            )));
        }
        resp.body
            .pointer("/data/addProjectV2ItemById/item/id")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| {
                HarnessError::Runtime(format!(
                    "addProjectV2ItemById missing item.id: {}",
                    resp.body
                ))
            })
    }

    async fn update_project_field(
        &self,
        project_node_id: &str,
        item_id: &str,
        fv: &ResolvedProjectFieldValue,
    ) -> Result<()> {
        let value_obj = if let Some(opt_id) = &fv.option_id {
            json!({ "singleSelectOptionId": opt_id })
        } else {
            json!({ "text": fv.value_label })
        };
        let mutation = r#"
mutation($projectId: ID!, $itemId: ID!, $fieldId: ID!, $value: ProjectV2FieldValue!) {
  updateProjectV2ItemFieldValue(
    input: {projectId: $projectId, itemId: $itemId, fieldId: $fieldId, value: $value}
  ) {
    projectV2Item {
      id
    }
  }
}
"#;
        let payload = json!({
            "query": mutation,
            "variables": {
                "projectId": project_node_id,
                "itemId": item_id,
                "fieldId": fv.field_id,
                "value": value_obj,
            }
        });
        let resp = self
            .execute_with_backoff(
                HttpMethod::Post,
                &self.client.config().graphql_url,
                Some(payload),
            )
            .await?;
        if resp.status >= 400 {
            return Err(HarnessError::Runtime(format!(
                "updateProjectV2ItemFieldValue HTTP {}: {}",
                resp.status, resp.body
            )));
        }
        if let Some(errors) = resp.body.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            return Err(HarnessError::Runtime(format!(
                "updateProjectV2ItemFieldValue GraphQL error: {}",
                Value::Array(errors.clone())
            )));
        }
        Ok(())
    }

    async fn execute_with_backoff(
        &self,
        method: HttpMethod,
        url: &str,
        body: Option<Value>,
    ) -> Result<GitHubHttpResponse> {
        let mut attempt = 0u32;
        loop {
            let resp = self
                .client
                .transport()
                .execute(method, url, body.clone())
                .await?;
            let is_rate_limited =
                resp.status == 429 || (resp.status == 403 && resp.rate_limit_remaining == Some(0));
            if is_rate_limited && attempt < self.config.max_rate_limit_retries {
                let wait_ms = resp
                    .retry_after_secs
                    .map(|s| s.min(5).saturating_mul(self.config.backoff_base_ms))
                    .unwrap_or_else(|| self.config.backoff_base_ms.saturating_mul(1u64 << attempt));
                tokio::time::sleep(Duration::from_millis(wait_ms.max(1))).await;
                attempt += 1;
                continue;
            }
            return Ok(resp);
        }
    }
}

impl<T: GitHubTransport> GitHubAdapter for GitHubOutboxPublisher<T> {
    fn preview_sync<'a>(&'a self, plan: &'a PlanRevision) -> BoxFuture<'a, GitHubSyncReport> {
        Box::pin(async move { self.preview_sync(plan).await })
    }

    fn apply_sync<'a>(
        &'a self,
        plan: &'a PlanRevision,
        approval: &'a ApprovalRecord,
    ) -> BoxFuture<'a, GitHubSyncReport> {
        Box::pin(async move { self.apply_sync(plan, approval).await })
    }
}

fn validate_and_consume_approval(
    store: &SqliteStore,
    plan: &PlanRevision,
    approval: &ApprovalRecord,
    expected_op: &str,
) -> Result<()> {
    if approval.project_id != plan.project_id {
        return Err(HarnessError::PolicyDenied(
            "approval project_id mismatch".into(),
        ));
    }
    if approval.operation_type != expected_op {
        return Err(HarnessError::PolicyDenied(format!(
            "approval operation_type '{}' does not authorize '{expected_op}'",
            approval.operation_type
        )));
    }
    if approval.plan_id.as_ref() != Some(&plan.plan_id)
        || approval.plan_revision != Some(plan.revision)
    {
        return Err(HarnessError::PolicyDenied(
            "approval does not match target plan_id and plan_revision".into(),
        ));
    }
    if approval.canonical_arg_digest != plan.digest {
        return Err(HarnessError::PolicyDenied(
            "approval digest mismatch for plan revision".into(),
        ));
    }
    store.consume_approval(&plan.project_id, &approval.id)?;
    Ok(())
}

pub fn deterministic_op_id(
    project_id: &harness_core::ProjectId,
    plan_id: &harness_core::PlanId,
    revision: u32,
    ticket_id: &TicketId,
) -> OperationId {
    let raw = format!(
        "{}:{}:{revision}:{}",
        project_id.as_str(),
        plan_id.as_str(),
        ticket_id.as_str()
    );
    let hex = hex::encode(Sha256::digest(raw.as_bytes()));
    OperationId::new(format!("op-{}", &hex[..16])).expect("valid deterministic op id")
}

fn find_previous_synced_hash(
    store: &SqliteStore,
    project_id: &harness_core::ProjectId,
    plan_id: &harness_core::PlanId,
    ticket_id: &TicketId,
) -> Result<Option<String>> {
    let ops = store.list_outbox_ops(project_id, plan_id)?;
    Ok(ops
        .into_iter()
        .filter(|op| op.ticket_id == *ticket_id && op.status == OutboxStatus::Succeeded)
        .filter_map(|op| {
            op.payload
                .get("synced_body_sha256")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .next_back())
}

fn write_sync_report(
    path: &Path,
    report: &GitHubSyncReport,
    outcomes: &[SyncTicketOutcome],
) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| HarnessError::Io(e.to_string()))?;
    }
    let doc = json!({
        "plan_id": report.plan_id,
        "dry_run": report.dry_run,
        "synced_issues": report.synced_issues,
        "conflicts": report.conflicts,
        "outcomes": outcomes,
    });
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|e| HarnessError::Validation(format!("serialize sync-report.json: {e}")))?;
    std::fs::write(path, bytes).map_err(|e| HarnessError::Io(e.to_string()))?;
    Ok(())
}

pub fn make_sync_approval_digest(plan: &PlanRevision) -> Sha256Digest {
    plan.digest.clone()
}
