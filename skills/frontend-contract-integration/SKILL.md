---
name: frontend-contract-integration
description: Build typed API clients matching approved contracts with runtime boundary checks, cancellation, optimistic rollback, and zero invented routes.
---

# Frontend Contract Integration

Treat the approved API contract (`API-CONTRACT.yaml` / JSON Schema) as the single source of truth between backend and frontend.

## Integration Rules
1. **No invented endpoints or fields:** If a required endpoint or field is missing or ambiguous, stop and emit a `ContractRevisionProposed` / blocked handoff instead of guessing.
2. **Typed client layer:** Centralize API calls in a thin typed client with base URL config, request timeouts, `AbortController` cancellation on unmount/navigation, and consistent error normalization.
3. **Runtime boundary parsing:** Validate unexpected/malformed API responses defensively at the client boundary so partial/null server fields cannot crash the UI.
4. **Safe mutations:** Disable duplicate submits while in flight; if using optimistic updates, always roll back cleanly and show an error banner on failure.
5. **Security hygiene:**
   - Never store raw long-lived API secrets or provider keys in browser `localStorage` or client bundles.
   - Never render untrusted HTML with `dangerouslySetInnerHTML` / `innerHTML` without strict sanitization.
   - Escape/validate dynamic URLs (block `javascript:` / unsafe protocols).
6. **Deterministic tests:** Mock the transport strictly against approved contract shapes (success, validation `400/422`, auth `401/403`, conflict `409`, rate-limit `429`, network error).

## Verification
- Run frontend typecheck, lint, unit, and build profiles via `run_profile`.
- Keep folder `README.md` current when adding API clients, hooks, or mocks.
