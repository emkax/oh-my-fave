use std::collections::BTreeMap;
use std::sync::Mutex;

use chrono::Utc;
use harness_core::{ApprovalRecord, HarnessError, ProjectId, Result, Role, Sha256Digest};
use harness_policy::Redactor;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::registry::validate_egress_url;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedExternalResource {
    pub url: String,
    pub content: String,
    pub content_sha256: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocUpdatePreview {
    pub url: String,
    pub previous_sha256: Sha256Digest,
    pub next_content: String,
    pub diff_summary: String,
    pub preview_digest: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocUpdateResult {
    pub url: String,
    pub applied_digest: Sha256Digest,
    pub write_count: usize,
}

pub trait ConnectorTransport: Send + Sync {
    fn get_text(&self, url: &str) -> Result<String>;
    fn put_text(&self, url: &str, body: &str) -> Result<()>;
}

/// Deterministic in-memory mock transport for local verification without live credentials/egress.
#[derive(Debug, Default)]
pub struct MockConnectorTransport {
    resources: Mutex<BTreeMap<String, String>>,
    writes: Mutex<Vec<(String, String)>>,
}

impl MockConnectorTransport {
    pub fn seed(&self, url: impl Into<String>, content: impl Into<String>) {
        self.resources
            .lock()
            .expect("mock connector lock")
            .insert(url.into(), content.into());
    }

    pub fn write_count(&self) -> usize {
        self.writes.lock().expect("mock connector lock").len()
    }
}

impl ConnectorTransport for MockConnectorTransport {
    fn get_text(&self, url: &str) -> Result<String> {
        self.resources
            .lock()
            .expect("mock connector lock")
            .get(url)
            .cloned()
            .ok_or_else(|| HarnessError::NotFound(format!("mock connector missing url '{url}'")))
    }

    fn put_text(&self, url: &str, body: &str) -> Result<()> {
        let mut res = self.resources.lock().expect("mock connector lock");
        res.insert(url.to_string(), body.to_string());
        drop(res);
        self.writes
            .lock()
            .expect("mock connector lock")
            .push((url.to_string(), body.to_string()));
        Ok(())
    }
}

/// Scoped connector for read-only design specs and preview/approval-gated external documentation.
pub struct DocumentDesignConnector<T: ConnectorTransport> {
    transport: T,
    redactor: Redactor,
}

impl<T: ConnectorTransport> DocumentDesignConnector<T> {
    pub fn new(transport: T, redactor: Redactor) -> Self {
        Self {
            transport,
            redactor,
        }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn fetch_design_spec(&self, role: Role, url: &str) -> Result<FetchedExternalResource> {
        if !matches!(
            role,
            Role::ProjectManager | Role::FrontEnd | Role::GodMode | Role::Reviewer
        ) {
            return Err(HarnessError::PolicyDenied(format!(
                "role {role} is not permitted to fetch design specs"
            )));
        }
        self.fetch_redacted(url)
    }

    pub fn fetch_external_doc(&self, _role: Role, url: &str) -> Result<FetchedExternalResource> {
        self.fetch_redacted(url)
    }

    fn fetch_redacted(&self, url: &str) -> Result<FetchedExternalResource> {
        validate_egress_url(url, false)?;
        let raw = self.transport.get_text(url)?;
        let redacted = self.redactor.redact_str(&raw);
        let content_sha256 = Sha256Digest::from_bytes(redacted.as_bytes());
        Ok(FetchedExternalResource {
            url: url.to_string(),
            content: redacted,
            content_sha256,
        })
    }

    pub fn preview_doc_update(
        &self,
        role: Role,
        url: &str,
        new_content: &str,
    ) -> Result<DocUpdatePreview> {
        if !matches!(role, Role::ProjectManager | Role::GodMode) {
            return Err(HarnessError::PolicyDenied(format!(
                "role {role} is not permitted to preview external document updates"
            )));
        }
        validate_egress_url(url, false)?;
        let existing = self.transport.get_text(url).unwrap_or_default();
        let previous_sha256 = Sha256Digest::from_bytes(existing.as_bytes());
        let diff_summary = format!(
            "old_lines={}, new_lines={}, target={}",
            existing.lines().count(),
            new_content.lines().count(),
            url
        );
        let preview_digest = compute_preview_digest(url, new_content)?;

        Ok(DocUpdatePreview {
            url: url.to_string(),
            previous_sha256,
            next_content: new_content.to_string(),
            diff_summary,
            preview_digest,
        })
    }

    pub fn apply_doc_update(
        &self,
        role: Role,
        project_id: &ProjectId,
        preview: &DocUpdatePreview,
        approval: Option<&ApprovalRecord>,
    ) -> Result<DocUpdateResult> {
        if !matches!(role, Role::ProjectManager | Role::GodMode) {
            return Err(HarnessError::PolicyDenied(format!(
                "role {role} is not permitted to apply external document updates"
            )));
        }
        validate_egress_url(&preview.url, false)?;

        let approval = approval.ok_or_else(|| {
            HarnessError::ApprovalRequired(
                "external document update requires explicit operator approval".into(),
            )
        })?;
        if approval.actor.eq_ignore_ascii_case("model") {
            return Err(HarnessError::PolicyDenied(
                "model-authored approvals are forbidden for external document updates".into(),
            ));
        }
        if approval.project_id != *project_id {
            return Err(HarnessError::PolicyDenied(format!(
                "approval project {} != target project {}",
                approval.project_id, project_id
            )));
        }
        if approval.operation_type != "external_doc_update" {
            return Err(HarnessError::PolicyDenied(format!(
                "approval operation '{}' != 'external_doc_update'",
                approval.operation_type
            )));
        }
        if approval.consumed_at.is_some() {
            return Err(HarnessError::PolicyDenied(
                "approval has already been consumed".into(),
            ));
        }
        if approval.expires_at <= Utc::now() {
            return Err(HarnessError::PolicyDenied("approval has expired".into()));
        }

        let recomputed = compute_preview_digest(&preview.url, &preview.next_content)?;
        if approval.canonical_arg_digest != recomputed || recomputed != preview.preview_digest {
            return Err(HarnessError::PolicyDenied(
                "approval digest does not match external document preview payload".into(),
            ));
        }

        self.transport
            .put_text(&preview.url, &preview.next_content)?;
        Ok(DocUpdateResult {
            url: preview.url.clone(),
            applied_digest: recomputed,
            write_count: 1,
        })
    }
}

pub fn compute_preview_digest(url: &str, content: &str) -> Result<Sha256Digest> {
    let mut h = Sha256::new();
    h.update(url.as_bytes());
    h.update(b"\n---\n");
    h.update(content.as_bytes());
    let mut hex_str = String::with_capacity(64);
    for b in h.finalize() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex_str, "{b:02x}");
    }
    Sha256Digest::new(hex_str)
}
