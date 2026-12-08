# Harness Boundary Contract Schemas (v1)

## Compatibility & Fail-Closed Rules

1. **Security-sensitive schemas** (`approval.v1.schema.json`, plus `scope` inside `ticket.v1.schema.json`) set `"additionalProperties": false` and reject unknown fields (`#[serde(deny_unknown_fields)]` in Rust). Unknown security fields MUST fail closed.
2. **Data-container schemas** (`ticket.v1.schema.json`, `plan-revision.v1.schema.json`, `handoff.v1.schema.json`, `verification-result.v1.schema.json`) enforce `"schema_version": { "const": 1 }` and all typed required fields while permitting documented additive non-critical fields at the top level (`"additionalProperties": true`).
