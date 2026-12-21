---
name: backend-migrations-testing
description: Write reversible expand-contract migrations, parameterized SQL, CAS persistence, and unit/integration tests via run_profile.
---

# Backend Migrations & Testing

Treat persistence and migrations as irreversible-risk operations: make every change atomic, reversible, parameterized, and thoroughly tested on fixtures.

## Migration Discipline
- Use **expand-contract** for breaking schema changes: add nullable/new columns or tables first, backfill safely, switch reads/writes, drop legacy columns only in a separate approved release.
- Write forward AND explicit rollback/recovery notes for every migration.
- Enforce foreign keys, `NOT NULL`, `UNIQUE` operation IDs, and CHECK constraints at the database layer.
- Always use parameterized queries (prepared statements) — never string-concatenate SQL.
- Use transactions and revision compare-and-swap (CAS) for state transitions and outbox operations.

## Testing Expectations
- Test against disposable temp/fixture databases (never production!).
- Cover:
  - Migration from empty DB + idempotent re-run / restart restore.
  - Happy path AND invalid input, missing record, duplicate operation (idempotency), stale CAS revision conflict, and cross-project/tenant read denial.
  - Rollback/recovery behavior after simulated partial failure.
- Run configured backend test/lint profiles through the trusted command broker (`run_profile`).

## Handoff Evidence
- Record `base_sha`, `head_sha`, changed files, migration rollback note, test commands with exit codes, and log artifact IDs in the structured `Handoff`.
- Keep folder `README.md` accurate for new migration or test directories.
