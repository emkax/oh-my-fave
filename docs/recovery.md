# Durable Recovery, Outbox Reconciliation & Runbooks

## 1. Durable State & Concurrency Safety

- All plans, tickets, dependencies, active scope leases, approvals, verification gates, GitHub mappings, outbox operations, audit events, and run records live in SQLite (`0001_initial.sql`) with WAL mode and strict foreign keys.
- State transitions use optimistic **Compare-and-Swap (CAS)** revisions so concurrent workers or crash retries cannot silently overwrite intermediate transitions.

## 2. Bounded Repair Loops (`MAX_REPAIR_ATTEMPTS = 2`)

- When `TrustedVerificationRunner` detects a defect, `DefectReport` routes rework back to the owning specialist role (`BackEnd` or `FrontEnd`) via `RepairLoopTracker`.
- Up to 2 repair attempts are re-queued (`Blocked -> Queued`); a 3rd failure transitions to `EscalatedToOperator` and halts automated looping cleanly.

## 3. GitHub Outbox Reconciliation (Zero Blind Retries)

- `GitHubOutboxPublisher` assigns deterministic `OperationId` values derived from `(project_id, plan_id, plan_revision, ticket_id)` and embeds `<!-- harness:ticket-id=TKT-xxx -->` markers in issue bodies.
- Before creating an issue, the publisher queries existing issues by marker:
  - **0 matches:** creates issue and immediately records local mapping + body SHA-256.
  - **1 match after client timeout:** reconciles local `github_mappings` without duplicating.
  - **1 match with remote human edits:** pauses (`OutboxStatus::Conflict`) preserving human text.
  - **>1 matches:** pauses (`OutboxStatus::Conflict`) for manual deduplication.

## 4. Crash Recovery (`harness runs resume <run-id>`)

`reconcile_after_crash` automatically:
1. Releases expired leases and leases belonging to dead runs, then prunes orphaned Git worktrees (`git worktree prune`).
2. Lists incomplete `outbox_operations` (`Pending`, `InFlight`, `Conflict`, `Failed`) for idempotent resume.
3. Invalidates stale QA gates whenever `HEAD` SHA moved (`invalidate_gates_for_sha_change`).
4. Flags stale/expired/digest-mismatched approvals so operators must re-approve before resuming external mutations.
