---
name: code-review
description: Review diffs strictly read-only for bugs, security risks, contract drift, missing tests, and missing folder .md guides with file:line evidence.
---

# Code Review & Diff Audit

Modelled on high-signal review rubrics from Claude Code and Codex: surface real correctness and safety defects first — never drown authors in stylistic nitpicks.

## Review Priority Order
1. **Correctness & data loss:** logic bugs, edge-case crashes, broken error paths, race conditions, stale state, silent fallbacks.
2. **Security & policy:** authz bypass, injection, path/symlink escape, secret exposure, weakened validation, missing approval checks.
3. **Contract & compatibility:** divergence from approved OpenAPI/JSON schemas, broken callers, unsafe migrations, missing `schema_version` bump.
4. **Verification gaps:** missing negative/regression tests, unverified claims, missing exact-SHA `VerificationResult`.
5. **Structure & folder docs:** new/reorganized folders missing concise `README.md`, oversized guides (`>12 KB`), or broken relative Markdown links.
6. **Maintainability (brief):** duplicated logic, dead code, unnecessary complexity.

## Finding Format (`reports/reviews/**`)
For each finding include:
- **Severity:** `critical` | `high` | `medium` | `low`
- **Confidence:** `confirmed` | `likely` | `needs-check`
- **Location:** exact `file:line`
- **Evidence & Impact:** what fails and why it matters
- **Concrete Fix:** minimal change suggested
- **Verification:** exact check to prove the fix

## Hard Rules
- Strictly **read-only** on application source; write review reports into `reports/reviews/**` only.
- Never approve changes lacking independent `VerificationResult` evidence on the exact head SHA.
- Explicitly note unverified areas (e.g. live services, host-unavailable tools) rather than assuming safety.
