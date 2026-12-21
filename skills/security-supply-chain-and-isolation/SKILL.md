---
name: security-supply-chain-and-isolation
description: Verify sandbox/container/worktree isolation, prompt-injection containment, credential scoping, and unapproved script rejection.
---

# Security: Supply Chain & Isolation

Verify that compromised dependencies, malicious skills/extensions, or prompt injections cannot escape the workspace or access host credentials.

## Isolation Verification
- **Worktree & sandbox boundaries:** confirm runs use isolated per-ticket Git worktrees (never primary checkout), restricted mounts, clean env, no host home, no SSH agent, no Docker socket, and no cloud metadata access.
- **Fail-closed fallback:** when verified OS/container isolation is unavailable (e.g. Docker daemon stopped), effectful execution must block cleanly — never silently downgrade to unsandboxed execution.
- **Credential separation:** verify upstream provider tokens and GitHub tokens stay in the Rust broker and never leak into target subprocess environments or model context.

## Supply Chain & Prompt-Injection Hygiene
- **Pinned artifacts:** verify `Cargo.lock`, `package-lock.json`, and upstream runtime versions (e.g. Pi `0.85.1`) are pinned; reject dynamic auto-installs.
- **Skill & MCP package safety:** confirm SHA-256 manifest pinning, rejection of executable scripts inside `skills/`, rejection of symlinks, and strict schema-hash verification on MCP tools.
- **Untrusted data framing:** verify `to-create/` briefs, example CSVs, PDFs/DOCX/XLSX, and MCP responses remain framed as untrusted data and cannot mint approvals, alter policies, or trigger hidden writes.
- **External mutations:** verify zero unapproved force-push, auto-merge, remote deletion, or production deploy paths exist.

## Reporting
- Record actual host environment, verified controls, confirmed findings, and unverified limitations honestly under `reports/security/**`.
