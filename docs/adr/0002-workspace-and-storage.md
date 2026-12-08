# ADR-0002: Cargo Workspace Architecture and Storage Selection

- **Status:** Accepted
- **Date:** 2026-12-08
- **Task:** H-002 (Cargo Workspace and CI)
- **Requirements:** R-01, R-13, R-15

## Context

The harness requires a single-operator, local-first Rust control plane with clear separation between pure domain contracts (`harness-core`) and side-effectful adapters (SQLite storage, Pi RPC subprocesses, Git worktrees/isolation, MCP gateway, GitHub client, CLI).

## Decisions

1. **Cargo Workspace Structure (`crates/*`):**
   - `harness-core`: pure domain types, IDs, lifecycle state machines, capability/policy data models, schema validation (`jsonschema` with `default-features = false`), and async boundary traits. Zero IO, HTTP, SQLite, Pi, or CLI dependencies.
   - `harness-store`: SQLite durable store via `rusqlite` (`features = ["bundled"]`), explicit SQL migrations, project partitioning, revision CAS, and content-addressed local artifact registry.
   - `harness-policy`: deny-by-default capability intersection, role TOML profiles, approval digest/nonce verification, budget tracking, and secret redaction.
   - `harness-workspace`: Git worktree/branch lifecycle, exclusive scope leases, canonical path/symlink/hardlink confinement, fail-closed OS/container isolation probes, and scoped filesystem + trusted-argv command broker.
   - `harness-pi`: pinned Pi `0.85.1` RPC supervisor (`--mode rpc`), strict LF JSONL framing, request/response correlation, `agent_settled` tracking, and role session factory.
   - `harness-mcp`: pinned `rmcp` client/registry abstractions, schema-hash drift detection, and authenticated per-session policy gateway.
   - `harness-context`: `SKILL.md` + sidecar manifest parser, progressive skill loading, context pack builder, and deferred tool-discovery optimization.
   - `harness-github`: `reqwest` (`rustls-tls`) REST/GraphQL client for GitHub Issues & Projects v2, dynamic field discovery, dry-run preview, and durable outbox reconciliation.
   - `harness-workflow`: `to-create/` intake, PM artifact generation, ticket DAG validation, specialist runners, independent SHA verification gate, safe integration, God Mode scheduler, crash recovery, and traceability reports.
   - `harness-cli`: `clap` CLI binary (`harness`) with interactive role selection, approvals, `doctor`, and machine-readable JSON output.

2. **SQLite Driver (`rusqlite` with `bundled` over `sqlx`):**
   - `rusqlite` with `bundled` compiles SQLite statically into the binary, avoiding external `sqlite3.dll`/system library drift across Windows GNU and Linux environments while supporting WAL mode, `PRAGMA foreign_keys = ON`, and deterministic synchronous transactions wrapped cleanly in `tokio::task::spawn_blocking`.

3. **JSON Schema Validation (`jsonschema` with `default-features = false`):**
   - Disabling default features removes `reqwest` from `harness-core`, keeping the core crate strictly offline and IO-free.

4. **HTTP & MCP SDK (`reqwest` with `rustls-tls` + official `rmcp`):**
   - `rustls-tls` avoids OpenSSL system dependencies across Windows GNU and Linux containers.

## Consequences

- Clean acyclic dependency graph prevents domain logic from coupling to storage, HTTP, or Pi transport details.
- `Cargo.lock` and `rust-toolchain.toml` ensure reproducible `--locked` builds.
