use chrono::{Duration, Utc};
use harness_core::{ApprovalId, ApprovalRecord, HarnessError, ProjectId, Role, Sha256Digest};
use harness_mcp::{
    DocumentDesignConnector, McpRegistry, MockConnectorTransport, compute_preview_digest,
};
use harness_policy::Redactor;

fn make_approval(
    project_id: &ProjectId,
    actor: &str,
    digest: Sha256Digest,
    expired: bool,
) -> ApprovalRecord {
    let now = Utc::now();
    ApprovalRecord {
        schema_version: 1,
        id: ApprovalId::new("appr-doc-1").unwrap(),
        project_id: project_id.clone(),
        actor: actor.into(),
        operation_type: "external_doc_update".into(),
        canonical_arg_digest: digest,
        scope: "docs-workspace".into(),
        plan_id: None,
        plan_revision: None,
        created_at: now,
        expires_at: if expired {
            now - Duration::minutes(1)
        } else {
            now + Duration::hours(1)
        },
        nonce: "nonce-doc".into(),
        consumed_at: None,
    }
}

#[test]
fn connectors_register_enforce_ssrf_roles_redaction_preview_and_approval() {
    let reg = McpRegistry::load_embedded_defaults().expect("embedded MCP servers load");
    assert_eq!(reg.list_servers().len(), 6);

    let transport = MockConnectorTransport::default();
    let figma_url = "https://design.example.invalid/files/ui-v1";
    let doc_url = "https://docs-workspace.example.invalid/pages/arch";

    transport.seed(
        figma_url,
        "Figma token layout Header/Nav + leaked ghp_123456789012345678901234567890123456",
    );
    transport.seed(doc_url, "# Architecture\nInitial doc");

    let conn = DocumentDesignConnector::new(transport, Redactor::new());

    // 1. SSRF URLs fail closed
    for bad in [
        "http://design.example.invalid/files/ui-v1",
        "https://127.0.0.1/secret",
        "https://169.254.169.254/latest/meta-data",
        "https://localhost/internal",
        "https://wiki.internal/secret",
    ] {
        assert!(matches!(
            conn.fetch_design_spec(Role::FrontEnd, bad),
            Err(HarnessError::PolicyDenied(_))
        ));
    }

    // 2. Role restriction + secret redaction
    assert!(matches!(
        conn.fetch_design_spec(Role::BackEnd, figma_url),
        Err(HarnessError::PolicyDenied(_))
    ));
    let fetched = conn.fetch_design_spec(Role::FrontEnd, figma_url).unwrap();
    assert!(!fetched.content.contains("ghp_123456"));
    assert!(fetched.content.contains("Figma token layout"));

    // 3. Preview performs zero writes
    let preview = conn
        .preview_doc_update(Role::ProjectManager, doc_url, "# Architecture\nUpdated v2")
        .unwrap();
    assert_eq!(conn.transport().write_count(), 0);

    // 4. Write rejects missing, expired, mismatched, model-forged approvals, and unauthorized roles
    let proj = ProjectId::new("proj-conn").unwrap();
    assert!(matches!(
        conn.apply_doc_update(Role::ProjectManager, &proj, &preview, None),
        Err(HarnessError::ApprovalRequired(_))
    ));
    assert!(matches!(
        conn.apply_doc_update(
            Role::ProjectManager,
            &proj,
            &preview,
            Some(&make_approval(
                &proj,
                "model",
                preview.preview_digest.clone(),
                false
            ))
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        conn.apply_doc_update(
            Role::ProjectManager,
            &proj,
            &preview,
            Some(&make_approval(
                &proj,
                "operator",
                preview.preview_digest.clone(),
                true
            ))
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        conn.apply_doc_update(
            Role::ProjectManager,
            &proj,
            &preview,
            Some(&make_approval(
                &proj,
                "operator",
                compute_preview_digest(doc_url, "other").unwrap(),
                false
            ))
        ),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert_eq!(conn.transport().write_count(), 0);

    // 5. Valid operator approval bound to preview digest succeeds
    let valid_appr = make_approval(&proj, "operator", preview.preview_digest.clone(), false);
    let applied = conn
        .apply_doc_update(Role::ProjectManager, &proj, &preview, Some(&valid_appr))
        .unwrap();
    assert_eq!(applied.write_count, 1);
    assert_eq!(conn.transport().write_count(), 1);
    assert_eq!(
        conn.fetch_external_doc(Role::Reviewer, doc_url)
            .unwrap()
            .content,
        "# Architecture\nUpdated v2"
    );
}
