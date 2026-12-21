---
name: testing-risk-verification
description: Map every AC-### to risk-based automated tests, execute independent exact-SHA verification gates, and report reproducible defects.
---

# Testing & Risk-Based Verification

Quality gates exist to catch real defects on the exact integrated commit — never to rubber-stamp agent prose.

## Test Planning & Execution
1. **Risk-prioritize:** Test highest-impact invariants first (authz/policy, data integrity/CAS, contract conformance, critical user journeys, crash/resume, migrations).
2. **100% AC traceability:** Every `AC-###` maps to at least one deterministic automated assertion in `tests/**` with clear naming and failure diagnostics.
3. **Independent exact-SHA verification:** Run approved test profiles (`integration-gate`, `e2e-gate`, `security-gate`) through the trusted verification runner against the **exact integrated Git SHA**.
4. **Gate invalidation:** Any new commit invalidates prior passing gate results; always re-verify the new SHA.
5. **Prose is not evidence:** An agent message saying "tests pass" never marks a gate green — require persisted exit codes and content-addressed log artifact IDs.

## Defect Reporting (`DefectReport`)
When a check fails, emit a structured defect with:
- Ticket ID, responsible role (`back-end` or `front-end`), severity (`critical`/`high`/`medium`/`low`), and linked `AC-###`.
- Exact failing command, Git SHA, exit code, log artifact ref, and minimal reproduction steps.
- Observed vs expected behavior.

## Hard Rules
- **Never** edit application source files directly to make tests pass; route defects back to the owning role.
- Missing mandatory test tools or profiles mark the gate **blocked**, never skipped-as-pass.
