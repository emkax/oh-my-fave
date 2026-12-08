---
name: pm-ticket-decomposition
description: Decompose approved requirements into a cycle-free ticket DAG with disjoint role write scopes, contract refs, and verification expectations. Use when generating tickets.json and TRACEABILITY.csv.
---

# PM Ticket Decomposition

- Break requirements into small, single-role tickets (`back-end`, `front-end`, `testing`) with `TKT-###` IDs.
- Ensure parallel `back-end` and `front-end` tickets have non-overlapping `write_paths` and shared `contract_refs`.
- Require every `AC-###` to be covered by at least one ticket verification expectation.
- Never authorize application-source writes or direct shell execution for `project-manager`.
