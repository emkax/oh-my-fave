# OhMyFAVE (`ai-agent-harness`)

A local-first, single-operator software engineering control plane and interactive terminal workspace written in Rust, executing role-scoped coding sessions via the real pinned **Pi Coding Agent** (`@earendil-works/pi-coding-agent@0.85.1`) behind a deny-by-default Rust policy & MCP gateway.

```mermaid
flowchart TD
  CLI["ohmyfave TUI / CLI / Operator"] --> Control["Rust Control Plane (harness-workflow, harness-policy)"]
  Control --> Store["SQLite + Content-Addressed Artifacts + Multi-Tenant ACLs (harness-store)"]
  Control --> Worktree["Git Worktree + Lease Manager + Cross-Platform Guards (harness-workspace)"]
  Control --> MCP["Authenticated MCP & Doc/Design Connectors (harness-mcp, rmcp)"]
  Control --> GH["GitHub Projects v2 Outbox + Signed Webhooks (harness-github)"]
  Control --> Pi["Pi RPC / Interactive Launcher + Thin Bridge (harness-pi + pi-bridge/)"]
```

## Workspace Crates

| Crate | Purpose |
|---|---|
| `harness-core` | IO-free domain models, state machines, 8 roles, traits, JSON schemas (`schemas/*.v1.schema.json`) |
| `harness-store` | SQLite durable state (migrations v1/v2), CAS transitions, SHA-256 artifacts, multi-tenant hashed token ACLs |
| `harness-policy` | Deny-by-default RBAC (8 built-in roles + validated custom roles), no-auto-deploy guard, budgets, redaction |
| `harness-workspace` | Git worktrees, exclusive write-scope leases, Docker/bwrap/macOS SBPL/Windows native wrappers, `FsBroker`, `CommandBroker` |
| `harness-pi` | Pinned Pi `0.85.1` RPC client, role session factory, thin `pi-bridge/src/harness-bridge.ts`, `fake_pi` |
| `harness-mcp` | 6 approved MCP servers (`config/mcp/approved-servers.toml`), SSRF egress validation, session gateway, `DocumentDesignConnector` |
| `harness-context` | 29 curated `SKILL.md` skills (7 universal + 22 role-specific), `scaffold_skill_package` authoring, role context packs, folder navigation (`structure.rs`), 64-tool deferred discovery |
| `harness-github` | GitHub REST/GraphQL client (`reqwest`), Project v2 discovery, durable outbox reconciliation, HMAC-SHA256 webhook processor |
| `harness-workflow` | Intake (incl. XLSX/DOCX/PDF), PM artifacts, DAG approval, BE/FE/QA runners, workflow templates (`feature`, `bugfix`, `refactor`), recovery, reports |
| `harness-cli` | Global **`ohmyfave`** binary (interactive `ratatui` TUI + guarded Pi launcher on TTY) & `harness` CLI parity |

## Quickstart & Running `ohmyfave`

```sh
# 1. Verify or install pinned Pi 0.85.1 (Unix/macOS or Windows PowerShell)
./scripts/setup-pi.sh        # or .\scripts\setup-pi.ps1

# 2. Install `ohmyfave` and `harness` globally onto Cargo PATH
cargo install --path crates/harness-cli --locked --force

# 3. Launch OhMyFAVE like opencode inside any workspace folder (on an interactive TTY):
ohmyfave
```

Inside the **OhMyFAVE** TUI (`1`–`6` or `Tab` between **Agent Launcher**, **Live DAG & Tickets**, **Approvals & QA**, **Doctor & Audit**, **Context & Tools**, and **God Mode & QA**):
- `j` / `k` or arrow keys pick among the 8 roles (`project-manager`, `back-end`, `front-end`, `testing`, `god-mode`, `reviewer`, `security`, `devops`).
- `Enter` opens interactive **Pi `0.85.1`** with the **OhMyFAVE** symbol, selected role, tool preview status, and a quick guide to sending messages and choosing a model. Use `/quit` to return to the launcher.
- `/` opens the Slash Command Palette, `w` cycles focused workers cleanly without losing focus during concurrent streaming, `x` expands/collapses redacted tool outputs, and `c` cycles cancel targets.
- Runtime mode & rollback: `--runtime-mode specialized` (default) or `--runtime-mode legacy-rpc` (also via `OHMYFAVE_RUNTIME_MODE`) preserves every RBAC, gateway, `user_bash`, and secret-redaction invariant.
- Interactive Pi starts with `--no-builtin-tools --no-extensions --no-skills --no-approve --offline` and uses a per-session localhost gateway.
- See [Runtime Audit](docs/runtime/runtime-audit.md), [Pi Specialization ADR](docs/adr/0004-pi-runtime-specialization.md), [B0/B1 Benchmark Report](docs/runtime/benchmark-report.md), and [Operator Guide](docs/runtime/operator-guide.md).

