---
name: backend-migrations-testing
description: Author reversible sandbox migrations, unit/integration tests, and structured backend handoff evidence. Use for back-end persistence and verification tasks.
---

# Backend Migrations & Testing

- Keep migrations deterministic with explicit rollback or recovery notes.
- Run configured backend test profiles through the trusted command broker (`run_profile`).
- Record `base_sha`, `head_sha`, changed files, and test log artifact IDs in the structured `Handoff`.
