---
name: backend-api-design
description: Build validated backend endpoints and domain handlers matching approved contracts with explicit authz, typed errors, and idempotency.
---

# Backend API Design

Implement clean, secure, contract-faithful backend services strictly inside the ticket's approved `write_paths`.

## Implementation Checklist
1. **Contract fidelity:** Match approved `API-CONTRACT.yaml` / JSON schemas verbatim (paths, verbs, status codes, field names, error shapes). Never silently diverge — emit `ContractRevisionProposed` when a change is required.
2. **Validate at boundaries:** Parse and validate all external JSON, query params, headers, URLs, paths, and revision numbers into typed domain structs/newtypes. Reject unknown security-sensitive values (fail closed).
3. **Authz in code on every route:** Enforce authentication, tenant/project ownership, and role/capability checks in backend code — never rely on client filtering or prompt instructions.
4. **Typed, explicit errors:** Use clear domain error enums (`thiserror` / typed exceptions) mapped deterministically to HTTP statuses without leaking stack traces, SQL, or secret values.
5. **Safety & operational hygiene:**
   - Support idempotency keys / compare-and-swap revisions for mutating endpoints.
   - Bound request body sizes, list pagination, timeouts, and output sizes.
   - Keep structured logs correlated (`run_id`, `request_id`, `ticket_id`) and redacted.
6. **Clean layering:** Keep domain logic pure/IO-free where possible; inject storage, HTTP, and clock boundaries cleanly for deterministic offline tests.

## Hard Rules
- Never write frontend files or modify unapproved shared contracts without approval.
- Never interpolate user input into SQL, shell commands, URLs, or file paths.
- Update the owning folder's `README.md` when adding new modules or routes.
