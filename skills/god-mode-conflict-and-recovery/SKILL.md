---
name: god-mode-conflict-and-recovery
description: Resolve contract drift, merge conflicts, crashed-worker leases/outbox reconciliation, and stale approvals safely without blind retries.
---

# God Mode: Conflict Resolution & Crash Recovery

Keep multi-agent runs consistent and free of duplicate side effects when contracts change, merges collide, or workers crash mid-flight.

## Conflict Playbook
- **Contract revision drift:** pause all downstream consumer/provider tickets immediately, record an explicit revised contract version, require operator/PM acceptance, and re-queue affected tickets against the new digest.
- **Write-scope / merge collision:** never silently overwrite or force-push; block conflicting tickets on the staging branch, inspect exact conflicting paths, and assign a single explicit owner to resolve cleanly.
- **Out-of-scope folder docs:** when a specialist reports missing `.md` guides in `shared` or another role's folder, dispatch the owning role or surface an operator `ohmyfave structure scaffold --apply` action.

## Crash & Resume Reconciliation
1. **Reconcile durable state first:** inspect SQLite runs, active leases, Git worktrees, and outbox operations before launching any retry.
2. **Release stale leases & orphan worktrees** cleanly after verifying no live child process remains.
3. **Never blindly replay ambiguous external writes:** for timed-out GitHub or external mutations, reconcile remote markers/item IDs before retrying.
4. **Revalidate revisions on resume:** verify plan revision, policy revision, approval expiry/nonce, and base SHA — stale approvals require fresh operator approval.
5. **Escalate cleanly when blocked:** emit a concise recovery report listing completed tickets, blocked reasons, exact SHAs, and required operator decisions.
