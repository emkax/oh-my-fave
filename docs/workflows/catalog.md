# OhMyFAVE Bundled Engineering Workflows

Generated deterministically from `WorkflowCatalog::load_embedded_defaults()` (`workflows/builtin/*.toml`).

| WF ID | Command | Priority | Mutation | Eligible Roles | Summary | Stages | Required Artifacts |
|---|---|---|---|---|---|---|---|
| WF-01 | `/onboard [scope]` | P0 | `read_only` | god-mode, project-manager, back-end, front-end, testing | Understand an existing repository and build a cached project map without editing app code. | inspect_workspace -> synthesize_map -> verify_references | PROJECT-CONTEXT.md, module-map.json |
| WF-02 | `/plan <brief-or-path>` | P0 | `scoped_local_write` | project-manager, god-mode | Convert a brief or to-create inputs into validated requirements, contracts, and tickets. | intake -> draft_plan -> validate_dag -> await_approval | REQUIREMENTS.md, tickets.json, traceability-matrix.csv, manifest.json |
| WF-03 | `/feature <request-or-ticket>` | P0 | `scoped_local_write` | god-mode, back-end, front-end | Deliver a feature end-to-end from approved plan through integrated verification and review. | resolve -> plan_if_missing -> approval -> implement_dag -> integrate -> verify_qa -> review_gate | feature-traceability.json |
| WF-04 | `/implement <ticket-id>` | P0 | `scoped_local_write` | back-end, front-end, testing, god-mode | Execute an approved ticket strictly within its role write scope and verification gate. | resolve_ticket -> prepare_worktree -> execute_specialist -> verify_ticket | implementation-proposal.json, verification-log.txt |
| WF-05 | `/debug <bug-or-log>` (alias: `/fix`) | P0 | `scoped_local_write` | back-end, front-end, god-mode, testing | Reproduce a defect, establish root cause, and verify a minimal scoped regression fix. | redact_and_parse -> reproduce -> patch_fix -> verify_fix | DEBUG-REPORT.md, reproduction-evidence.json |
| WF-06 | `/test <scope>` | P0 | `tests_only` | testing, god-mode | Independently verify target behavior on an exact revision with reproducible evidence. | derive_scenarios -> run_suite -> map_criteria | TEST-REPORT.md, verification-results.json |
| WF-07 | `/review [diff-or-ref]` | P0 | `read_only` | testing, god-mode, back-end, front-end | Inspect diff or ref and produce read-only findings without modifying product code. | pin_diff -> inspect_diff -> emit_report | REVIEW-FINDINGS.json |
| WF-08 | `/review-loop [scope]` | P0 | `scoped_local_write` | god-mode, back-end, front-end | Review, repair blocking findings, and re-verify in a bounded oscillation-checked loop. | initial_review -> bounded_repair -> reverify | REVIEW-LOOP-REPORT.json |
| WF-09 | `/optimize <goal>` | P1 | `scoped_local_write` | god-mode, back-end, front-end | Run bounded benchmark experiments; keep only candidates with verified improvement and passing guards. | baseline -> experiment_loop | experiments.jsonl, OPTIMIZE-REPORT.md |
| WF-10 | `/refactor <scope>` | P1 | `scoped_local_write` | god-mode, back-end, front-end | Refactor target module structure cleanly while preserving observable API and behavior. | characterize -> refactor_slice -> verify_equivalence | REFACTOR-PLAN.md, behavior-preservation.json |
| WF-11 | `/audit <scope>` | P1 | `read_only` | god-mode, back-end, front-end, testing | Assess security, correctness, architecture, and dependencies in read-only mode with evidence. | surface_inventory -> static_and_manual_audit | AUDIT.md, AUDIT-FINDINGS.json |
| WF-12 | `/design <problem>` | P1 | `read_only` | god-mode, project-manager, back-end, front-end | Evaluate architecture alternatives and produce an ADR and draft contracts without implementation. | frame_constraints -> synthesize_adr | DESIGN-ADR.md, draft-contract.json |
| WF-13 | `/sync-project [plan-id]` | P1 | `approved_external` | project-manager, god-mode | Preview and idempotently synchronize approved plan tickets with GitHub Projects v2. | dry_run_preview -> sync_approval -> apply_idempotent_sync | SYNC-PREVIEW.json, SYNC-REPORT.json |
| WF-14 | `/release [ref]` (alias: `/ship`) | P1 | `approved_external` | god-mode, testing | Verify release readiness, tests, rollback docs, and prepare a changelog without deploying. | check_clean_revision -> verify_gates -> prepare_readiness_report | RELEASE-READINESS.md, CHANGELOG-DRAFT.md |
| WF-15 | `/document <scope>` | P1 | `docs_only` | project-manager, god-mode, back-end, front-end, testing | Update engineering documentation strictly from verified repository code, contracts, and commands. | inspect_code_surface -> update_scoped_docs | DOC-VALIDATION.md |

## Run Control Commands

- `/workflows [search]`: browse workflow catalog and prefill editor without auto-executing
- `/workflow-status [run-id]`: inspect persisted workflow run stage states and artifacts
- `/workflow-resume <run-id>`: re-verify workspace state and resume interrupted/paused workflow
- `/workflow-cancel <run-id>`: cancel active workflow and record terminal cancellation state
