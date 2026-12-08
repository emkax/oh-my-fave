//! Versioned JSON Schema validation and contract compatibility rules.
//!
//! Compatibility policy:
//! - Security-critical contracts (`ApprovalRecord`, `PolicyRequest`, `TicketScope`, `ActionKind`)
//!   use `additionalProperties: false` and `#[serde(deny_unknown_fields)]` so unknown fields
//!   ALWAYS fail closed.
//! - Forward-compatible data containers (`Ticket`, `PlanRevision`, `Handoff`, `VerificationResult`)
//!   tolerate unknown non-critical fields at the JSON Schema level when documented as additive
//!   metadata, while strictly enforcing `schema_version == 1` and all required typed fields.

use serde_json::Value;

use crate::error::{HarnessError, Result};

pub const TICKET_V1_SCHEMA: &str = include_str!("../../../schemas/ticket.v1.schema.json");
pub const PLAN_REVISION_V1_SCHEMA: &str =
    include_str!("../../../schemas/plan-revision.v1.schema.json");
pub const HANDOFF_V1_SCHEMA: &str = include_str!("../../../schemas/handoff.v1.schema.json");
pub const APPROVAL_V1_SCHEMA: &str = include_str!("../../../schemas/approval.v1.schema.json");
pub const VERIFICATION_RESULT_V1_SCHEMA: &str =
    include_str!("../../../schemas/verification-result.v1.schema.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractSchema {
    TicketV1,
    PlanRevisionV1,
    HandoffV1,
    ApprovalV1,
    VerificationResultV1,
}

impl ContractSchema {
    pub fn raw_schema(self) -> &'static str {
        match self {
            ContractSchema::TicketV1 => TICKET_V1_SCHEMA,
            ContractSchema::PlanRevisionV1 => PLAN_REVISION_V1_SCHEMA,
            ContractSchema::HandoffV1 => HANDOFF_V1_SCHEMA,
            ContractSchema::ApprovalV1 => APPROVAL_V1_SCHEMA,
            ContractSchema::VerificationResultV1 => VERIFICATION_RESULT_V1_SCHEMA,
        }
    }
}

/// Validates a JSON value against one of the pinned v1 contract schemas.
pub fn validate_against_schema(schema: ContractSchema, instance: &Value) -> Result<()> {
    let schema_json: Value = serde_json::from_str(schema.raw_schema())
        .map_err(|e| HarnessError::Validation(format!("corrupt embedded schema: {e}")))?;
    let validator = jsonschema::validator_for(&schema_json)
        .map_err(|e| HarnessError::Validation(format!("schema compile error: {e}")))?;

    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|e| e.to_string())
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(HarnessError::Validation(format!(
            "schema validation failed: {}",
            errors.join("; ")
        )))
    }
}
