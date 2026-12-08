use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use harness_core::{
    BoxFuture, GitHubMutationPreview, GitHubSyncReport, HarnessError, PlanRevision, Result,
    Sha256Digest, Ticket, TicketId,
};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Non-serializable, redacted bearer token wrapper so secrets never reach logs or model context.
#[derive(Clone, PartialEq, Eq)]
pub struct GitHubToken {
    value: String,
}

impl GitHubToken {
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let trimmed = raw.into().trim().to_string();
        if trimmed.is_empty() {
            return Err(HarnessError::Validation(
                "GitHub token must not be empty".into(),
            ));
        }
        Ok(Self { value: trimmed })
    }

    pub fn from_env(env_var: &str) -> Result<Self> {
        let val = std::env::var(env_var).map_err(|_| {
            HarnessError::PolicyDenied(format!(
                "missing GitHub credential in environment variable '{env_var}'"
            ))
        })?;
        Self::new(val)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for GitHubToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitHubToken([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubConfig {
    pub api_base_url: String,
    pub graphql_url: String,
    pub owner: String,
    pub repo: String,
    pub project_number: u64,
    pub token_env_var: String,
}

impl GitHubConfig {
    pub fn new(
        owner: impl Into<String>,
        repo: impl Into<String>,
        project_number: u64,
    ) -> Result<Self> {
        let cfg = Self {
            api_base_url: "https://api.github.com".into(),
            graphql_url: "https://api.github.com/graphql".into(),
            owner: owner.into(),
            repo: repo.into(),
            project_number,
            token_env_var: "GITHUB_TOKEN".into(),
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn with_endpoints(
        mut self,
        api_base_url: impl Into<String>,
        graphql_url: impl Into<String>,
    ) -> Result<Self> {
        self.api_base_url = api_base_url.into().trim_end_matches('/').to_string();
        self.graphql_url = graphql_url.into();
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<()> {
        validate_endpoint_url(&self.api_base_url, "api_base_url")?;
        validate_endpoint_url(&self.graphql_url, "graphql_url")?;
        validate_slug(&self.owner, "owner")?;
        validate_slug(&self.repo, "repo")?;
        if self.project_number == 0 {
            return Err(HarnessError::Validation(
                "project_number must be >= 1".into(),
            ));
        }
        if self.token_env_var.trim().is_empty() {
            return Err(HarnessError::Validation(
                "token_env_var must not be empty".into(),
            ));
        }
        Ok(())
    }
}

fn validate_slug(val: &str, label: &str) -> Result<()> {
    if val.is_empty()
        || val.len() > 100
        || !val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(HarnessError::Validation(format!(
            "invalid GitHub {label}: '{val}'"
        )));
    }
    Ok(())
}

/// Enforces HTTPS for remote hosts while allowing local loopback HTTP only for tests.
pub fn validate_endpoint_url(url: &str, label: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.contains('?') || trimmed.contains('#') || trimmed.contains('@') {
        return Err(HarnessError::PolicyDenied(format!(
            "unsafe {label} URL syntax"
        )));
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or_default();
        if host.is_empty() {
            return Err(HarnessError::Validation(format!("empty host in {label}")));
        }
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host_port = rest.split('/').next().unwrap_or_default();
        let host = host_port.split(':').next().unwrap_or_default();
        if matches!(host, "127.0.0.1" | "localhost") {
            return Ok(());
        }
        return Err(HarnessError::PolicyDenied(format!(
            "non-loopback HTTP endpoint rejected for {label}: '{trimmed}'"
        )));
    }
    Err(HarnessError::PolicyDenied(format!(
        "unsupported URL scheme for {label}: '{trimmed}'"
    )))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Patch,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubHttpResponse {
    pub status: u16,
    pub body: Value,
    pub retry_after_secs: Option<u64>,
    pub rate_limit_remaining: Option<u64>,
}

/// Transport abstraction allowing live `reqwest` execution and deterministic HTTP tests.
pub trait GitHubTransport: Send + Sync {
    fn execute<'a>(
        &'a self,
        method: HttpMethod,
        url: &'a str,
        body: Option<Value>,
    ) -> BoxFuture<'a, GitHubHttpResponse>;
}

impl<T: GitHubTransport + ?Sized> GitHubTransport for Arc<T> {
    fn execute<'a>(
        &'a self,
        method: HttpMethod,
        url: &'a str,
        body: Option<Value>,
    ) -> BoxFuture<'a, GitHubHttpResponse> {
        (**self).execute(method, url, body)
    }
}

#[derive(Clone)]
pub struct ReqwestGitHubTransport {
    client: reqwest::Client,
    token: Option<GitHubToken>,
}

impl fmt::Debug for ReqwestGitHubTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReqwestGitHubTransport")
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

impl ReqwestGitHubTransport {
    pub fn new(token: Option<GitHubToken>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| HarnessError::Runtime(format!("failed to build HTTP client: {e}")))?;
        Ok(Self { client, token })
    }
}

impl GitHubTransport for ReqwestGitHubTransport {
    fn execute<'a>(
        &'a self,
        method: HttpMethod,
        url: &'a str,
        body: Option<Value>,
    ) -> BoxFuture<'a, GitHubHttpResponse> {
        Box::pin(async move {
            let mut req = match method {
                HttpMethod::Get => self.client.get(url),
                HttpMethod::Post => self.client.post(url),
                HttpMethod::Patch => self.client.patch(url),
            };
            req = req
                .header(ACCEPT, "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .header(USER_AGENT, "ai-agent-harness/0.1");
            if let Some(tok) = &self.token {
                req = req.header(AUTHORIZATION, format!("Bearer {}", tok.as_str()));
            }
            if let Some(payload) = body {
                req = req.header(CONTENT_TYPE, "application/json").json(&payload);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| HarnessError::Runtime(format!("GitHub HTTP request failed: {e}")))?;
            let status = resp.status().as_u16();
            let retry_after_secs = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let rate_limit_remaining = resp
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let text = resp
                .text()
                .await
                .map_err(|e| HarnessError::Runtime(format!("read GitHub response body: {e}")))?;
            let body = if text.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
            };
            Ok(GitHubHttpResponse {
                status,
                body,
                retry_after_secs,
                rate_limit_remaining,
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionProbeReport {
    pub repo_accessible: bool,
    pub issues_writable: bool,
    pub project_accessible: bool,
    pub missing_permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFieldDef {
    pub id: String,
    pub name: String,
    pub data_type: String,
    /// Map of lowercase option name -> `(canonical_name, option_id)`.
    pub single_select_options: BTreeMap<String, (String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSchema {
    pub project_node_id: String,
    pub title: String,
    /// Map of lowercase field name -> field definition.
    pub fields: BTreeMap<String, ProjectFieldDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProjectFieldValue {
    pub field_id: String,
    pub field_name: String,
    pub option_id: Option<String>,
    pub value_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteIssueSummary {
    pub issue_number: u64,
    pub node_id: String,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub state: String,
    pub project_item_id: Option<String>,
}

pub struct GitHubClient<T: GitHubTransport> {
    config: GitHubConfig,
    transport: T,
}

impl<T: GitHubTransport> fmt::Debug for GitHubClient<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl<T: GitHubTransport> GitHubClient<T> {
    pub fn new(config: GitHubConfig, transport: T) -> Result<Self> {
        config.validate()?;
        Ok(Self { config, transport })
    }

    pub fn config(&self) -> &GitHubConfig {
        &self.config
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub async fn probe_permissions(&self) -> Result<PermissionProbeReport> {
        let mut missing = Vec::new();
        let repo_url = format!(
            "{}/repos/{}/{}",
            self.config.api_base_url, self.config.owner, self.config.repo
        );
        let repo_resp = self
            .transport
            .execute(HttpMethod::Get, &repo_url, None)
            .await?;
        let (repo_accessible, issues_writable) = if repo_resp.status == 200 {
            let perms = repo_resp.body.get("permissions");
            let can_write = perms
                .and_then(|p| {
                    p.get("push")
                        .and_then(Value::as_bool)
                        .filter(|&b| b)
                        .or_else(|| p.get("triage").and_then(Value::as_bool).filter(|&b| b))
                        .or_else(|| p.get("maintain").and_then(Value::as_bool).filter(|&b| b))
                        .or_else(|| p.get("admin").and_then(Value::as_bool).filter(|&b| b))
                })
                .unwrap_or(false);
            if !can_write {
                missing.push("repo issues write/triage permission".into());
            }
            (true, can_write)
        } else if matches!(repo_resp.status, 401 | 403 | 404) {
            missing.push(format!(
                "repo read/issues access (HTTP {})",
                repo_resp.status
            ));
            (false, false)
        } else {
            return Err(HarnessError::Runtime(format!(
                "unexpected HTTP {} probing repo",
                repo_resp.status
            )));
        };

        let project_probe = self.query_project_v2().await;
        let project_accessible = match project_probe {
            Ok(_) => true,
            Err(err) => {
                missing.push(format!("Projects v2 access ({err})"));
                false
            }
        };

        if !missing.is_empty() {
            return Err(HarnessError::PolicyDenied(format!(
                "GitHub permission probe failed; missing: {}",
                missing.join(", ")
            )));
        }

        Ok(PermissionProbeReport {
            repo_accessible,
            issues_writable,
            project_accessible,
            missing_permissions: missing,
        })
    }

    pub async fn discover_project_schema(&self) -> Result<ProjectSchema> {
        let data = self.query_project_v2().await?;
        parse_project_schema(&data)
    }

    async fn query_project_v2(&self) -> Result<Value> {
        let query = r#"
query($owner: String!, $number: Int!) {
  repositoryOwner(login: $owner) {
    ... on Organization {
      projectV2(number: $number) {
        id
        title
        fields(first: 50) {
          nodes {
            ... on ProjectV2Field {
              id
              name
              dataType
            }
            ... on ProjectV2SingleSelectField {
              id
              name
              dataType
              options {
                id
                name
              }
            }
          }
        }
      }
    }
    ... on User {
      projectV2(number: $number) {
        id
        title
        fields(first: 50) {
          nodes {
            ... on ProjectV2Field {
              id
              name
              dataType
            }
            ... on ProjectV2SingleSelectField {
              id
              name
              dataType
              options {
                id
                name
              }
            }
          }
        }
      }
    }
  }
}
"#;
        let payload = json!({
            "query": query,
            "variables": {
                "owner": self.config.owner,
                "number": self.config.project_number,
            }
        });
        let resp = self
            .transport
            .execute(HttpMethod::Post, &self.config.graphql_url, Some(payload))
            .await?;
        if resp.status == 401 || resp.status == 403 {
            return Err(HarnessError::PolicyDenied(format!(
                "GitHub GraphQL denied (HTTP {}): check token project scope",
                resp.status
            )));
        }
        if resp.status >= 400 {
            return Err(HarnessError::Runtime(format!(
                "GitHub GraphQL HTTP {}: {}",
                resp.status, resp.body
            )));
        }
        if let Some(errors) = resp.body.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            return Err(HarnessError::Runtime(format!(
                "GitHub GraphQL error: {}",
                Value::Array(errors.clone())
            )));
        }
        let project = resp
            .body
            .pointer("/data/repositoryOwner/projectV2")
            .filter(|v| !v.is_null())
            .cloned()
            .ok_or_else(|| {
                HarnessError::NotFound(format!(
                    "Project v2 #{} not found for owner '{}'",
                    self.config.project_number, self.config.owner
                ))
            })?;
        Ok(project)
    }

    pub async fn list_repo_issues(&self) -> Result<Vec<RemoteIssueSummary>> {
        let mut all = Vec::new();
        for page in 1..=20u32 {
            let url = format!(
                "{}/repos/{}/{}/issues?state=all&per_page=100&page={page}",
                self.config.api_base_url, self.config.owner, self.config.repo
            );
            let resp = self.transport.execute(HttpMethod::Get, &url, None).await?;
            if resp.status >= 400 {
                return Err(HarnessError::Runtime(format!(
                    "list repo issues failed HTTP {}: {}",
                    resp.status, resp.body
                )));
            }
            let arr = resp.body.as_array().ok_or_else(|| {
                HarnessError::Runtime("expected array response from issues endpoint".into())
            })?;
            if arr.is_empty() {
                break;
            }
            for item in arr {
                if item.get("pull_request").is_some() {
                    continue;
                }
                let issue_number = item
                    .get("number")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| HarnessError::Runtime("issue missing number".into()))?;
                let node_id = item
                    .get("node_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let body = item
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let state = item
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("open")
                    .to_string();
                let labels = item
                    .get("labels")
                    .and_then(Value::as_array)
                    .map(|ls| {
                        ls.iter()
                            .filter_map(|l| l.get("name").and_then(Value::as_str).map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                all.push(RemoteIssueSummary {
                    issue_number,
                    node_id,
                    title,
                    body,
                    labels,
                    state,
                    project_item_id: None,
                });
            }
            if arr.len() < 100 {
                break;
            }
        }
        Ok(all)
    }

    pub async fn preview_sync(&self, plan: &PlanRevision) -> Result<GitHubSyncReport> {
        let schema = self.discover_project_schema().await?;
        let remote_issues = self.list_repo_issues().await?;

        let mut remote_by_marker: BTreeMap<String, Vec<&RemoteIssueSummary>> = BTreeMap::new();
        for issue in &remote_issues {
            for tid in extract_ticket_markers(&issue.body) {
                remote_by_marker.entry(tid).or_default().push(issue);
            }
        }

        let mut previews = Vec::new();
        let mut conflicts = Vec::new();

        for ticket in &plan.tickets {
            let matches = remote_by_marker
                .get(ticket.id.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let action = match matches.len() {
                0 => "create".to_string(),
                1 => format!("reconcile:#{}", matches[0].issue_number),
                n => {
                    conflicts.push(format!(
                        "ticket {} has {n} duplicate remote markers; manual pause required",
                        ticket.id
                    ));
                    "conflict_pause".to_string()
                }
            };

            let (resolved, field_warnings) = resolve_ticket_project_fields(ticket, &schema);
            for w in field_warnings {
                conflicts.push(format!("ticket {} field notice: {w}", ticket.id));
            }
            let project_fields = resolved
                .into_iter()
                .map(|f| (f.field_name, f.value_label))
                .collect();

            previews.push(GitHubMutationPreview {
                ticket_id: ticket.id.clone(),
                action,
                title: format!("[{}] {}", ticket.id, ticket.title),
                labels: translate_labels(ticket),
                project_fields,
            });
        }

        Ok(GitHubSyncReport {
            plan_id: plan.plan_id.clone(),
            dry_run: true,
            previews,
            synced_issues: vec![],
            conflicts,
        })
    }
}

pub fn render_ticket_marker(ticket_id: &TicketId) -> String {
    format!("<!-- harness:ticket-id={ticket_id} -->")
}

pub fn extract_ticket_markers(body: &str) -> Vec<String> {
    let prefix = "<!-- harness:ticket-id=";
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(idx) = rest.find(prefix) {
        let after = &rest[idx + prefix.len()..];
        if let Some(end) = after.find("-->") {
            let id = after[..end].trim();
            if !id.is_empty() {
                out.push(id.to_string());
            }
            rest = &after[end + 3..];
        } else {
            break;
        }
    }
    out
}

pub fn body_sha256(body: &str) -> Result<Sha256Digest> {
    let digest = Sha256::digest(body.as_bytes());
    Sha256Digest::new(hex::encode(digest))
}

pub fn render_issue_body(ticket: &Ticket, plan: &PlanRevision) -> String {
    let marker = render_ticket_marker(&ticket.id);
    let ac_lines: Vec<String> = ticket
        .acceptance_ids
        .iter()
        .map(|ac_id| {
            let desc = plan
                .acceptance_criteria
                .iter()
                .find(|a| &a.id == ac_id)
                .map(|a| a.description.as_str())
                .unwrap_or("See plan acceptance criterion");
            format!("- **{ac_id}**: {desc}")
        })
        .collect();
    let deps = if ticket.dependencies.is_empty() {
        "None".to_string()
    } else {
        ticket
            .dependencies
            .iter()
            .map(|d| d.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let reqs = ticket
        .requirement_ids
        .iter()
        .map(|r| r.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let writes = ticket
        .scope
        .write_paths
        .iter()
        .map(|p| format!("`{p}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let reads = ticket
        .scope
        .read_paths
        .iter()
        .map(|p| format!("`{p}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let verif: Vec<String> = ticket
        .verification
        .iter()
        .map(|v| format!("- `{}` ({:?}): {}", v.acceptance_id, v.kind, v.expected))
        .collect();
    let deliverables: Vec<String> = ticket
        .deliverables
        .iter()
        .map(|d| format!("- {d}"))
        .collect();
    let out_of_scope: Vec<String> = if ticket.out_of_scope.is_empty() {
        vec!["- Changes outside declared write scope".into()]
    } else {
        ticket
            .out_of_scope
            .iter()
            .map(|o| format!("- {o}"))
            .collect()
    };

    format!(
        "{marker}\n\n## Summary\n\n{}\n\n## Traceability\n\n- **Plan**: `{}` rev `{}`\n- **Role**: `{}`\n- **Priority**: `{:?}`\n- **Requirements**: {}\n- **Dependencies**: {}\n\n## Acceptance Criteria\n\n{}\n\n## Execution Scope\n\n- **Allowed Write Paths**: {}\n- **Read Paths**: {}\n- **Contracts**: {}\n\n## Verification Plan\n\n{}\n\n## Deliverables\n\n{}\n\n## Out of Scope\n\n{}\n",
        ticket.description,
        plan.plan_id,
        plan.revision,
        ticket.role,
        ticket.priority,
        reqs,
        deps,
        ac_lines.join("\n"),
        writes,
        if reads.is_empty() {
            "Inherited".to_string()
        } else {
            reads
        },
        if ticket.contract_refs.is_empty() {
            "None".to_string()
        } else {
            ticket.contract_refs.join(", ")
        },
        verif.join("\n"),
        deliverables.join("\n"),
        out_of_scope.join("\n"),
    )
}

pub fn translate_labels(ticket: &Ticket) -> Vec<String> {
    let mut labels = vec![
        "harness:managed".to_string(),
        format!("role:{}", ticket.role),
        format!(
            "priority:{}",
            format!("{:?}", ticket.priority).to_lowercase()
        ),
    ];
    let has_backend = ticket
        .scope
        .write_paths
        .iter()
        .any(|p| p.as_str().contains("backend"));
    let has_frontend = ticket
        .scope
        .write_paths
        .iter()
        .any(|p| p.as_str().contains("frontend"));
    if has_backend {
        labels.push("area:backend".into());
    }
    if has_frontend {
        labels.push("area:frontend".into());
    }
    labels
}

pub fn parse_project_schema(project: &Value) -> Result<ProjectSchema> {
    let project_node_id = project
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| HarnessError::Runtime("Project v2 missing id".into()))?
        .to_string();
    let title = project
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .to_string();

    let mut fields = BTreeMap::new();
    let nodes = project
        .pointer("/fields/nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| HarnessError::Runtime("Project v2 missing fields.nodes".into()))?;

    for node in nodes {
        let Some(id) = node.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = node.get("name").and_then(Value::as_str) else {
            continue;
        };
        let data_type = node
            .get("dataType")
            .and_then(Value::as_str)
            .unwrap_or("TEXT")
            .to_string();
        let mut options = BTreeMap::new();
        if let Some(opts) = node.get("options").and_then(Value::as_array) {
            for opt in opts {
                if let (Some(oid), Some(oname)) = (
                    opt.get("id").and_then(Value::as_str),
                    opt.get("name").and_then(Value::as_str),
                ) {
                    options.insert(oname.to_lowercase(), (oname.to_string(), oid.to_string()));
                }
            }
        }
        fields.insert(
            name.to_lowercase(),
            ProjectFieldDef {
                id: id.to_string(),
                name: name.to_string(),
                data_type,
                single_select_options: options,
            },
        );
    }

    Ok(ProjectSchema {
        project_node_id,
        title,
        fields,
    })
}

/// Maps desired ticket attributes to discovered Project v2 fields without mutating schema.
pub fn resolve_ticket_project_fields(
    ticket: &Ticket,
    schema: &ProjectSchema,
) -> (Vec<ResolvedProjectFieldValue>, Vec<String>) {
    let desired_status = match ticket.status {
        harness_core::TicketStatus::Draft
        | harness_core::TicketStatus::Approved
        | harness_core::TicketStatus::Queued => "Todo",
        harness_core::TicketStatus::Running
        | harness_core::TicketStatus::ImplementationReady
        | harness_core::TicketStatus::Testing
        | harness_core::TicketStatus::ReviewReady => "In Progress",
        harness_core::TicketStatus::Done => "Done",
        harness_core::TicketStatus::Blocked
        | harness_core::TicketStatus::Failed
        | harness_core::TicketStatus::Canceled => "Blocked",
    };
    let desired_priority = format!("{:?}", ticket.priority);
    let desired_role = ticket.role.as_str().to_string();

    let desired = [
        ("status", desired_status.to_string()),
        ("priority", desired_priority),
        ("role", desired_role),
    ];

    let mut resolved = Vec::new();
    let mut warnings = Vec::new();

    for (key, value) in desired {
        let Some(field) = schema.fields.get(key) else {
            warnings.push(format!(
                "missing optional Project v2 field '{key}'; skipped without altering schema"
            ));
            continue;
        };
        if field.data_type == "SINGLE_SELECT" {
            if let Some((canonical, oid)) = field.single_select_options.get(&value.to_lowercase()) {
                resolved.push(ResolvedProjectFieldValue {
                    field_id: field.id.clone(),
                    field_name: field.name.clone(),
                    option_id: Some(oid.clone()),
                    value_label: canonical.clone(),
                });
            } else {
                warnings.push(format!(
                    "missing option '{}' on Project v2 field '{}'; skipped without altering schema",
                    value, field.name
                ));
            }
        } else {
            resolved.push(ResolvedProjectFieldValue {
                field_id: field.id.clone(),
                field_name: field.name.clone(),
                option_id: None,
                value_label: value,
            });
        }
    }

    (resolved, warnings)
}
