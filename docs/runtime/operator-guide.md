# OhMyFAVE Runtime Operator Guide (`RT-023`)

## Runtime Integration Architecture

OhMyFAVE runs the upstream pinned Pi runtime (`@earendil-works/pi-coding-agent@0.85.1`) under a fail-closed Rust control plane using Level A integration (`docs/adr/0004-pi-runtime-specialization.md`):

- **Rust Control Plane (`harness-pi`, `harness-policy`, `harness-context`, `harness-workflow`)**: Owns RBAC, phase narrowing (`PhaseProfile`), scoped leases, `GatewayHttpServer`, `LiveRuntimeHooks`, `TaskContextManifest`, `CompactionCheckpoint`, `WarmSessionPool`, `CompletionGate`, and SQLite state.
- **Thin TypeScript Bridge (`pi-bridge/src/harness-bridge.ts`)**: Enforces fail-closed `tool_call` blocking, raw `user_bash` rejection (`exitCode: 126`), 64 KiB + secret-scrubbed `tool_result` sanitization, `before_agent_start` manifest injection, `context` fail-closed `ctx.abort()`, `session_before_compact` checkpoint persistence, and mid-turn `search_tools` / `activate_tools` / `search_skills` / `load_skill` calls via `pi.setActiveTools`.

## Runtime Mode Selection & Rollback (`--runtime-mode`)

Two modes are exposed globally on the `ohmyfave` CLI and via `OHMYFAVE_RUNTIME_MODE`:

1. **`specialized` (default):**
   ```sh
   ohmyfave --runtime-mode specialized doctor
   ohmyfave tui
   ```
   Enables `LiveRuntimeHooks` (dynamic tool discovery/activation, `TaskContextManifest` injection, revision-conflict `ctx.abort()`, and `CompactionCheckpoint` rehydration).

2. **`legacy-rpc` (safe rollback path):**
   ```sh
   ohmyfave --runtime-mode legacy-rpc --json doctor
   OHMYFAVE_RUNTIME_MODE=legacy-rpc ohmyfave tui
   ```
   Disables optional specialized runtime endpoints (`/session/meta`, `/tools/search`, `/tools/activate`, `/compaction/checkpoint`) while **retaining all security invariants** (`GatewayHttpServer`, ephemeral bearer token, role-filtered tools, `tool_call` fail-closed hook, `user_bash` block, secret redaction, and `CompletionGate`).

## Session Migration & Resume Safety

`validate_resume_compatibility` (`crates/harness-pi/src/protocol.rs`) refuses to resume a saved session across any change in `project_id`, `role`, `policy_revision`, `task_id`, `ticket_revision`, or `base_sha`, returning `HarnessError::StateConflict` so stale sessions never silently run with outdated approvals or contracts. Operators simply start a fresh role session when a ticket revision or policy changes.

## TUI Views & Keybindings (`RT-015`..`RT-019`)

| Key / Shortcut | Action |
|---|---|
| `1` – `6` or `Tab` | Switch views (`Launcher`, `Live DAG & Tickets`, `Approvals & QA`, `Doctor & Audit`, `Context & Tools`, `God Mode & QA`) |
| `j` / `k` or `Up` / `Down` | Select agent role |
| `w` | Cycle focused worker in dashboard/inspector |
| `/` | Open filterable Slash Command Palette (`/approve`, `/inspect`, `/god`, `/recover`, `/quit`, etc.) |
| `x` | Expand / collapse latest redacted tool execution record |
| `c` | Cycle explicit `CancelTarget` (`Current Turn`, `Worker(id)`, `All Workers`) |
| `a` | Record scoped operator session approval |
| `o` | Materialize and preview guarded Pi session offline |
| `Enter` | Launch guarded interactive Pi (`Launcher` tab) |
| `r` | Refresh SQLite store and environment probes |
| `Esc` / `q` | Close active modal/palette or exit cleanly restoring terminal |

## Known Verification Boundaries

- **Verified on real Pi `0.85.1` (`--mode rpc`):** Bridge inventory handshake, `before_agent_start` manifest injection, `context` fail-closed `ctx.abort()` on bumped `policy_revision`, mid-turn `search_tools` -> `activate_tools` -> `docs_search`, denied `github_sync` activation block, `/compact` -> `session_before_compact` checkpoint rehydration, and concurrent `extension_ui_request`/`response` confirm round-trip using `fixtures/pi-protocol/fake-provider-ext.ts`.
- **Unverified without credentials:** Live upstream LLM API billing and live GitHub Projects v2 synchronization (requiring `ANTHROPIC_API_KEY`/`OPENAI_API_KEY`/`GEMINI_API_KEY` and `GITHUB_TOKEN`).
- **Deferred (P2):** `RT-024` (upstream Pi fork / provider-native deferred schema patch) — deferred because Level A already achieves `90.7%` initial schema reduction and `88.74%` compaction savings without upstream fork drift.
