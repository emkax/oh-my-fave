---
name: pm-ticket-decomposition
description: Break requirements into a cycle-free vertical-slice ticket DAG with disjoint role write scopes, contract refs, and AC verification.
---

# PM Ticket Decomposition

Produce executable tickets that specialists can run safely in parallel with zero write-scope collisions and full requirement-to-test traceability.

## Decomposition Rules
- Prefer small, reviewable vertical slices owned by a single role (`back-end`, `front-end`, `testing`, `reviewer`, `security`, `devops`).
- Assign unique `TKT-###` IDs, explicit `priority`, `requirement_ids`, `acceptance_ids`, `dependencies`, `deliverables`, and `out_of_scope`.
- **Disjoint parallel write scopes:** two tickets that may run concurrently (`back-end` + `front-end`) must have **non-overlapping `write_paths`** and share frozen `contract_refs`.
- **Shared contracts first:** if API/schema changes are needed, put contract approval ahead of both consumer and provider tickets.
- **100% AC coverage:** every `AC-###` must map to at least one ticket `verification` expectation with `kind` (`unit`, `integration`, `contract`, `e2e`, `security`) and expected outcome.
- **Cycle-free DAG:** verify no circular dependencies, missing ticket refs, or dangling `contract_refs`.

## Required Output Artifacts
- `tickets.json` (schema-validated canonical graph)
- `tickets.csv` (spreadsheet-friendly overview)
- `TRACEABILITY.csv` (`REQ-### -> AC-### -> TKT-### -> role -> verification_kind`)
- `FOLDER-STRUCTURE.md` (target folder map, owning role, required `README.md` guide per folder)
- `README.md` (navigation hub for the generated plan revision)

## Boundaries
- Never authorize application-source writes or shell execution for `project-manager`.
- Never treat ticket prose as approval for external GitHub writes; sync requires preview + explicit operator approval.
