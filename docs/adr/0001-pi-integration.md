# ADR-0001: Pinned Pi Coding Agent Integration Strategy

- **Status:** Accepted
- **Date:** 2026-12-08
- **Task:** H-001 (Upstream Pi Compatibility Spike)
- **Requirements:** R-01, R-02, R-06, R-07, R-11

## Context

The Software House Harness uses the real Pi Coding Agent (`@earendil-works/pi-coding-agent`) as its underlying LLM agent loop, streaming, session, and compaction engine while keeping product workflow, policy enforcement, MCP governance, Git worktree isolation, and verification in a Rust control plane.

During H-001, we inspected the locally installed Pi package (`C:\Users\Michael\AppData\Roaming\npm\node_modules\@earendil-works\pi-coding-agent`), its bundled docs (`docs/rpc.md`, `docs/sdk.md`, `docs/extensions.md`, `docs/security.md`, `docs/settings.md`, `docs/skills.md`, `docs/environment-variables.md`, `docs/containerization.md`), its TypeScript RPC declarations (`dist/modes/rpc/rpc-types.d.ts`), and executed a live offline RPC spike against the real `pi` binary.

## Verified Upstream Facts (Pinned Release)

- **Package identity:** `@earendil-works/pi-coding-agent`
- **Pinned version:** `0.85.1`
- **License:** `MIT` (author: Mario Zechner; repository: `https://github.com/earendil-works/pi.git`)
- **Runtime requirement:** `node >= 22.19.0` (verified on `v24.18.1`)
- **Primary CLI entrypoint:** `pi --mode rpc` (resolving to `dist/bundle/cli.js`)

### Live RPC Handshake Findings (`pi --mode rpc`)

Verified by executing real `pi` `0.85.1` with isolated temporary directories and `PI_OFFLINE=1` (see `fixtures/pi-protocol/real-capture-0.85.1.jsonl`):

1. **Isolation & Ambient Discovery Suppression Flags:**
   - `--mode rpc`
   - `--no-builtin-tools` (`-nbt`): disables all built-in tools (`read`, `bash`, `powershell`, `edit`, `write`, `grep`, `find`, `ls`) while keeping explicit `-e` custom extension tools enabled.
   - `--no-extensions` (`-ne`): disables global/project extension discovery; explicit `-e <path>` extensions still load.
   - `--no-skills` (`-ns`): disables global/project skill discovery; explicit `--skill <path>` paths still load.
   - `--no-prompt-templates` (`-np`), `--no-themes`, `--no-context-files` (`-nc`), `--no-approve` (`-na`), `--offline`.
   - `--session-dir <isolated-dir>` and isolated `PI_CODING_AGENT_DIR=<isolated-dir>`, `PI_OFFLINE=1`, `PI_SKIP_VERSION_CHECK=1`, `PI_TELEMETRY=0`.
2. **Framing:** Strict JSONL using LF (`\n`) only (strip optional trailing `\r`). Generic splitters that break on Unicode `U+2028`/`U+2029` are non-compliant because those codepoints are valid inside JSON strings.
3. **Out-of-order / ID-less error responses:** Sending malformed JSONL alongside valid requests causes an immediate `{"type":"response","command":"parse","success":false,"error":"..."}` (without `id`) before async command responses complete. Rust RPC client must correlate by `id` and route id-less parse errors safely.
4. **Terminal settle semantics:** `agent_end` denotes one low-level run (and includes `willRetry: boolean`); the session-level terminal event is `agent_settled`, emitted only after automatic retries, compaction retries, and queued continuations complete.
5. **Unconfigured provider sentinel:** Without provider credentials, `get_state` returns `success: true` with `data.model = { id: "unknown", provider: "unknown", ... }` rather than `null`.
6. **Built-in inline extension command:** Even with `--no-extensions`, `get_commands` reports the built-in `<inline:llama.cpp>` command (`llama`), which does not expose filesystem or shell execution capabilities.
7. **Live model prompting:** Not executed in H-001 because no provider API credentials are configured in the workspace environment. Explicitly recorded as **unverified for live model calls**.

## Decision: RPC Transport + Thin Scoped TypeScript Extension Bridge

We select **`pi --mode rpc` supervised by Rust (`harness-pi`)** paired with a **minimal, narrowly scoped TypeScript extension (`pi-bridge/`) loaded explicitly via `-e <path>`**.

### Concrete Limitations Requiring the Thin Extension

Inspected `docs/settings.md`, `docs/rpc.md`, and `docs/extensions.md` in `0.85.1` reveal two concrete gaps in pure `--mode rpc` without an extension:

1. **No native MCP client or custom-tool RPC command in Pi `settings.json` / `RpcCommand`:** `pi --mode rpc` cannot natively register external tools over JSONL stdin/stdout or attach to the Rust MCP gateway directly. An extension using `pi.registerTool()` and `pi.setActiveTools()` is the official mechanism to expose gateway-brokered tools and support deferred tool activation (`H-014`).
2. **No `get_tools` RPC command:** `get_state` and `get_commands` do not enumerate active or registered LLM-callable tools. An extension can read `pi.getActiveTools()` and `pi.getAllTools()` (including `sourceInfo`) and report them to the Rust gateway during startup handshake so the Rust supervisor can **fail closed** if any unexpected built-in or ambient tool is present.
3. **Defense-in-depth `tool_call` hook:** The extension can attach `pi.on("tool_call", ...)` to block any non-gateway tool name before execution, complementing OS/sandbox isolation and Rust gateway enforcement.

### Alternatives Considered

- **Pure RPC without extension:** Insufficient because Pi `0.85.1` has no RPC method to register Rust-brokered tools or inspect `getActiveTools()`/`getAllTools()`.
- **Full Node/TS SDK wrapper replacing Rust supervisor:** Rejected by R-01/R-02; would duplicate process supervision, state, or policy logic in TypeScript.

## Security Implications & Boundaries

- **Pi flags and extension hooks are NOT the security boundary.** Real security is enforced in Rust (`harness-policy`, `harness-mcp`, `harness-workspace`) and verified OS/container isolation.
- The thin TS bridge receives ONLY `HARNESS_GATEWAY_URL` (`127.0.0.1:<ephemeral>`) and an opaque per-session `HARNESS_SESSION_TOKEN`. Upstream provider/GitHub/MCP secrets NEVER enter the Pi environment.
- Pi runs with `--no-builtin-tools --no-extensions --no-skills --no-context-files --no-approve --offline`, an empty curated `PI_CODING_AGENT_DIR/settings.json` (`defaultTools: []`, `defaultProjectTrust: "never"`), and pre-prompt verification of `getActiveTools()`/`getAllTools()`.
- If verified OS/container isolation is unavailable (e.g., native Windows without a running Docker daemon), effectful tool execution fails closed.

## Rollback Path

- Because the transport remains standard `pi --mode rpc` over LF-delimited JSONL, replacing or removing `pi-bridge/` only affects the `-e` argument and gateway tool registration adapter; `harness-pi` RPC framing, request/response correlation, event handling, and `harness-policy`/`harness-mcp` remain unchanged.
