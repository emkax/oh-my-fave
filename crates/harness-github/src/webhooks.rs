use std::fmt::Write as _;
use std::sync::Arc;

use harness_core::{HarnessError, ProjectId, Result, TicketId, TicketStatus};
use harness_store::{OutboxStatus, SqliteStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::client::{body_sha256, extract_ticket_markers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookHeaders {
    pub delivery_id: String,
    pub event: String,
    pub signature_256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookConflict {
    pub ticket_id: TicketId,
    pub issue_number: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookReconcileOutcome {
    pub delivery_id: String,
    pub event: String,
    pub ticket_id: Option<TicketId>,
    pub action: String,
    pub remote_state: Option<String>,
    pub status_drift: Option<String>,
    pub conflict: Option<WebhookConflict>,
}

/// Computes `sha256=<hex>` GitHub webhook signature using RFC 2104 HMAC-SHA256.
pub fn compute_github_signature(secret: &[u8], payload: &[u8]) -> String {
    let mac = hmac_sha256(secret, payload);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256=");
    for b in mac {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Constant-time verification of `X-Hub-Signature-256` against the raw request body.
pub fn verify_github_signature(secret: &[u8], payload: &[u8], header: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(hex_part) = header.trim().strip_prefix("sha256=") else {
        return false;
    };
    if hex_part.len() != 64 {
        return false;
    }
    let Some(provided) = decode_hex_32(hex_part) else {
        return false;
    };
    let expected = hmac_sha256(secret, payload);
    constant_time_eq(&expected, &provided)
}

pub struct WebhookProcessor {
    store: Arc<SqliteStore>,
    webhook_secret: Vec<u8>,
}

impl WebhookProcessor {
    pub fn new(store: Arc<SqliteStore>, webhook_secret: impl Into<Vec<u8>>) -> Self {
        Self {
            store,
            webhook_secret: webhook_secret.into(),
        }
    }

    pub fn process_event(
        &self,
        project_id: &ProjectId,
        headers: &WebhookHeaders,
        raw_body: &[u8],
    ) -> Result<WebhookReconcileOutcome> {
        if !verify_github_signature(&self.webhook_secret, raw_body, &headers.signature_256) {
            return Err(HarnessError::PolicyDenied(
                "invalid or missing X-Hub-Signature-256 webhook signature".into(),
            ));
        }

        let payload_digest = {
            let mut h = Sha256::new();
            h.update(raw_body);
            let mut s = String::with_capacity(64);
            for b in h.finalize() {
                let _ = write!(&mut s, "{b:02x}");
            }
            s
        };

        let is_new = self.store.record_webhook_delivery_once(
            &headers.delivery_id,
            &headers.event,
            &payload_digest,
        )?;
        if !is_new {
            return Err(HarnessError::StateConflict(format!(
                "duplicate webhook delivery '{}' rejected (replay protection)",
                headers.delivery_id
            )));
        }

        let payload: Value = serde_json::from_slice(raw_body)
            .map_err(|e| HarnessError::Validation(format!("invalid webhook JSON body: {e}")))?;
        let action = payload
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        if headers.event != "issues" {
            return Ok(WebhookReconcileOutcome {
                delivery_id: headers.delivery_id.clone(),
                event: headers.event.clone(),
                ticket_id: None,
                action,
                remote_state: None,
                status_drift: None,
                conflict: None,
            });
        }

        let issue = payload
            .get("issue")
            .ok_or_else(|| HarnessError::Validation("issues webhook missing 'issue'".into()))?;
        let issue_number = issue.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
        let remote_state = issue
            .get("state")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let remote_body = issue.get("body").and_then(|v| v.as_str()).unwrap_or("");
        let remote_sha = body_sha256(remote_body)?;

        let markers = extract_ticket_markers(remote_body);
        let ticket_id = markers.first().map(TicketId::new).transpose()?;

        let mut conflict = None;
        let mut status_drift = None;

        if let Some(ref tid) = ticket_id {
            let ops = self.store.list_outbox_ops_for_ticket(project_id, tid)?;
            let expected_body_sha = ops.iter().find_map(|op| {
                op.payload
                    .get("body_sha256")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
            });

            let is_human_edit = action == "edited"
                || payload.get("changes").and_then(|c| c.get("body")).is_some()
                || payload
                    .get("changes")
                    .and_then(|c| c.get("title"))
                    .is_some()
                || expected_body_sha
                    .as_deref()
                    .is_some_and(|exp| exp != remote_sha.as_str());

            if is_human_edit {
                let reason = format!(
                    "remote human edit detected on GitHub issue #{issue_number} for {tid}; local outbox marked Conflict without blind overwrite"
                );
                for op in ops {
                    if op.status != OutboxStatus::Conflict {
                        let conflict_payload = json!({
                            "previous_payload": op.payload,
                            "remote_body_sha256": remote_sha,
                            "delivery_id": headers.delivery_id,
                            "issue_number": issue_number,
                            "preserve_remote_edits": true,
                        });
                        self.store.update_outbox_cas(
                            project_id,
                            &op.id,
                            op.revision,
                            OutboxStatus::Conflict,
                            Some(&reason),
                            &conflict_payload,
                        )?;
                    }
                }
                conflict = Some(WebhookConflict {
                    ticket_id: tid.clone(),
                    issue_number,
                    reason,
                });
            }

            if let Ok(local_ticket) = self.store.get_ticket(project_id, tid)
                && let Some(ref rstate) = remote_state
            {
                let local_done = matches!(local_ticket.status, TicketStatus::Done);
                if rstate == "closed" && !local_done {
                    status_drift = Some(format!(
                        "remote issue #{issue_number} is closed while local {tid} is {:?}",
                        local_ticket.status
                    ));
                } else if rstate == "open" && local_done {
                    status_drift = Some(format!(
                        "remote issue #{issue_number} was reopened while local {tid} is Done"
                    ));
                }
            }
        }

        Ok(WebhookReconcileOutcome {
            delivery_id: headers.delivery_id.clone(),
            event: headers.event.clone(),
            ticket_id,
            action,
            remote_state,
            status_drift,
            conflict,
        })
    }
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_pad = [0_u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut hasher = Sha256::new();
        hasher.update(key);
        k_pad[..32].copy_from_slice(&hasher.finalize());
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }

    let mut i_key_pad = [0_u8; BLOCK_SIZE];
    let mut o_key_pad = [0_u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        i_key_pad[i] = k_pad[i] ^ 0x36;
        o_key_pad[i] = k_pad[i] ^ 0x5c;
    }

    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0_u8; 32];
    let bytes = hex.as_bytes();
    for i in 0..32 {
        let hi = from_hex_digit(bytes[i * 2])?;
        let lo = from_hex_digit(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
