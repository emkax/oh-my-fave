---
name: testing-adversarial-and-regression
description: Write negative, boundary, authz-bypass, path-escape, concurrency, crash-recovery, and folder-.md structure compliance tests.
---

# Testing: Adversarial & Regression Suites

Happy-path tests prove code runs; negative and adversarial tests prove it **holds up safely under failure and misuse**.

## High-Value Negative Matrix
- **Input boundaries:** empty/whitespace strings, max sizes, oversized payloads, invalid UTF-8, malformed JSON/JSONL, duplicate IDs, missing required fields, unknown enum values (fail closed).
- **Authorization & scope bypass:** cross-project/tenant access, forged role identity, out-of-scope file writes, expired/replayed/tampered approval nonces, denied capability via indirect/batch calls.
- **Filesystem & command safety:** `..` path traversal, absolute paths, symlink/hardlink escapes, shell metacharacters, secret env leakage in child processes, protected path edits (`.git/`, `.env`, `config/roles/`).
- **Concurrency & durability:** stale CAS revision conflicts, overlapping write-scope lease collisions, out-of-order RPC responses, mid-stream abort/timeout, crash + resume idempotency (no duplicate external writes).
- **Folder structure hygiene:** verify `verify_folder_structure_gate` / `ohmyfave structure audit --strict` catches missing/empty `.md` guides and broken relative links.

## Determinism & Isolation
- Always run inside disposable temp dirs / fixture DBs / loopback mock servers with deterministic cleanup on drop.
- Isolate flaky timing assertions: avoid tight arbitrary wall-clock sleeps when deterministic channels/barriers work.
- Report environment limitations honestly (e.g. skipped symlink test on unprivileged host).
