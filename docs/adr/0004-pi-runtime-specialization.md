# ADR-0004: Phase 2 Pi 0.85.1 Runtime Specialization Strategy

- **Status:** Accepted
- **Date:** 2026-12-11
- **Tasks:** RT-001, RT-002 (extends ADR-0001)

## Context

Phase 1 (`H-001`..`H-040`) integrated `@earendil-works/pi-coding-agent@0.85.1` via `--mode rpc` plus a startup-only extension bridge (`pi-bridge/src/harness-bridge.ts`) that registered static role tools once during `session_start`. To satisfy `PIAGENTRUNTIMEMODIFY.MD` (task-aware context injection before inference, dynamic tool/skill activation mid-session, authoritative compaction checkpoints, tool result bounding/redaction, `user_bash` blocking, UI request forwarding, and settled/recovery lifecycle), we inspected the pinned `0.85.1` runtime (`dist/core/extensions/types.d.ts`, `dist/core/extensions/runner.js`, `dist/core/agent-session.js`, `dist/core/sdk.d.ts`, and `dist/modes/rpc/rpc-types.d.ts`).

## Verified Upstream Capabilities (Pinned `0.85.1`)

1. **Pre-inference hooks (`runner.js` / `types.d.ts`):** `before_agent_start`, `context`, and `before_provider_request` are natively supported in RPC mode.
   - **Important upstream caveat verified in `runner.js:791-819`:** `emitContext` catches exceptions thrown by `context` handlers, emits an `ExtensionError`, and **continues with unmodified messages**. Therefore, the harness bridge MUST explicitly invoke `ctx.abort()` inside `catch` before rethrowing/returning when Rust policy or context validation fails so execution **always fails closed**.
2. **Dynamic tool activation (`agent-session.js:659-673`):** `pi.setActiveTools(names)` synchronously updates `this.agent.state.tools` and rebuilds `this._baseSystemPrompt`, meaning dynamic tool activation (`search_tools` -> `activate_tools`) takes effect on the **next inference step within the same turn**.
3. **Compaction hook (`types.d.ts:857-860, 913`):** `session_before_compact` natively allows an extension to supply an authoritative `CompactionResult` computed from the host-side `CompactionCheckpoint` (preserving ticket/AC/contract/approval refs rather than trusting lossy LLM summarization alone).
4. **Interactive shell escape hook (`runner.js:764`):** `user_bash` intercepts `!` / `!!` shell invocations inside interactive Pi and can return a blocked `BashResult` cleanly without executing shell processes.
5. **Deterministic offline testing:** `pi.registerProvider()` with `@earendil-works/pi-ai`'s `createAssistantMessageEventStream()` allows spawning the **real** `pi@0.85.1 --mode rpc` binary against a test-only deterministic extension (`fixtures/pi-protocol/fake-provider-ext.ts`) without live provider API keys or upstream source forks.

## Decision: Level A — Enriched RPC Process + Versioned Guard Extension

We retain **Level A** (`pi@0.85.1 --mode rpc` + Rust supervisor + expanded thin TS extension bridge `pi-bridge/src/harness-bridge.ts`) and reject Level B (separate Node SDK daemon) and Level C (forking/patching `node_modules/@earendil-works/pi-coding-agent`) unless a concrete verified failure arises later.

- **Ownership invariant:** Rust owns scheduling, RBAC policy, leases, tool schemas, approvals, durable SQLite state, context manifest budgeting, compaction checkpoints, verification gates, and the `ohmyfave` TUI. TypeScript contains zero independent policy, scheduler, or state authority and executes strictly inside the isolated `pi` subprocess.
- **UI requests:** Standard RPC `extension_ui_request` / `extension_ui_response` (`select`, `confirm`, `input`, `editor`, `notify`, `setStatus`, `setWidget`, `setTitle`, `set_editor_text`) are bridged to the Rust control plane / TUI. Custom JS component factories (`ctx.ui.custom`) remain explicitly rejected/unsupported in headless RPC mode.

## Rollback Path

- CLI/supervisor retains `--runtime-mode legacy-rpc` alongside the default `--runtime-mode specialized`, preserving the identical `--no-builtin-tools --no-extensions --no-skills --no-approve --offline` isolation flags, Rust `McpGateway`, and broker fail-closed guarantees.
