use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use harness_core::{
    AcceptanceCriterion, AcceptanceId, ApprovalId, ApprovalRecord, BoxFuture, HarnessError, PlanId,
    PlanRevision, PlanStatus, Priority, ProjectId, Requirement, RequirementId, Role,
    SafePathPattern, Sha256Digest, Ticket, TicketId, TicketScope, TicketStatus,
    VerificationExpectation, VerificationKind,
};
use harness_github::{
    GitHubClient, GitHubConfig, GitHubHttpResponse, GitHubOutboxPublisher, GitHubTransport,
    HttpMethod, SyncPolicyConfig, deterministic_op_id,
};
use harness_store::{OutboxStatus, ProjectRecord, SqliteStore};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Default)]
struct FakeRemoteState {
    next_issue_number: u64,
    next_item_seq: u64,
    issues: BTreeMap<u64, Value>,
    project_items: BTreeMap<String, (String, BTreeMap<String, Value>)>,
    timeout_on_first_issue_create: bool,
    rate_limit_next_post: bool,
    fail_second_ticket_create: bool,
    post_count: usize,
}

#[derive(Clone, Default)]
struct StatefulGitHubTransport {
    state: Arc<Mutex<FakeRemoteState>>,
}

impl StatefulGitHubTransport {
    fn issue_count(&self) -> usize {
        self.state.lock().expect("lock").issues.len()
    }
}