## Native Bundled Engineering Workflows

OhMyFAVE ships 15 versioned engineering workflows directly inside both the customized **Pi `0.85.1`** slash runtime (`pi-bridge/src/harness-bridge.ts`) and the Rust TUI/CLI through the single authoritative Rust `NativeWorkflowEngine`:

- **P0 Core Delivery (`WF-01`..`WF-08`):** `/onboard`, `/plan`, `/feature`, `/implement`, `/debug` (`/fix`), `/test`, `/review`, `/review-loop`
- **P1 Engineering & Operations (`WF-09`..`WF-15`):** `/optimize`, `/refactor`, `/audit`, `/design`, `/sync-project`, `/release` (`/ship`), `/document`
- **Controls & Rollback:** `/workflows`, `/workflow-status`, `/workflow-resume`, `/workflow-cancel`; opt out cleanly via `--workflows-mode disabled` (`OHMYFAVE_WORKFLOWS_MODE=disabled`).
- **CLI Parity:**
  ```sh
  ohmyfave workflows list
  ohmyfave workflows inspect plan
  ohmyfave workflows run /onboard --role god-mode --dir .
  ohmyfave workflows status
  ohmyfave workflows approve <run-id> --dir .
  ohmyfave workflows resume <run-id> --dir .
  ohmyfave workflows cancel <run-id> --dir .
  ```
- See [Workflow Catalog](docs/workflows/catalog.md), [Workflow Operator Guide](docs/workflows/operator-guide.md), [Workflow Benchmark Report](docs/workflows/benchmark-report.md), and [Workflow Audit](docs/workflows/workflow-audit.md).

## CLI Subcommands & Templates

```sh
# Host & readiness checks
ohmyfave --json doctor
# Interactive TUI, direct backend launch, & native Rust agent
ohmyfave
ohmyfave tui --smoke-render
ohmyfave --agent-backend native tui --smoke-render
ohmyfave launch --role back-end --backend native --dir .
ohmyfave-agent --role back-end --cwd .

# Workspace intake, PM planning, templates, and approvals
ohmyfave --json init --dir ./demo-ws
ohmyfave --json plan --dir ./demo-ws --plan-id plan-demo --offline-mock
ohmyfave templates list
ohmyfave templates instantiate feature --title "Payments v1" --plan-id plan-pay --dir ./demo-ws
ohmyfave plan approve plan-demo --revision 1 --digest <SHA256> --confirm-operator

# Roles, custom role validation, skills authoring, MCP, GitHub, and reports
ohmyfave roles list
ohmyfave roles validate ./my-custom-role.toml
ohmyfave skills scaffold custom-lint --role back-end --out ./skills
ohmyfave --json github sync plan-demo --dry-run
ohmyfave --json run --role back-end --plan plan-demo --offline-demo --dir ./demo-ws
ohmyfave report <RUN_ID> --format md
```

## Verification & Readiness Matrix

