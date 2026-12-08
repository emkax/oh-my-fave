use std::sync::{Arc, Mutex};

use chrono::Utc;
use harness_core::{
    AcceptanceCriterion, AcceptanceId, BoxFuture, HarnessError, PlanId, PlanRevision, PlanStatus,
    Priority, ProjectId, Requirement, RequirementId, Role, SafePathPattern, Sha256Digest, Ticket,
    TicketId, TicketScope, TicketStatus, VerificationExpectation, VerificationKind,
};
use harness_github::{
    GitHubClient, GitHubConfig, GitHubHttpResponse, GitHubToken, GitHubTransport, HttpMethod,
    ReqwestGitHubTransport, body_sha256, extract_ticket_markers, render_issue_body,
    render_ticket_marker, resolve_ticket_project_fields,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct RecordingTransport {
    requests: Mutex<Vec<(HttpMethod, String, Option<Value>)>>,
    repo_status: u16,
    repo_push: bool,
    graphql_status: u16,
    graphql_body: Value,
    issues_body: Value,
}

impl RecordingTransport {
    fn requests(&self) -> Vec<(HttpMethod, String, Option<Value>)> {
        self.requests.lock().expect("lock").clone()
    }
}

impl GitHubTransport for RecordingTransport {
    fn execute<'a>(
        &'a self,
        method: HttpMethod,
        url: &'a str,
        body: Option<Value>,
    ) -> BoxFuture<'a, GitHubHttpResponse> {
        Box::pin(async move {
            self.requests
                .lock()
                .expect("lock")
                .push((method, url.to_string(), body.clone()));
            if url.ends_with("/graphql") {
                return Ok(GitHubHttpResponse {
                    status: self.graphql_status,
                    body: self.graphql_body.clone(),
                    retry_after_secs: None,
                    rate_limit_remaining: Some(4999),
                });
            }
            if url.contains("/issues?") {
                return Ok(GitHubHttpResponse {
                    status: 200,
                    body: self.issues_body.clone(),
                    retry_after_secs: None,
                    rate_limit_remaining: Some(4998),
                });
            }
            Ok(GitHubHttpResponse {
                status: self.repo_status,
                body: json!({
                    "full_name": "acme/demo-app",
                    "permissions": {
                        "pull": true,
                        "push": self.repo_push
                    }
                }),
                retry_after_secs: None,
                rate_limit_remaining: Some(4997),
            })
        })
    }
}

fn sample_plan() -> PlanRevision {
    let proj = ProjectId::new("proj-gh").unwrap();
    let plan_id = PlanId::new("plan-gh").unwrap();
    let digest = Sha256Digest::new(hex::encode(Sha256::digest(b"sample-plan"))).unwrap();
    PlanRevision {
        schema_version: 1,
        plan_id: plan_id.clone(),
        project_id: proj,
        revision: 1,
        digest,
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-001").unwrap(),
            title: "Health endpoint".into(),
            motivation: "Monitor service health".into(),
            priority: Priority::P1,
            actors: vec!["operator".into()],
            preconditions: vec!["server up".into()],
            expected_behavior: "GET /health returns 200 ok".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "GET /health responds with HTTP 200".into(),
            verification_kind: VerificationKind::Integration,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec!["No live push".into()],
        tickets: vec![Ticket {
            schema_version: 1,
            id: TicketId::new("TKT-001").unwrap(),
            plan_id,
            revision: 1,
            title: "Implement health API".into(),
            role: Role::BackEnd,
            priority: Priority::P1,
            requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
            description: "Expose GET /health endpoint returning ok payload.".into(),
            dependencies: vec![],
            scope: TicketScope {
                write_paths: vec![SafePathPattern::new("backend/health.js").unwrap()],
                read_paths: vec![SafePathPattern::new("contracts/**").unwrap()],
            },
            contract_refs: vec!["contracts/openapi.yaml".into()],
            verification: vec![VerificationExpectation {
                acceptance_id: AcceptanceId::new("AC-001").unwrap(),
                kind: VerificationKind::Integration,
                expected: "test-backend passes".into(),
            }],
            deliverables: vec!["backend/health.js".into()],
            out_of_scope: vec!["frontend/**".into()],
            status: TicketStatus::Approved,
        }],
        status: PlanStatus::Approved,
        created_at: Utc::now(),
    }
}

fn graphql_schema_payload() -> Value {
    json!({
        "data": {
            "repositoryOwner": {
                "projectV2": {
                    "id": "PVT_kwDOABCD123",
                    "title": "Harness Board",
                    "fields": {
                        "nodes": [
                            {
                                "id": "PVTF_status_99",
                                "name": "Status",
                                "dataType": "SINGLE_SELECT",
                                "options": [
                                    { "id": "opt_todo_1", "name": "Todo" },
                                    { "id": "opt_prog_2", "name": "In Progress" },
                                    { "id": "opt_done_3", "name": "Done" }
                                ]
                            },
                            {
                                "id": "PVTF_prio_77",
                                "name": "Priority",
                                "dataType": "SINGLE_SELECT",
                                "options": [
                                    { "id": "opt_p0", "name": "P0" },
                                    { "id": "opt_p1", "name": "P1" }
                                ]
                            }
                        ]
                    }
                }
            }
        }
    })
}

