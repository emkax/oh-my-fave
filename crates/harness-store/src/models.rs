use chrono::{DateTime, Utc};
use harness_core::{
    GitSha, OperationId, PlanId, ProjectId, Role, RunId, RunStatus, SessionId, TicketId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub name: String,
    pub repo_path: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: RunId,
    pub project_id: ProjectId,
    pub plan_id: Option<PlanId>,
    pub role: Role,
    pub status: RunStatus,
    pub revision: u32,
    pub policy_revision: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionRecord {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub role: Role,
    pub ticket_id: Option<TicketId>,
    pub pi_session_id: Option<String>,
    pub pi_session_file: Option<String>,
    pub policy_revision: u32,
    pub base_sha: Option<GitSha>,
    pub status: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolEventRecord {
    pub project_id: ProjectId,
    pub run_id: RunId,
    pub session_id: Option<SessionId>,
    pub ticket_id: Option<TicketId>,
    pub role: Role,
    pub correlation_id: String,
    pub tool_name: String,
    pub decision: String,
    pub reason_code: String,
    pub latency_ms: i64,
    pub policy_revision: u32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubMappingRecord {
    pub project_id: ProjectId,
    pub ticket_id: TicketId,
    pub issue_number: u64,
    pub issue_node_id: String,
    pub project_item_id: Option<String>,
    pub last_synced_revision: u32,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    Pending,
    InFlight,
    Succeeded,
    Conflict,
    Failed,
}

impl OutboxStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxStatus::Pending => "pending",
            OutboxStatus::InFlight => "in_flight",
            OutboxStatus::Succeeded => "succeeded",
            OutboxStatus::Conflict => "conflict",
            OutboxStatus::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(OutboxStatus::Pending),
            "in_flight" => Some(OutboxStatus::InFlight),
            "succeeded" => Some(OutboxStatus::Succeeded),
            "conflict" => Some(OutboxStatus::Conflict),
            "failed" => Some(OutboxStatus::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboxOperationRecord {
    pub id: OperationId,
    pub project_id: ProjectId,
    pub plan_id: PlanId,
    pub ticket_id: TicketId,
    pub kind: String,
    pub status: OutboxStatus,
    pub revision: u32,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub payload: Value,
    pub updated_at: DateTime<Utc>,
}
