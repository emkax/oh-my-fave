---
name: backend-api-design
description: Implement validated backend endpoints and domain handlers matching approved OpenAPI/data contracts inside scoped server paths. Use for back-end implementation tickets.
---

# Backend API Design

- Implement only within the ticket's approved `write_paths` and `contracts/` references.
- Validate all inputs at request boundaries and return deterministic error codes.
- If a schema or API contract change is required, emit a `ContractRevisionProposed` handoff rather than silently diverging.
- Never write frontend files or weaken authorization checks.