| Capability | Status in Current Release | Notes |
|---|---|---|
| Rust control plane, SQLite v2 migrations, multi-tenant ACLs, Git worktrees, policy & brokers | Verified locally | Tested across all 10 workspace crates (`cargo test --workspace`) |
| **OhMyFAVE** `ratatui` TUI (`TestBackend`, `--smoke-render`, CLI & binary build) | Verified locally | TTY interactive keyboard loop requires an interactive operator terminal |
| Live Pi `0.85.1` RPC handshake & thin TS bridge inventory | Verified live | `rpc_adapter.rs` and `role_session_factory.rs` execute real `pi@0.85.1` |
| XLSX / DOCX / PDF document intake & XLSX / DOCX export | Verified locally | Macro/XXE/JS/OpenAction payloads fail closed (`documents_tests.rs`) |
| GitHub REST/GraphQL, outbox sync, HMAC-SHA256 webhooks & doc/design connectors | Verified via mock & loopback HTTP | Real `reqwest` tested against `TcpListener`; webhooks & connectors verified with mocks |
| Workflow templates (`feature`, `bugfix`, `refactor`) & 64-tool deferred discovery | Verified locally | `>= 40%` token reduction verified across all 8 roles |
| Native Rust agent (`ohmyfave-agent`) & CLI/TUI/workflow/role/skill integration | Verified on Windows & Linux | Supports `--role`, `.ohmyfave/roles` / `config/roles`, repo `skills/`, and `/workflows` bridge; see [`crates/harness-agent/README.md`](crates/harness-agent/README.md) |
| Native agent subagents (`task`), `apply_patch`, `web_fetch`, background jobs | Verified on Linux (scripted model) | Subagents never exceed the caller's mode or role; `web_fetch` reaches public hosts only; live-model and Windows job cleanup unverified ([ADR-0009](docs/adr/0009-native-agent-subagents-and-tools.md)) |
| Web & Electron Desktop GUI (`gui/`) | Verified locally | Loopback Bearer + CSP + sandboxed Electron (`desktop/main.ts`, `e2e/smoke.mjs`); FAVE design, Skills matrix and 3D Agent Map ([ADR-0008](docs/adr/0008-gui-fave-design-status-and-agent-map.md)) |
| Live LLM model prompting & live GitHub writes | Unverified (credential-gated) | Requires `ANTHROPIC_API_KEY`/`OPENAI_API_KEY` or `GITHUB_TOKEN` + explicit approval |
| Live `docker run` workload / macOS `sandbox-exec` spawn / `cargo-audit` | Unverified on this host | `DockerContainer` ready via `doctor`; macOS SBPL tested as profile generator on Windows |

## Dual Agent Backends, Desktop GUI, & Low-TBW Development

- **Agent Backends (`native` vs `pi`):** Defaults to the standalone Rust agent runtime (`--agent-backend native` / `ohmyfave-agent`, [ADR-0006](docs/adr/0006-native-rust-agent.md)), with guarded upstream Pi `0.85.1` available via `--agent-backend pi` or `OHMYFAVE_AGENT_BACKEND=pi`. Toggle at runtime inside the TUI with `b`, pass `ohmyfave launch --role <role> --backend native|pi`, or switch in GUI Settings (`Ctrl+,`).
- **Desktop & Web GUI (`gui/`):** Implemented per [ADR-0005](docs/adr/0005-desktop-gui.md), styled after the FAVE Solution brand with a Skills view and a 3D Agent Map per [ADR-0008](docs/adr/0008-gui-fave-design-status-and-agent-map.md), with strict loopback binding, per-session Bearer tokens, zero `unsafe-inline` scripts, and a sandboxed Electron shell (`gui/desktop/main.ts`, `gui/desktop/preload.ts`). From `gui/`, run `npm run check`, `npm run e2e`, `npm run start`, or `npm run electron`.
- **Windows & Linux Parity:** Both OS targets are supported first-class without removing POSIX isolation or shell behavior (`.\scripts\setup-pi.ps1` and `./scripts/setup-pi.sh`).
- **Low-TBW / Low-Disk Builds:** On Windows PowerShell, source `. .\scripts\low-disk-cargo-env.ps1` (`CARGO_INCREMENTAL=0`, debuginfo `0`) before building or testing `-p harness-agent` / `-p harness-cli`; on Linux tmpfs setups, source `./scripts/ram-cargo-env.sh`.

> **Important:** Mock adapters, `WindowsNativeHardened` (`verified: false`), and `TestFixtureOnly` boundaries are **not** production kernel isolation or live service verification. See [`docs/release-evidence.md`](docs/release-evidence.md), [`docs/setup.md`](docs/setup.md), [`docs/policies.md`](docs/policies.md), [`docs/recovery.md`](docs/recovery.md), [`docs/threat-model.md`](docs/threat-model.md), and [`docs/benchmark-report.md`](docs/benchmark-report.md).
