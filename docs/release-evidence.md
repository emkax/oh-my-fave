# Release Verification Evidence (`H-031`)

## 1. Host & Toolchain Snapshot

- **OS:** Windows (`x86_64-pc-windows-gnu`, MSYS2 MinGW64)
- **Rust:** `rustc 1.100.1 (20ddd0171 2026-11-25)` / `cargo 1.100.1`
- **Pinned Pi Coding Agent:** `@earendil-works/pi-coding-agent@0.85.1` (`Node v24.18.1`)
- **Cargo Lockfile:** `Cargo.lock` pinned and verified with `cargo build --workspace --locked`

## 2. Verified Gates & Observed Test Evidence

1. **Formatting & Linting:** `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass with **0 warnings** workspace-wide.
2. **Workspace Test Suite (`53 passed; 0 failed`):**
   - `harness-core`: 4 passed (lifecycle state machines, invalid ID/path rejection, fail-closed security schemas, v1 contract schema validation).
   - `harness-store`: 1 passed (SQLite migrations, CAS transitions, cross-project isolation, SHA-256 artifact integrity).
   - `harness-policy`: 5 passed (5-role profiles, deny precedence, single-use/bound approvals, budget caps, unknown cost, redactor + audit correlation).
   - `harness-workspace`: 5 passed (disjoint worktrees, lease conflicts, primary checkout untouched, fail-closed Docker probe, `FsBroker` escape denial, `CommandBroker` argv/env/timeout enforcement, `fixtures/demo-app` offline `node --test`).
   - `harness-pi`: 6 passed — **includes live `pi@0.85.1` RPC handshake (`rpc_adapter.rs`) and live `pi@0.85.1` loading `pi-bridge/src/harness-bridge.ts` with exact active-tool inventory check (`role_session_factory.rs`)**, plus 6 `fake_pi` failure/protocol scenarios.
   - `harness-mcp`: 3 passed (SSRF egress blocking, role-filtered tools, batch/codemode bypass denial, schema drift blocking, secret scrubbing, mock drift/oversize).
   - `harness-context`: 3 passed (8 starter skills, hash tamper & malicious script blocking, 64-tool deferred discovery reduction).
   - `harness-github`: 6 passed (`MockGitHubAdapter` + `GitHubClient` + loopback `TcpListener` real `reqwest 0.12.28` HTTP + `GitHubOutboxPublisher` idempotency, timeout-after-create recovery, human-edit & duplicate-marker pauses, rate-limit backoff).
   - `harness-workflow`: 18 passed (intake framing, 12 PM artifacts & bounded repair, DAG/plan approval & invalidation, BE & FE specialists + verified screenshot hashes, `TrustedVerificationRunner` + injected defect + SHA invalidation, staging integration + merge conflict block + approved mock draft PR, parallel disjoint DAG scheduler & bounded God Mode, repair cap = 2 & crash reconciliation, redacted traceability reports, **2 full offline E2E suites**, adversarial security regressions, and 64-tool benchmark).
   - `harness-cli`: 2 passed (CLI parsing + compiled binary end-to-end tests across `doctor --json`, `roles`, `mcp`, `skills`, `init`, `plan`, `approve` denial/success, `github sync --dry-run`, `run`, `runs cancel`, `report`).
3. **Optimization Benchmark (`docs/benchmark-report.md`):**
   - **87.62%** median schema token reduction across the 64-tool baseline (`chars_div_4` estimator; `>= 40%` target exceeded for all 5 roles).

## 3. Explicitly Unverified / Environment-Gated Capabilities

- **Live LLM Provider Prompting:** Not executed; `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` are absent. Specialist workflows and E2E suites use deterministic fixture executors while the Pi `0.85.1` JSON-RPC boundary and TS extension loading were verified live.
- **Live GitHub API Writes:** Not executed; `GITHUB_TOKEN` and a disposable live repository/Project v2 are absent. Real `reqwest` transport was verified locally against a loopback HTTP server; outbox workflows were verified against stateful HTTP mocks.
- **Container / OS Sandbox Execution (`Docker` / `bwrap`):** `harness doctor --json` observed `IsolationKind::DockerContainer (verified: true)` and `DockerIsolationBackend::build_command_args` enforces hardened flags (`--cap-drop=ALL`, `--security-opt=no-new-privileges`, `--read-only`, `--network=none`), while live `docker run` agent execution remains unverified in tests (`TestFixtureOnly` used for CI).
- **Rust Vulnerability Scanner (`cargo-audit`):** Not pre-installed on host toolchain.
