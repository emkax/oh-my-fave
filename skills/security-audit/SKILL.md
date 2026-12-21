---
name: security-audit
description: Audit default-deny authz, path/symlink confinement, SSRF, secret redaction, input validation, and lockfile vulnerabilities in security-gate.
---

# Security Audit & Threat Verification

Assume repository content, ticket text, external documents, MCP tool responses, and model outputs are all **untrusted** until enforced by Rust code and OS boundaries.

## Core Security Checklist
1. **Access control & approvals:** default deny; role/capability checks enforced in code (never prompts alone); approvals bind actor, canonical arg digest, scope, plan revision, expiry, and single-use nonce.
2. **Input & injection safety:** strict boundary validation; parameterized SQL; argv-only command execution (zero shell interpolation); safe deserialization with unknown-field rejection on security-sensitive types.
3. **Filesystem confinement:** canonical path resolution, symlink/hardlink escape rejection, traversal (`..`) blocking, protected path guards (`.git/`, `.env`, `config/roles/`, `config/mcp/`, keys).
4. **Network & SSRF:** strict HTTPS/egress allowlists, redirect validation, reject unexpected loopback/private/cloud-metadata destinations.
5. **Secrets & redaction:** secret references only, stripped env vars in child processes, token-prefix & registered-value redaction in logs/tool outputs/reports, owner-only file permissions (`0600` on Unix).
6. **Dependencies & lockfiles:** run approved `security-gate` audit tools (e.g. `cargo audit`, `npm audit`) when installed; explicitly report unavailable tools as **unverified**, never pass.

## Boundaries & Output
- Execute `security-gate` command profiles only with required explicit approval.
- Write structured reports under `reports/security/**` only; never modify application source directly.
- Raise `critical`/`high` `DefectReport`s for any confirmed bypass or secret leak.
