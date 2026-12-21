# Runtime Audit & B0 Baseline (`RT-001` / `RT-002`)

- **Date:** 2026-12-11
- **Baseline Git Commit:** `b02dcf2` (`feat(pi): brand the interactive OhMyFAVE terminal`)
- **Pinned Pi Runtime:** `@earendil-works/pi-coding-agent@0.85.1` (Node `v24.18.1`, Windows `x86_64-pc-windows-gnu`, Rust `1.100.1`)
- **Customization Decision:** **Level A** (`pi --mode rpc` + enriched `pi-bridge/src/harness-bridge.ts`, no upstream fork — see [`docs/adr/0004-pi-runtime-specialization.md`](../adr/0004-pi-runtime-specialization.md))

---

## 1. Repository & Upstream Symbol Inventory

| Component | Key Files & Symbols Observed | Current Role in Control Plane |
|---|---|---|
| `harness-core` | `domain.rs`, `ids.rs`, `role.rs` (`Role` 8 variants, `Capability`), `traits.rs`, `schema.rs` | IO-free domain structs, ticket state machine, JSON Schema v1 validators |
| `harness-store` | `sqlite.rs` (`SqliteStore`, migrations v1+v2), `artifacts.rs`, `tenant.rs` | Durable SQLite state, CAS updates, SHA-256 artifacts, multi-tenant ACLs |
| `harness-policy` | `profiles.rs` (`RoleProfile`), `engine.rs` (`DefaultPolicyEngine`), `budget.rs`, `redact.rs`, `audit.rs`, `custom.rs` | RBAC, no-auto-deploy guard, single-use approvals, redaction, custom roles |
| `harness-workspace` | `worktree.rs`, `broker.rs` (`FsBroker`, `CommandBroker`), `isolation.rs` (`IsolationProbe`), `platform_isolation.rs` | Git worktrees, exclusive leases, confinement, Docker/bwrap/SBPL/Windows |
| `harness-mcp` | `registry.rs` (`McpRegistry`, 6 vetted servers), `gateway.rs` (`McpGateway`), `connectors.rs`, `mock.rs` | Session tokens, schema-hash pinning, batch check, SSRF guard |
| `harness-context` | `skills.rs` (`SkillRegistry`, 29 curated skills), `pack.rs` (`ContextPackBuilder`), `structure.rs` (`FolderStructureIndex`), `optimization.rs` (64-tool catalog), `authoring.rs` | Skill loading, scoped context pack, folder `.md` nav, offline 64-tool reduction (`build_role_loadout`) |
| `harness-github` | `client.rs`, `sync.rs` (`GitHubOutboxPublisher`), `webhooks.rs`, `mock.rs` | REST/GraphQL client, Project v2 discovery, outbox sync, HMAC-SHA256 webhooks |
| `harness-pi` | `rpc.rs` (`PiRpcClient`, `PiLaunchConfig`), `factory.rs` (`RoleSessionFactory`, `GatewayHttpServer`) | Spawns isolated `pi@0.85.1`, startup `/tools` + `/inventory` + `/invoke` HTTP bridge |
| `harness-workflow` | `intake.rs`, `documents.rs`, `pm.rs`, `plan.rs`, `specialists.rs`, `verification.rs`, `integration.rs`, `scheduler.rs`, `god_mode.rs`, `recovery.rs`, `report.rs`, `templates.rs` | PM brief/OOXML intake, plan DAG, BE/FE/QA runners, staging integration, God Mode, repair loop (`2`) |
| `harness-cli` | `cli.rs` (`main_entry`), `tui.rs` (`TuiState`, 4-tab `ratatui` UI, `TestBackend`), `main.rs`, `bin/ohmyfave.rs` | `ohmyfave` & `harness` binaries, bare-TTY launcher, `--smoke-render`, CLI subcommands |
| `pi-bridge/` | `src/harness-bridge.ts`, `tests/branding.test.mjs` | Startup-only tool registration + `tool_call` check + interactive `showOhMyFaveHeader` |
| Pinned `pi@0.85.1` | `dist/core/extensions/{types.d.ts,runner.js}`, `dist/core/agent-session.js`, `dist/modes/rpc/rpc-types.d.ts` | Supports `before_agent_start`, `context`, `tool_call`, `tool_result`, `user_bash`, `session_before_compact`, `pi.setActiveTools()`, `steer`, `follow_up`, `compact`, `extension_ui_request`, `pi.registerProvider()` |

