---
name: testing-e2e-and-contract-verification
description: Verify OpenAPI/schema conformance and full vertical-slice API-to-UI E2E flows using deterministic offline fixtures labeled vs live runs.
---

# Testing: E2E & Contract Verification

Prove that independently developed `back-end` and `front-end` slices integrate seamlessly against the exact agreed contract without silent drift.

## Contract Conformance Checks
- Validate every canonical request/response payload, ticket, handoff, plan, and approval against versioned JSON Schema / OpenAPI specs (`schemas/*.v1.schema.json`, `API-CONTRACT.yaml`).
- Verify error status codes and error envelopes match contract definitions (not ad-hoc plain-text responses).
- Detect breaking drift (renamed fields, changed types, tightened required fields, altered status codes) immediately and block integration until resolved.

## Vertical-Slice E2E Flow
- Exercise the full lifecycle offline using deterministic fixtures:
  1. Intake brief -> PM artifacts -> human approval.
  2. Sync preview / mock GitHub outbox (verify repeat sync produces zero duplicates).
  3. Scoped BE + FE execution against frozen contract.
  4. Controlled staging integration (verify primary checkout untouched, conflicts blocked).
  5. Intentional defect -> failing independent gate -> bounded rework -> passing gate on new SHA.
  6. Review package & draft PR preview with complete `REQ -> AC -> TKT -> SHA -> Gate` traceability.

## Labeling & Evidence
- Clearly label every check as **offline mock**, **loopback HTTP**, **live runtime handshake**, or **live external service**.
- Never describe mock E2E results as live production verification.
- Record exact commands, exit codes, log artifact IDs, and SHA in `reports/**`.