impl GitHubTransport for StatefulGitHubTransport {
    fn execute<'a>(
        &'a self,
        method: HttpMethod,
        url: &'a str,
        body: Option<Value>,
    ) -> BoxFuture<'a, GitHubHttpResponse> {
        Box::pin(async move {
            let mut st = self.state.lock().expect("lock");
            if method == HttpMethod::Get && url.contains("/issues?") {
                let arr: Vec<Value> = st.issues.values().cloned().collect();
                return Ok(GitHubHttpResponse {
                    status: 200,
                    body: Value::Array(arr),
                    retry_after_secs: None,
                    rate_limit_remaining: Some(4999),
                });
            }

            if method == HttpMethod::Post && url.ends_with("/issues") {
                st.post_count += 1;
                if st.rate_limit_next_post {
                    st.rate_limit_next_post = false;
                    return Ok(GitHubHttpResponse {
                        status: 429,
                        body: json!({ "message": "secondary rate limit" }),
                        retry_after_secs: Some(1),
                        rate_limit_remaining: Some(0),
                    });
                }
                let payload = body.unwrap_or(Value::Null);
                let title = payload
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if st.fail_second_ticket_create && title.contains("[TKT-002]") {
                    return Ok(GitHubHttpResponse {
                        status: 500,
                        body: json!({ "message": "upstream failure for TKT-002" }),
                        retry_after_secs: None,
                        rate_limit_remaining: Some(4990),
                    });
                }

                st.next_issue_number += 1;
                let num = st.next_issue_number;
                let node_id = format!("I_kwDO_{num}");
                let issue_obj = json!({
                    "number": num,
                    "node_id": node_id,
                    "title": title,
                    "body": payload.get("body").cloned().unwrap_or(json!("")),
                    "labels": [],
                    "state": "open",
                });
                st.issues.insert(num, issue_obj.clone());

                if st.timeout_on_first_issue_create {
                    st.timeout_on_first_issue_create = false;
                    return Err(HarnessError::Runtime(
                        "simulated response timeout after remote issue creation".into(),
                    ));
                }

                return Ok(GitHubHttpResponse {
                    status: 201,
                    body: issue_obj,
                    retry_after_secs: None,
                    rate_limit_remaining: Some(4995),
                });
            }

            if method == HttpMethod::Post && url.ends_with("/graphql") {
                let payload = body.unwrap_or(Value::Null);
                let q = payload
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if q.contains("addProjectV2ItemById") {
                    st.next_item_seq += 1;
                    let item_id = format!("PVTI_{}", st.next_item_seq);
                    let content_id = payload
                        .pointer("/variables/contentId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    st.project_items
                        .insert(item_id.clone(), (content_id, BTreeMap::new()));
                    return Ok(GitHubHttpResponse {
                        status: 200,
                        body: json!({
                            "data": { "addProjectV2ItemById": { "item": { "id": item_id } } }
                        }),
                        retry_after_secs: None,
                        rate_limit_remaining: Some(4990),
                    });
                }
                if q.contains("updateProjectV2ItemFieldValue") {
                    let item_id = payload
                        .pointer("/variables/itemId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let field_id = payload
                        .pointer("/variables/fieldId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let val = payload
                        .pointer("/variables/value")
                        .cloned()
                        .unwrap_or(Value::Null);
                    if let Some((_, fields)) = st.project_items.get_mut(&item_id) {
                        fields.insert(field_id, val);
                    }
                    return Ok(GitHubHttpResponse {
                        status: 200,
                        body: json!({
                            "data": { "updateProjectV2ItemFieldValue": { "projectV2Item": { "id": item_id } } }
                        }),
                        retry_after_secs: None,
                        rate_limit_remaining: Some(4989),
                    });
                }

                // Default GraphQL read query: Project v2 schema
                return Ok(GitHubHttpResponse {
                    status: 200,
                    body: json!({
                        "data": {
                            "repositoryOwner": {
                                "projectV2": {
                                    "id": "PVT_kwDO_SYNC",
                                    "title": "Harness Board",
                                    "fields": {
                                        "nodes": [
                                            {
                                                "id": "PVTF_STATUS",
                                                "name": "Status",
                                                "dataType": "SINGLE_SELECT",
                                                "options": [
                                                    { "id": "OPT_TODO", "name": "Todo" },
                                                    { "id": "OPT_PROG", "name": "In Progress" },
                                                    { "id": "OPT_DONE", "name": "Done" }
                                                ]
                                            },
                                            {
                                                "id": "PVTF_PRIO",
                                                "name": "Priority",
                                                "dataType": "SINGLE_SELECT",
                                                "options": [
                                                    { "id": "OPT_P0", "name": "P0" },
                                                    { "id": "OPT_P1", "name": "P1" }
                                                ]
                                            }
                                        ]
                                    }
                                }
                            }
                        }
                    }),
                    retry_after_secs: None,
                    rate_limit_remaining: Some(4999),
                });
            }

            Ok(GitHubHttpResponse {
                status: 404,
                body: json!({ "message": "not found" }),
                retry_after_secs: None,
                rate_limit_remaining: Some(4999),
            })
        })
    }
}

fn two_ticket_approved_plan() -> PlanRevision {
    let proj = ProjectId::new("proj-sync").unwrap();
    let plan_id = PlanId::new("plan-sync").unwrap();
    let digest = Sha256Digest::new(hex::encode(Sha256::digest(b"sync-plan-v1"))).unwrap();
    let mk_ticket = |id: &str, title: &str, role: Role, write_glob: &str| Ticket {
        schema_version: 1,
        id: TicketId::new(id).unwrap(),
        plan_id: plan_id.clone(),
        revision: 1,
        title: title.into(),
        role,
        priority: Priority::P1,
        requirement_ids: vec![RequirementId::new("REQ-001").unwrap()],
        acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        description: format!("Execute {title}"),
        dependencies: vec![],
        scope: TicketScope {
            write_paths: vec![SafePathPattern::new(write_glob).unwrap()],
            read_paths: vec![],
        },
        contract_refs: vec![],
        verification: vec![VerificationExpectation {
            acceptance_id: AcceptanceId::new("AC-001").unwrap(),
            kind: VerificationKind::Integration,
            expected: "tests pass".into(),
        }],
        deliverables: vec![write_glob.into()],
        out_of_scope: vec![],
        status: TicketStatus::Approved,
    };

    let tickets = vec![
        mk_ticket("TKT-001", "Backend API", Role::BackEnd, "backend/**"),
        mk_ticket("TKT-002", "Frontend UI", Role::FrontEnd, "frontend/**"),
    ];

    PlanRevision {
        schema_version: 1,
        plan_id,
        project_id: proj,
        revision: 1,
        digest,
        requirements: vec![Requirement {
            id: RequirementId::new("REQ-001").unwrap(),
            title: "Core sync".into(),
            motivation: "Track deliverables".into(),
            priority: Priority::P1,
            actors: vec!["operator".into()],
            preconditions: vec![],
            expected_behavior: "Sync cleanly".into(),
            nonfunctional_constraints: vec![],
            acceptance_ids: vec![AcceptanceId::new("AC-001").unwrap()],
        }],
        acceptance_criteria: vec![AcceptanceCriterion {
            id: AcceptanceId::new("AC-001").unwrap(),
            requirement_id: RequirementId::new("REQ-001").unwrap(),
            description: "Issues created once cleanly".into(),
            verification_kind: VerificationKind::Integration,
        }],
        assumptions: vec![],
        open_decisions: vec![],
        exclusions: vec![],
        tickets,
        status: PlanStatus::Approved,
        created_at: Utc::now(),
    }
}

fn setup_store(plan: &PlanRevision, state_root: &std::path::Path) -> Arc<SqliteStore> {
    let store = Arc::new(SqliteStore::open_in_memory(state_root).unwrap());
    store
        .create_or_get_project(&ProjectRecord {
            id: plan.project_id.clone(),
            name: "sync-proj".into(),
            repo_path: "C:/repo".into(),
            created_at: Utc::now(),
        })
        .unwrap();
    store
}

fn mint_approval(
    store: &SqliteStore,
    plan: &PlanRevision,
    id: &str,
    op_type: &str,
) -> ApprovalRecord {
    let now = Utc::now();
    let rec = ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new(id).unwrap(),
        project_id: plan.project_id.clone(),
        actor: "operator".into(),
        operation_type: op_type.into(),
        canonical_arg_digest: plan.digest.clone(),
        scope: "github:publish".into(),
        plan_id: Some(plan.plan_id.clone()),
        plan_revision: Some(plan.revision),
        created_at: now,
        expires_at: now + Duration::hours(1),
        nonce: format!("nonce-{id}"),
        consumed_at: None,
    };
    store.save_approval(&rec).unwrap();
    rec
}