---

## 2. Captured B0 Baseline Metrics

- **Benchmark Fixture (`cargo test -p harness-workflow --test benchmark_loadout -- --nocapture`):**
  - `project-manager`: 64 -> 8 direct (12 deferred), 7018 -> 870 est. tokens (`87.60%` reduction)
  - `back-end`: 64 -> 8 direct (14 deferred), 7018 -> 869 est. tokens (`87.62%` reduction)
  - `front-end`: 64 -> 8 direct (17 deferred), 7018 -> 876 est. tokens (`87.52%` reduction)
  - `testing`: 64 -> 8 direct (12 deferred), 7018 -> 868 est. tokens (`87.63%` reduction)
  - `god-mode`: 64 -> 8 direct (7 deferred), 7018 -> 872 est. tokens (`87.57%` reduction)
  - `reviewer`: 64 -> 6 direct (3 deferred), 7018 -> 653 est. tokens (`90.70%` reduction)
  - `security`: 64 -> 8 direct (3 deferred), 7018 -> 869 est. tokens (`87.62%` reduction)
  - `devops`: 64 -> 7 direct (3 deferred), 7018 -> 761 est. tokens (`89.16%` reduction)
  - Median reduction: **`87.62%`**, uncached median: **`9556 µs`**, cached median: **`614 µs`**
- **Host Readiness (`ohmyfave --json doctor`):** `git 2.48.1.windows.1` (ok), `pi 0.85.1` (matches pinned), `DockerContainer` (`verified: true`), `8` roles, `11` skills, `6` MCP servers, `github_token: false`, `llm_api_key: false` (`offline-mock-only`).
- **TUI Smoke (`ohmyfave tui --smoke-render`) & Bridge (`node --test pi-bridge/tests/branding.test.mjs`):** 4-tab layout renders cleanly (`exit 0`); bridge branding test passes (`1 passed`).
- **Live Pi Spike (`cargo test -p harness-pi --test runtime_spike --locked -- --nocapture`):** Real `pi@0.85.1 --mode rpc` with `fake-provider-ext.ts` + `harness-bridge.ts` passed in `1.88s`, firing `before_agent_start`, `context`, `streamSimple`, `tool_call`, `extension_ui_request`/`response`, and `agent_settled` (`SHUTDOWN_CODE=Some(0)`).
- **Unavailable B0 metrics:** Live provider latency, billed tokens, and live cost remain unavailable because no LLM API keys are configured locally.

---

## 3. RT-Series Gap Analysis Matrix

