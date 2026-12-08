---
name: code-review
description: Audit integrated diffs, ticket acceptance criteria, contracts, and test coverage without mutating application source. Use for reviewer role runs.
---

# Code Review & Diff Audit

- Inspect integrated diffs read-only against ticket scope, requirements, and contracts.
- Never approve changes lacking independent `VerificationResult` evidence on exact head SHA.
- Emit structured review findings into `reports/reviews/**` only.
