# Software House Harness (`ai-agent-harness`)

A local-first, single-operator software engineering control plane written in Rust, executing role-scoped coding sessions via the real pinned **Pi Coding Agent** (`@earendil-works/pi-coding-agent@0.85.1`) over JSON-RPC.

```mermaid
flowchart TD
  CLI["harness CLI / Operator"] --> Control["Rust Control Plane (harness-workflow, harness-policy)"]
  Control --> Store["SQLite + Content-Addressed Artifacts (harness-store)"]
  Control --> Worktree["Git Worktree + Lease Manager (harness-workspace)"]
  Control --> MCP["Authenticated MCP Gateway (harness-mcp, rmcp)"]
  Control --> GH["GitHub Projects v2 Outbox Client (harness-github)"]
  Control --> Pi["Pi RPC Adapter + Thin Bridge (harness-pi + pi-bridge/)"]
```

## Workspace Crates

| Crate | Purpose |
|---|---|
| `harness-core` | IO-free domain models, state machines, traits, JSON schemas (`schemas/*.v1.schema.json`) |
| `harness-store` | SQLite durable state (`rusqlite` bundled), CAS transitions, SHA-256 content-addressed artifacts |
| `harness-policy` | Deny-by-default RBAC (`config/roles/*.toml`), budgets (`CostEstimate::Unknown`), redaction, audit |
| `harness-workspace` | Git worktrees, exclusive write-scope leases, fail-closed isolation probe, `FsBroker`, `CommandBroker` |
| `harness-pi` | Pinned Pi `0.85.1` RPC client, role session factory, thin `pi-bridge/src/harness-bridge.ts`, `fake_pi` |
| `harness-mcp` | Approved MCP server registry (`config/mcp/approved-servers.toml`), SSRF egress validation, session gateway |
| `harness-context` | Vetted `SKILL.md` registry, role context packs, 64-tool baseline & deferred discovery optimization |
| `harness-github` | GitHub REST/GraphQL client (`reqwest`), dynamic Project v2 discovery, dry-run & outbox reconciliation |
| `harness-workflow` | Intake, PM artifacts, DAG approval, BE/FE/QA runners, staging integration, God Mode, recovery, reports |
| `harness-cli` | Operator `harness` CLI supporting all workflow commands, interactive TTY selection, and `--json` |

## Quickstart

```sh
# 1. Verify or install pinned Pi 0.85.1 (Unix/macOS or Windows PowerShell)
./scripts/setup-pi.sh        # or .\scripts\setup-pi.ps1

# 2. Build and run full test suite (no credentials required for default offline CI)
cargo build --workspace --locked
cargo test --workspace
```

## Offline Demo Walkthrough

```sh
# Check host readiness (Git, pinned Pi, Docker/bwrap isolation, credential booleans)
cargo run -p harness-cli -- --json doctor

# Initialize workspace and run offline PM planning
cargo run -p harness-cli -- --json init --dir ./demo-ws
cargo run -p harness-cli -- --json plan --dir ./demo-ws --plan-id plan-demo --offline-mock

# Review and explicitly approve immutable plan (use digest printed above)
cargo run -p harness-cli -- plan review plan-demo
cargo run -p harness-cli -- plan approve plan-demo --revision 1 --digest <SHA256> --confirm-operator

# Dry-run GitHub sync (zero mutations) & inspect roles/MCP/skills
cargo run -p harness-cli -- --json github sync plan-demo --dry-run
cargo run -p harness-cli -- roles list
cargo run -p harness-cli -- mcp list --role back-end
cargo run -p harness-cli -- skills list --skills-dir ./skills

# Run standalone role session in offline-demo mode and generate redacted report
cargo run -p harness-cli -- --json run --role back-end --plan plan-demo --offline-demo --dir ./demo-ws
cargo run -p harness-cli -- report <RUN_ID> --format md
```

## Verification & Readiness Matrix

| Capability | Status in Current Release | Notes |
|---|---|---|
| Rust control plane, SQLite state, Git worktrees, policy & brokers | Verified locally | Tested across workspace crates with positive & adversarial tests |
| Live Pi `0.85.1` RPC handshake & thin TS bridge inventory | Verified live | `rpc_adapter.rs` and `role_session_factory.rs` execute real `pi@0.85.1` |
| GitHub REST/GraphQL client, dynamic discovery & outbox reconciliation | Verified via mock & loopback HTTP | Real HTTP via `reqwest` tested locally against `TcpListener` |
| End-to-end brief -> PM -> GitHub -> BE/FE -> QA defect -> draft PR | Verified offline | Deterministic fixture executors (`e2e_workflow.rs`); **not live LLM** |
| Live LLM model prompting | Unverified (credential-gated) | Requires `ANTHROPIC_API_KEY` or `OPENAI_API_KEY` |
| Live GitHub Issues / Projects v2 API mutations | Unverified (credential-gated) | Requires `GITHUB_TOKEN` + disposable project + explicit operator approval |
| Production container/OS sandbox isolation | Probe + hardened args verified | `IsolationProbe` (`DockerContainer` ready via `doctor`); live `docker run` agent execution not tested |
| `cargo-audit` vulnerability scan | Not run locally | `cargo-audit` not installed in host toolchain; `Cargo.lock` pinned |

> **Important:** Mock adapters and `TestFixtureOnly` test boundaries are **not** production isolation or live service verification. See [`docs/release-evidence.md`](docs/release-evidence.md), [`docs/setup.md`](docs/setup.md), [`docs/policies.md`](docs/policies.md), [`docs/recovery.md`](docs/recovery.md), [`docs/threat-model.md`](docs/threat-model.md), and [`docs/benchmark-report.md`](docs/benchmark-report.md).
