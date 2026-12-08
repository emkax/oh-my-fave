---
name: frontend-contract-integration
description: Integrate frontend clients and mock adapters strictly against the approved API contract without inventing undocumented endpoints. Use for front-end integration tickets.
---

# Frontend Contract Integration

- Derive request/response shapes solely from the approved `API-CONTRACT.yaml` and fixtures.
- Fail/block the ticket if a required contract reference is missing rather than guessing endpoints.
- Never modify backend source files or bypass security checks to force integration.