#[tokio::test]
async fn dry_run_discovers_fields_renders_markers_and_performs_zero_mutations() {
    let transport = Arc::new(RecordingTransport {
        repo_status: 200,
        repo_push: true,
        graphql_status: 200,
        graphql_body: graphql_schema_payload(),
        issues_body: json!([]),
        ..Default::default()
    });
    let cfg = GitHubConfig::new("acme", "demo-app", 7).unwrap();
    let client = GitHubClient::new(cfg, Arc::clone(&transport)).unwrap();

    let probe = client.probe_permissions().await.unwrap();
    assert!(probe.repo_accessible && probe.issues_writable && probe.project_accessible);

    let schema = client.discover_project_schema().await.unwrap();
    assert_eq!(schema.project_node_id, "PVT_kwDOABCD123");
    assert_eq!(schema.fields["status"].id, "PVTF_status_99");
    assert_eq!(
        schema.fields["priority"].single_select_options["p1"].1,
        "opt_p1"
    );

    let plan = sample_plan();
    let (resolved, warnings) = resolve_ticket_project_fields(&plan.tickets[0], &schema);
    assert_eq!(resolved.len(), 2); // Status & Priority resolved dynamically
    assert!(warnings.iter().any(|w| w.contains("role"))); // Optional Role missing -> non-destructive notice

    let body = render_issue_body(&plan.tickets[0], &plan);
    assert!(body.contains(&render_ticket_marker(&plan.tickets[0].id)));
    assert_eq!(extract_ticket_markers(&body), vec!["TKT-001".to_string()]);
    assert_eq!(body_sha256(&body).unwrap().as_str().len(), 64);

    let report = client.preview_sync(&plan).await.unwrap();
    assert!(report.dry_run);
    assert_eq!(report.previews.len(), 1);
    assert_eq!(report.previews[0].action, "create");
    assert!(report.synced_issues.is_empty());

    // Ensure zero REST POST/PATCH calls and zero GraphQL mutations happened.
    for (method, url, body) in transport.requests() {
        if url.ends_with("/graphql") {
            let q = body
                .as_ref()
                .and_then(|v| v.get("query"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert!(
                !q.contains("mutation"),
                "dry run must not execute GraphQL mutations"
            );
        } else {
            assert_eq!(
                method,
                HttpMethod::Get,
                "dry run REST calls must be GET only"
            );
        }
    }
}

#[tokio::test]
async fn permission_probe_failures_url_policy_and_token_redaction() {
    let secret = "ghp_superSecretTokenValue123456";
    let token = GitHubToken::new(secret).unwrap();
    let tok_dbg = format!("{token:?}");
    assert!(!tok_dbg.contains(secret));
    assert!(tok_dbg.contains("REDACTED"));

    // Non-loopback plain HTTP & query strings are denied.
    let bad_cfg = GitHubConfig::new("acme", "demo-app", 1)
        .unwrap()
        .with_endpoints("http://example.com", "https://api.github.com/graphql");
    assert!(matches!(bad_cfg, Err(HarnessError::PolicyDenied(_))));

    // Missing repo push & missing GraphQL project permission surfaces actionable error.
    let denied_transport = Arc::new(RecordingTransport {
        repo_status: 200,
        repo_push: false,
        graphql_status: 403,
        graphql_body: json!({ "message": "Forbidden" }),
        issues_body: json!([]),
        ..Default::default()
    });
    let cfg = GitHubConfig::new("acme", "demo-app", 99).unwrap();
    let client = GitHubClient::new(cfg, denied_transport).unwrap();
    let client_dbg = format!("{client:?}");
    assert!(!client_dbg.contains(secret));

    let err = client.probe_permissions().await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("issues write/triage"));
    assert!(msg.contains("Projects v2"));
}

#[tokio::test]
async fn reqwest_transport_works_against_loopback_http_fixture() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_auth = Arc::new(Mutex::new(None::<String>));
    let seen_auth_srv = Arc::clone(&seen_auth);

    let srv = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let n = socket.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        for line in req.lines() {
            if line.to_ascii_lowercase().starts_with("authorization:") {
                *seen_auth_srv.lock().expect("lock") = Some(line.to_string());
            }
        }
        let body = serde_json::to_string(&graphql_schema_payload()).unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
    });

    let base = format!("http://127.0.0.1:{}", addr.port());
    let cfg = GitHubConfig::new("acme", "demo-app", 7)
        .unwrap()
        .with_endpoints(&base, format!("{base}/graphql"))
        .unwrap();
    let token = GitHubToken::new("ghp_loopbackSecret999").unwrap();
    let transport = ReqwestGitHubTransport::new(Some(token)).unwrap();
    assert!(!format!("{transport:?}").contains("ghp_loopbackSecret999"));

    let client = GitHubClient::new(cfg, transport).unwrap();
    let schema = client.discover_project_schema().await.unwrap();
    assert_eq!(schema.project_node_id, "PVT_kwDOABCD123");
    srv.await.unwrap();

    let auth_hdr = seen_auth.lock().expect("lock").clone().unwrap();
    assert!(auth_hdr.contains("Bearer ghp_loopbackSecret999"));
}