| ID | Required Behavior | Existing Implementation | Verified Gap | Extension / SDK / Rust Approach | Primary Test | Affected Files | Status |
|---|---|---|---|---|---|---|---|
| RT-001 | Repo/Pi audit & B0 baseline | Phase 1 H-001..H-040 docs | No RT-series gap matrix or B0 trace with `fake-provider` | Audit repo + Pi `0.85.1` `.d.ts`/JS + record B0 | `benchmark_loadout.rs`, `runtime_spike.rs` | `docs/runtime/runtime-audit.md` | verified-changed |
| RT-002 | Level A/B/C spike & ADR | ADR-0001 covered startup only | Unverified `context`, `setActiveTools`, `ui.confirm` RPC concurrency | Test-only `pi.registerProvider` fixture + Level A ADR | `runtime_spike.rs` | `docs/adr/0004-pi-runtime-specialization.md`, `fixtures/pi-protocol/fake-provider-ext.ts` | verified-changed |
| RT-003 | Versioned event/command protocol | `PiRpcClient` (`PiStreamEvent`, `abort`, `prompt_and_settle`) | Missing normalized `RuntimeEventEnvelope`, `steer`, `follow_up`, `compact`, UI enums | Add `protocol.rs` normalizer + full RPC commands/events | `runtime_adapter_tests.rs` | `crates/harness-pi/src/{protocol,rpc,lib}.rs` | needs change |
| RT-004 | Curated session + trusted metadata | `RoleSessionFactory`, `GatewayHttpServer` (`/tools`, `/invoke`, `/inventory`) | Missing `RuntimeSessionMetadata`, `user_bash` block, `tool_result` redaction/cap, fail-closed `context` `ctx.abort()` | Enrich `harness-bridge.ts` + `factory.rs` + `protocol.rs` | `runtime_adapter_tests.rs`, `bridge_lifecycle.test.mjs` | `crates/harness-pi/src/{factory,protocol}.rs`, `pi-bridge/src/harness-bridge.ts` | needs change |
| RT-005 | Dynamic MCP tool & skill lifecycle in Pi | `harness-context::optimization` offline only | Not wired into live Pi `search_tools` / `activate_tools` (`pi.setActiveTools`) / `load_skill` | Gateway `/tools/search`, `/tools/activate`, `/skills/*` + bridge tools | `capability_context_tests.rs` | `crates/harness-pi/src/factory.rs`, `pi-bridge/src/harness-bridge.ts` | needs change |
| RT-006 | Task-aware context manifest in inference | `ContextPackBuilder` offline only | Not injected via `before_agent_start`/`context` before real Pi inference; no context-window fit check | Add `manifest.rs` + `/context` gateway hook | `capability_context_tests.rs` | `crates/harness-context/src/{manifest,lib}.rs`, `crates/harness-pi/src/factory.rs` | needs change |
| RT-007 | Compaction checkpoint & rehydration | Default Pi compaction only | Compaction can drop authoritative ticket/AC/contract/approval refs | Add `compaction.rs` + `session_before_compact` hook (`/compaction/checkpoint`) | `capability_context_tests.rs` | `crates/harness-context/src/{compaction,lib}.rs`, `pi-bridge/src/harness-bridge.ts` | needs change |
| RT-008 | Normalized lifecycle, cancel & recovery | `reconcile_after_crash`, `agent_settled` | Missing `RuntimePhase` projection, `RuntimeErrorKind`, `clear_queue` + `abort`, resume compat checks | Add resume compat validation + RPC queue/cancel lifecycle | `runtime_adapter_tests.rs` | `crates/harness-pi/src/{protocol,rpc}.rs` | needs change |
| RT-009 | Typed completion proposal & repair gate | `TrustedVerificationRunner`, `RepairLoopTracker` | No typed `CompletionProposal` verifying artifact hashes, diff scope, and gate pass | Add `completion.rs` `CompletionGate` rejecting prose-only stop | `runtime_lifecycle_tests.rs` | `crates/harness-workflow/src/{completion,lib}.rs` | needs change |
| RT-010..013 | Role phase profiles & workflow integration | `pm.rs`, `specialists.rs`, `verification.rs`, `god_mode.rs` | Roles lack declarative `PhaseProfile` + shared `CompletionGate` / `StructuredRoleHandoff` freshness enforcement | Add `phases.rs` + wire gate into role runners cleanly | `runtime_lifecycle_tests.rs` | `crates/harness-policy/src/phases.rs`, `crates/harness-workflow/src/*.rs` | needs change |
| RT-014..019 | Workflow-first TUI upgrade | 4-tab `TuiState` launcher (`tui.rs`) | Lacks event reducer, ticket workspace, PM rev diff/approval queue, context/tool inspector, God Mode dashboard, recovery/UI prompt modal, narrow layout tests | Evolve `tui.rs` into modular `tui/` (`read_model`, `views`, `widgets`, `mod`) | `tui_workflow_tests.rs` | `crates/harness-cli/src/tui/*` | needs change |
| RT-020..023 | Caching/pool, regressions, B0/B1 bench, release | `LoadoutCache`, `benchmark_loadout.rs` | No `WarmSessionPool` / `ManifestCache`, no B0 vs B1 runtime benchmarks, no `--runtime-mode` rollback flag | Add `pool.rs`, `phase2_regressions.rs`, `phase2_benchmarks.rs`, `--runtime-mode` | `phase2_regressions.rs`, `phase2_benchmarks.rs` | `crates/harness-pi/src/pool.rs`, `crates/harness-workflow/tests/*`, `docs/runtime/*` | needs change |
| RT-024 | Deep upstream patch / symbol index (P2) | Not needed | Level A satisfies all P0/P1 requirements cleanly | Evaluate against `benchmark-report.md` and defer formally if satisfied | — | `PIAGENTRUNTIMEMODIFY.MD` | pending (P2) |