#[tokio::test]
async fn repeat_sync_creates_no_duplicates_and_recovers_timeout_and_rate_limit() {
    let plan = two_ticket_approved_plan();
    let tmp_dir = std::env::temp_dir().join(format!(
        "harness-sync-test-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let store = setup_store(&plan, &tmp_dir);
    let transport = StatefulGitHubTransport::default();
    {
        let mut st = transport.state.lock().expect("lock");
        st.timeout_on_first_issue_create = true;
        st.rate_limit_next_post = true;
    }

    let report_path = tmp_dir.join("sync-report.json");
    let client = GitHubClient::new(
        GitHubConfig::new("acme", "demo-app", 7).unwrap(),
        transport.clone(),
    )
    .unwrap();
    let publisher = GitHubOutboxPublisher::new(
        client,
        Arc::clone(&store),
        SyncPolicyConfig {
            max_rate_limit_retries: 3,
            backoff_base_ms: 1,
            report_output_path: Some(report_path.clone()),
        },
    );

    // Run 1: rate limit retried on TKT-001, then timeout right after remote issue #1 creation;
    // TKT-002 succeeds normally. Partial failure visible in sync-report.json.
    let apr1 = mint_approval(&store, &plan, "APR-001", "github_sync");
    let r1 = publisher.apply_sync(&plan, &apr1).await.unwrap();
    assert_eq!(r1.synced_issues.len(), 1);
    assert_eq!(r1.synced_issues[0].0.as_str(), "TKT-002");
    assert_eq!(r1.conflicts.len(), 1);
    assert!(r1.conflicts[0].contains("TKT-001"));
    assert_eq!(transport.issue_count(), 2); // Remote created #1 even though client timed out

    // Replay with consumed approval MUST fail closed.
    let replay = publisher.apply_sync(&plan, &apr1).await;
    assert!(matches!(replay, Err(HarnessError::PolicyDenied(_))));

    // Run 2 (recovery sync with fresh operator approval): reconciles TKT-001 via marker -> NO duplicate!
    let apr2 = mint_approval(&store, &plan, "APR-002", "github_sync");
    let r2 = publisher.apply_sync(&plan, &apr2).await.unwrap();
    assert_eq!(r2.synced_issues.len(), 2);
    assert!(r2.conflicts.is_empty());
    assert_eq!(transport.issue_count(), 2);

    // Run 3 (idempotent repeat sync): still exactly 2 remote issues and updated field values exist.
    let apr3 = mint_approval(&store, &plan, "APR-003", "github_sync");
    let r3 = publisher.apply_sync(&plan, &apr3).await.unwrap();
    assert_eq!(r3.synced_issues.len(), 2);
    assert_eq!(transport.issue_count(), 2);

    let report_json: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report_json["synced_issues"].as_array().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn duplicate_markers_remote_human_edit_and_unauthorized_approval_all_fail_safely() {
    let plan = two_ticket_approved_plan();
    let tmp_dir = std::env::temp_dir().join(format!(
        "harness-sync-conflict-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let store = setup_store(&plan, &tmp_dir);
    let transport = StatefulGitHubTransport::default();
    let client = GitHubClient::new(
        GitHubConfig::new("acme", "demo-app", 7).unwrap(),
        transport.clone(),
    )
    .unwrap();
    let publisher = GitHubOutboxPublisher::new(
        client,
        Arc::clone(&store),
        SyncPolicyConfig {
            backoff_base_ms: 1,
            ..Default::default()
        },
    );

    // Wrong approval operation_type must deny with zero mutations.
    let wrong_apr = mint_approval(&store, &plan, "APR-100", "create_draft_pr");
    let err = publisher.apply_sync(&plan, &wrong_apr).await.unwrap_err();
    assert!(matches!(err, HarnessError::PolicyDenied(_)));
    assert_eq!(transport.issue_count(), 0);

    // Initial clean sync.
    let apr1 = mint_approval(&store, &plan, "APR-101", "github_sync");
    let r1 = publisher.apply_sync(&plan, &apr1).await.unwrap();
    assert_eq!(r1.synced_issues.len(), 2);

    // Mutate remote issue #1 body as a human + inject a duplicate remote marker for TKT-002.
    {
        let mut st = transport.state.lock().expect("lock");
        let issue1 = st.issues.get_mut(&1).unwrap();
        let orig_body = issue1["body"].as_str().unwrap().to_string();
        let human_body = format!("{orig_body}\n\nHuman note: keep custom rollback instructions.");
        issue1["body"] = Value::String(human_body);

        let issue2_body = st.issues.get(&2).unwrap()["body"]
            .as_str()
            .unwrap()
            .to_string();
        st.issues.insert(
            99,
            json!({
                "number": 99,
                "node_id": "I_kwDO_99",
                "title": "[TKT-002] Duplicate manual copy",
                "body": issue2_body,
                "labels": [],
                "state": "open",
            }),
        );
    }

    let apr2 = mint_approval(&store, &plan, "APR-102", "github_sync");
    let r2 = publisher.apply_sync(&plan, &apr2).await.unwrap();
    assert!(r2.synced_issues.is_empty());
    assert_eq!(r2.conflicts.len(), 2);
    assert!(
        r2.conflicts
            .iter()
            .any(|c| c.contains("TKT-001") && c.contains("Conflict"))
    );
    assert!(
        r2.conflicts
            .iter()
            .any(|c| c.contains("TKT-002") && c.contains("duplicate remote markers"))
    );

    // Verify human text was NOT overwritten remotely and outbox records reflect Conflict status.
    let body1_after = transport.state.lock().expect("lock").issues[&1]["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(body1_after.contains("Human note: keep custom rollback instructions."));

    let op1 = store
        .get_outbox_op(
            &plan.project_id,
            &deterministic_op_id(
                &plan.project_id,
                &plan.plan_id,
                plan.revision,
                &plan.tickets[0].id,
            ),
        )
        .unwrap()
        .unwrap();
    assert_eq!(op1.status, OutboxStatus::Conflict);
}
