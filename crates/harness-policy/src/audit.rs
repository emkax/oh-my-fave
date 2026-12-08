use chrono::{DateTime, Utc};
use harness_core::{PolicyDecision, ProjectId, Role, RunId, SessionId, TicketId};
use serde::{Deserialize, Serialize};

use crate::redact::Redactor;

#[derive(Debug, Clone)]
pub struct AuditContext {
    pub correlation_id: String,
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: Option<SessionId>,
    pub ticket_id: Option<TicketId>,
    pub role: Role,
    pub tool_name: String,
    pub latency_ms: i64,
    pub policy_revision: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub correlation_id: String,
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: Option<SessionId>,
    pub ticket_id: Option<TicketId>,
    pub role: Role,
    pub tool_name: String,
    pub decision: String,
    pub reason_code: String,
    pub latency_ms: i64,
    pub policy_revision: u32,
    pub summary: String,
    pub created_at: DateTime<Utc>,
}

impl AuditEntry {
    pub fn from_decision(
        ctx: AuditContext,
        decision: &PolicyDecision,
        raw_summary: &str,
        redactor: &Redactor,
    ) -> Self {
        let (dec_str, reason_code) = match decision {
            PolicyDecision::Allow { reason_code } => ("allow".to_string(), reason_code.clone()),
            PolicyDecision::Deny { reason_code, .. } => ("deny".to_string(), reason_code.clone()),
            PolicyDecision::NeedsApproval { reason_code, .. } => {
                ("needs_approval".to_string(), reason_code.clone())
            }
        };
        Self {
            correlation_id: ctx.correlation_id,
            project_id: ctx.project_id,
            run_id: ctx.run_id,
            session_id: ctx.session_id,
            ticket_id: ctx.ticket_id,
            role: ctx.role,
            tool_name: ctx.tool_name,
            decision: dec_str,
            reason_code,
            latency_ms: ctx.latency_ms,
            policy_revision: ctx.policy_revision,
            summary: redactor.redact_str(raw_summary),
            created_at: Utc::now(),
        }
    }
}
