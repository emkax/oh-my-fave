# Release Verification Evidence (`OhMyFAVE` MVP + Post-MVP `H-001`..`H-040`)

## 1. Host & Toolchain Snapshot

- **Product / Binary:** `OhMyFAVE` (`ohmyfave` + `harness` in `crates/harness-cli`)
- **OS:** Windows (`x86_64-pc-windows-gnu`, MSYS2 MinGW64)
- **Rust:** `rustc 1.100.1 (20ddd0171 2026-11-25)` / `cargo 1.100.1`
- **Pinned Pi Coding Agent:** `@earendil-works/pi-coding-agent@0.85.1` (`Node v24.18.1`)
- **Cargo Lockfile:** `Cargo.lock` pinned and verified with `cargo build --workspace --locked`

## 2. Verified Gates & Observed Test Evidence

1. **Formatting & Linting:** `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass with **0 warnings** workspace-wide (`unsafe_code = "deny"`).
2. **Workspace Test Suite (`H-001`..`H-040`):**
   - `harness-core`: 4 passed (lifecycle state machines, invalid ID/path rejection, fail-closed security schemas, 8-role enum & schema validation).
   - `harness-store`: 2 passed (SQLite migrations v1+v2, CAS transitions, cross-project isolation, SHA-256 artifact integrity, multi-tenant hashed bearer tokens, revocation, ACL blocking, concurrent WAL reads).
   - `harness-policy`: 7 passed (8 built-in roles, custom narrowed roles + non-escalation + mandatory pre-enable allow/deny policy tests, unconditional `DeployProduction` block across all 8 roles, approvals, budgets, redactor).
   - `harness-workspace`: 7 passed (disjoint worktrees, lease conflicts, Docker hardening & fail-closed probe, `FsBroker`, `CommandBroker`, macOS Seatbelt SBPL generator + injection rejection, Windows native defense-in-depth reporting `verified = false`).
   - `harness-pi`: 6 passed (live `pi@0.85.1` RPC handshake, live `pi@0.85.1` loading `harness-bridge.ts` inventory check, 6 `fake_pi` failure/protocol scenarios).
   - `harness-mcp`: 4 passed (SSRF blocking, 6 vetted servers, batch/codemode bypass denial, schema drift, read-only design/doc connector redaction, diff preview, digest-bound approval checks).
   - `harness-context`: 4 passed (11 curated skills, skill authoring scaffolding + SHA-256 verification, 64-tool deferred discovery reduction across all 8 roles).
   - `harness-github`: 7 passed (`MockGitHubAdapter`, `GitHubClient` loopback HTTP, `GitHubOutboxPublisher`, constant-time RFC 2104 HMAC-SHA256 webhook verification, replay protection, conflict surfacing).
   - `harness-workflow`: 20 passed (XLSX/DOCX/PDF safe parsing & export round-trips, PM 12 artifacts, DAG validation, BE/FE/QA runners, workflow templates `feature`/`bugfix`/`refactor` + cycle/concurrency/missing-QA rejection, E2E workflows, adversarial security regressions, 64-tool benchmark).
   - `harness-cli`: 7 passed (`lib` unit tests incl. `TestBackend` 4-tab TUI render, `cli_tests.rs` across all subcommands, `tui_tests.rs` verifying `ohmyfave --json version`, `tui --smoke-render`, `roles validate`, `skills scaffold`, and `templates` list/instantiate).

## 3. Explicitly Unverified / Environment-Gated Capabilities

- **Live LLM Provider Prompting:** Not executed (`ANTHROPIC_API_KEY` / `OPENAI_API_KEY` absent). Interactive Pi TTY keyboard loop requires a manual operator terminal.
- **Live GitHub API & External Design/Docs Writes:** Not executed (`GITHUB_TOKEN`, `FIGMA_ACCESS_TOKEN`, `DOCS_WRITE_TOKEN` absent). Loopback HTTP and deterministic mocks were verified locally.
- **Live Container / macOS `sandbox-exec` Execution:** `doctor --json` observed `DockerContainer verified: true` on host; live `docker run` agent execution and live macOS kernel `sandbox-exec` process spawns were not executed on this Windows host.
- **Rust Vulnerability Scanner (`cargo-audit`):** Not pre-installed on host toolchain.
