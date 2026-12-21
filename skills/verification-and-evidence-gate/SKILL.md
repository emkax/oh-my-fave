---
name: verification-and-evidence-gate
description: Require real executed checks (fmt, lint, build, tests, negative cases) before claiming done; label mock vs loopback vs live evidence.
---

# Verification & Evidence Gate

A plausible answer or successful compile is **not** completed work. Every claim of "done" or "fixed" must be backed by real command output executed after the final edit.

## Required Verification Ladder
1. **Format check:** e.g. `cargo fmt -p <crate> -- --check` (or Prettier/ESLint check).
2. **Static analysis / lint:** e.g. `cargo clippy -p <crate> --all-targets --offline -- -D warnings`, `tsc --noEmit`.
3. **Focused unit & negative tests:** Run the new/modified tests including error, boundary, and authorization-denial cases.
4. **Affected integration / build checks:** Run the crate/package suite and build command (`--offline` / `--locked` when applicable).
5. **Folder structure check (when directories changed):** `ohmyfave structure audit --dir <root> [--role <role>]`.

## Truthful Evidence Labeling
Always separate these four tiers — never collapse them into a single "verified":
- **Mock / unit:** in-memory doubles, scripted providers, `TestBackend`.
- **Loopback / local contract:** real HTTP/RPC/SQLite/Git subprocesses on localhost fixtures.
- **Live runtime handshake:** real pinned external binary (e.g. Pi `0.85.1`) without secret billing calls.
- **Live external service:** real provider API / GitHub / Docker / production (only when credentials & approval exist).

## Fail-Closed Reporting
- Missing tooling (e.g. `cargo-audit`, Docker daemon, `tsc`), missing credentials, or skipped tests must be stated explicitly as **unverified / blocked** — never "passed" or silently omitted.
- When a command fails, inspect the error, fix the root cause (all reported errors before re-running), and re-execute the gate.
- Cite exact commands, exit codes, and notable counts in your final handoff.
