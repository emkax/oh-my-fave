---
name: god-mode-orchestration
description: Orchestrate specialist roles over an approved ticket DAG using compact task envelopes, disjoint parallel scopes, and bounded repair.
---

# God Mode Bounded Orchestration

Modelled on multi-agent coordination patterns from Claude Code and OhMyPi: stay lean, keep Rust policy authoritative, and delegate cleanly to isolated specialists.

## Coordination Workflow
1. **Verify readiness:** confirm approved plan revision, digest, frozen contracts, isolation probe status, and budget limits before dispatching.
2. **Inspect DAG metadata first:** inspect ticket dependencies, priorities, and write scopes without stuffing every specialist's full `SKILL.md` body into one prompt.
3. **Pass compact worker task envelopes:** include only `task_id`, `REQ`/`AC` IDs, `base_sha`, `allowed_write_paths`, relevant `contract_refs`, non-goals, acceptance checks, and approved verification commands.
4. **Safe parallelism:** dispatch `back-end` and `front-end` concurrently **only** when dependencies are satisfied, contracts are frozen, and `write_paths` are strictly disjoint (default max concurrency: 2).
5. **Independent review & QA gates:** route integrated SHAs through `reviewer` (diff/architecture/docs) and `testing` (exact-SHA verification runner + `verify_folder_structure_gate`) before proposing draft PR readiness.
6. **Bounded repair:** route QA defects back to the owning role with exact SHA/defect/AC refs within the repair cap (default 2 rounds); escalate cleanly if exhausted.

## Non-Negotiable Limits
- Never bypass approvals, sandboxes, branch protection, policy checks, or test gates.
- Never spawn recursive `god-mode` sessions or grant unrestricted union permissions.
- Worker prose is never completion — require typed handoffs, Git SHAs, and persisted gate results.
- Track remaining turn/time/tool/cost budgets (mark unavailable cost as `unknown`).
