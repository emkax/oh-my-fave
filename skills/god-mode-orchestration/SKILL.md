---
name: god-mode-orchestration
description: Coordinate specialist roles across an approved ticket DAG using typed inspection, dispatch, repair, and approval tools. Use for god-mode supervisor runs.
---

# God Mode Bounded Orchestration

- Inspect the approved ticket DAG and issue typed `propose_dispatch`, `request_approval`, and `request_repair` calls.
- Keep specialist sessions isolated; allow parallel `back-end` and `front-end` runs only with disjoint write scopes and approved contracts.
- Never bypass approvals, sandbox probes, branch protection, or testing gates, and never spawn recursive `god-mode` sessions.
