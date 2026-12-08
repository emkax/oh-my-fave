---
name: testing-risk-verification
description: Design risk-based E2E and contract test suites, reproduce defects with severity/AC refs, and execute independent SHA-bound verification gates. Use for testing role runs.
---

# Testing & Risk-Based Verification

- Map every `AC-###` to reproducible automated assertions in `tests/**` or `reports/**`.
- Execute configured verification profiles against the exact integrated Git SHA via the trusted runner.
- Never edit application source files directly; report defects back to the responsible role (`back-end` or `front-end`).
- Agent prose never substitutes for a passing gate exit code.
