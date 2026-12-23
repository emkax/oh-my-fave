# ADR-0006: Native Rust Coding Agent (`harness-agent`, `ohmyfave-agent`)

- **Status:** Accepted
- **Date:** 2026-12-18
- **Supersedes:** the "prefer RPC over rewriting Pi / never build a second agent loop" rule in `AGENTS.MD` (non-negotiable decision 1) and the Level A choice in ADR-0004, by explicit operator decision. ADR-0001/0004 remain valid for the pinned Pi path, which stays available as the rollback.

## Context

OhMyFAVE drives the TypeScript Pi Coding Agent `0.85.1` as a subprocess, behind a thin TS bridge (`pi-bridge/src/harness-bridge.ts`) and a Rust policy and MCP gateway. That design has real costs:

- A second runtime (Node.js plus an npm install) on every host, and a pinned upstream we can only influence through extension hooks.
- Policy is enforced outside the process that runs tools. The bridge must turn off Pi's built-in tools and route every call through a localhost gateway; any hook gap has to fail closed by convention (ADR-0004 caveat about `emitContext` swallowing errors).
- The harness cannot see or shape the agent loop (turns, steering, compaction, tool scheduling) except through events.

The operator asked to "rewrite the pi coding agent in rust" and make the harness itself powerful, leaving wiring into the control plane to a separate integration effort.

## Decision

Add a new workspace crate `crates/harness-agent` with a binary `ohmyfave-agent`: a native Rust coding agent with Pi's feature set, where policy is part of the tool path instead of a side channel.

| Area | Design |
|---|---|
| Providers | Streaming Anthropic Messages and OpenAI-compatible Chat Completions (OpenAI, OpenRouter, Groq, xAI, Mistral, DeepSeek, Ollama, LM Studio, vLLM) over `reqwest` + a hand-written SSE parser. A scripted offline provider for tests and demos. Bounded retry with backoff that honors `retry-after`. |
| Tools | `read`, `write`, `edit` (multi-edit, unique-match rule, unified diff), `bash` (process group, timeout, streamed output, kill on abort), `grep`, `find`, `ls` (gitignore-aware walker), `todo`. Output truncation with explicit markers. Extended by [ADR-0009](0009-native-agent-subagents-and-tools.md) with `apply_patch`, `web_fetch`, background jobs and the `task` subagent tool. |
| Permission gate | Every tool call passes a gate before it runs: workspace confinement (realpath, no symlink escape), protected paths (`.git/`, `.harness*/`, `config/roles|mcp/`, secrets), role write globs, a shell risk classifier (blocks destructive and exfiltration commands, asks for risky ones), and modes `plan` (read-only), `ask`, `auto-edit`, `yolo`. Denials go back to the model as tool errors. |
| Agent loop | Streaming turns; read-only tool calls in one assistant message run in parallel, mutating ones run in order; steering queue (inject between tool calls) and follow-up queue (after the run); abort; max-turn budget; typed events. |
| Sessions | Pi-style JSONL tree (`id`/`parentId`), resume, branch to any entry, fork to a new file, export to Markdown. |
| Context | System prompt with tool docs, environment and the nearest `AGENTS.md` / `CLAUDE.md` files; skills (`SKILL.md`) and prompt templates; slash commands. |
| Compaction | Pi's rule (`contextTokens > contextWindow - reserveTokens`, keep ~20k recent tokens) with a structured summary and cumulative file tracking; offline fallback summary when no model is available. |
| Modes | Interactive ratatui TUI, print mode (`-p`, text or JSONL events), and an RPC mode that speaks the Pi JSONL protocol already consumed by `harness-pi::PiRpcClient` (`prompt`, `steer`, `follow_up`, `abort`, `get_state`, `get_messages`, `get_session_stats`, `compact`, `set_model`; `agent_start` … `agent_settled` events). |

### Boundaries

- No dependency on other workspace crates. The crate is self-contained so the integration effort can choose where to connect it (for example, swapping `PiLaunchConfig.program` to `ohmyfave-agent --mode rpc`, or calling the library directly from `harness-workflow`).
- The agent's own permission gate is defense in depth and a usable standalone policy. It does not replace `harness-policy` when the agent runs under the control plane.

## Build and disk policy

The operator asked not to run Rust builds that grow the SSD. This host has no swap, so `/dev/shm` (tmpfs) is RAM only. All builds of this crate use `scripts/ram-cargo-env.sh` (Linux) or `scripts/low-disk-cargo-env.ps1` (Windows):

```sh
source scripts/ram-cargo-env.sh   # CARGO_TARGET_DIR on tmpfs, CARGO_INCREMENTAL=0, debug info off
cargo test -p harness-agent --offline
ram_cargo_clean
```

Only `harness-agent` is built (no `--workspace`), with no debug info and no incremental cache, and the target dir is deleted at the end. Nothing is written to `target/` in the repository. Measured cost (cold debug build 23.9 s and 429 MB, debug + tests 515 MB instead of 1.7 GB with Cargo defaults) is in the [crate README](../../crates/harness-agent/README.md#build-cost).

## Alternatives considered

- **Keep Pi + bridge (status quo).** Lowest effort, but keeps Node, policy outside the tool path, and no control of the loop. Remains the rollback.
- **Fork Pi (TypeScript).** Same runtime cost, and we would own a large upstream diff.
- **Native Rust agent (chosen).** One language and one binary. Policy is checked where tools run, and the loop can be tested end to end offline.

## Consequences

- New code to own: providers, tool semantics and loop behavior must be tested offline (scripted provider, loopback HTTP) because live model calls are credential-gated.
- Pi extensions (TypeScript), themes, packages, MCP-in-Pi and OAuth subscriptions are not ported. The parity matrix in `crates/harness-agent/README.md` lists what is and is not covered.

## Rollback

`harness-agent` is additive. Removing the crate from the workspace members restores the previous build; the Pi path is unchanged.
