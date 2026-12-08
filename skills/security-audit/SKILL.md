---
name: security-audit
description: Perform SAST, dependency lockfile, threat-model, and secret-redaction audits using approved security-gate profiles. Use for security role runs.
---

# Security Audit & Threat Verification

- Verify path confinement, input validation, fail-closed policy checks, and secret redaction.
- Execute `security-gate` command profiles only with explicit approval where required.
- Emit structured security reports under `reports/security/**` and defects for critical issues.
