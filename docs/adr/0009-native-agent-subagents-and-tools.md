# ADR-0009: Subagents and Extended Tools in the Native Agent

- **Status:** Accepted
- **Date:** 2026-12-23
- **Scope:** `crates/harness-agent` only. Extends [ADR-0006](0006-native-rust-agent.md). No other crate, schema, CLI contract or `harness-policy` rule changes.

## Context

The operator asked to make the native agent (`ohmyfave-agent`) more capable: use multiple subagents and give the model more flexible tools. The agent had eight tools (`read`, `write`, `edit`, `bash`, `grep`, `find`, `ls`, `todo`) and a single agent loop. Three gaps showed up in practice:

1. Large searches and self-contained subtasks fill the main context window, and independent investigations run one after another.
2. Changes that span several files take one `edit` call per file, and a failure halfway leaves the tree half-changed.
3. The model cannot read documentation on the web or keep a dev server or watcher running while it works.

The constraints from ADR-0006 and `AGENTS.MD` still hold: policy is checked in the tool path, nothing may grant itself wider permissions (God Mode included), repository content is untrusted, and builds must not add dependencies without need (see the build cost in the [crate README](../../crates/harness-agent/README.md#build-cost)).

## Decision

### Subagents (`task` tool, `src/subagent.rs`, `src/tools/task.rs`)

A `task` call runs a second `Agent` loop in the same process with a fresh context and returns its final reply as the tool result.

| Aspect | Choice |
|---|---|
| Agents | Built-in `explore` (plan mode; `read`, `grep`, `find`, `ls`, `bash`) and `general` (inherits mode and role); one agent per specialist role; Markdown files in `<agent_dir>/agents/` and `.ohmyfave/agents/`. |
| Mode | `child_policy`: the stricter of the caller's mode and the definition's. |
| Role | Inherit by default. A session without a role may start any role (narrowing only). `god-mode` may start specialist roles. Other roles may only start their own role. `god-mode` cannot be started as a subagent. |
| Gate | `Gate::derive`: same workspace, allowed folders and rules; new mode and role. |
| Nesting | Children never get `task` (and `ToolContext::depth` refuses it as a second line of defense). |
| Approvals | Child permission requests and their reply channels are relayed to the caller's channels, so the existing TUI dialog and RPC `extension_ui_request` handle them. |
| Concurrency | `task` calls whose child runs in plan mode are parallel-safe. A semaphore bounds running children (`subagents.maxParallel`, default 4). |
| Cancellation | The child shares the caller's `AbortSignal`. |
| Accounting | Child usage is written to the result's `details.subagent.usage` and added to run and session usage. |

### Extended tools

| Tool | Kind | Decision |
|---|---|---|
| `apply_patch` | Edit | Codex-style patch format. Plan every file, then write; restore earlier writes if a later write fails. `Tool::target_paths` reports every touched path so the gate checks all of them. |
| `web_fetch` | Network (new) | GET only. Public addresses only, checked on every resolved address, connection pinned with `resolve_to_addrs`, peer address re-checked, no environment proxies, same-host redirects only. Asks in every mode except `yolo`; host rules allow; secrets in URLs are a hard deny. |
| `bash` `background: true` + `jobs` | Execute / Internal | Jobs run in their own process group with `bash`'s environment rules; 1 MB output ring; at most 8; killed when the session's `JobTable` drops (exit, `/new`). |

### Contract changes

`ToolKind::{Network, Delegate}`; `Tool::target_paths`, `target_url`, `parallel_safe` and `execute_scoped`, all with defaults so existing tools are unchanged; `CallFacts::{url, url_has_secret}`; `Gate::derive`; `ToolContext::{depth, jobs}`; `Settings::subagents`; `/agents` and `/jobs` commands. No new crates; `Cargo.lock` is unchanged.

## Alternatives considered

- **Subagents as child `ohmyfave-agent --mode rpc` processes.** Stronger isolation of memory, but every child pays process start-up, needs its own credentials handling and its own approval bridge, and duplicates the RPC client inside the agent. Policy is enforced by the gate either way, and the gate is the same code in-process. Rejected for now; it remains possible because the RPC protocol is unchanged.
- **Let subagent definitions set any mode or role.** Simple, but a repository could ship `.ohmyfave/agents/x.md` with `mode: yolo` and bypass the operator's mode. Rejected; `child_policy` clamps instead.
- **`web_fetch` through `bash` + `curl`.** Already possible, but every fetch then asks as a risky command, output is not converted, and there is no SSRF guard. Kept as the path for local servers only.
- **Follow redirects automatically (reqwest default policy).** A public host could redirect to `169.254.169.254` or to another host the user never approved. Rejected; redirects are manual and same-host.
- **A separate process supervisor for background jobs.** Not needed for one session; the `JobTable` drop rule ties job lifetime to the session.

## Security implications

- A subagent can never do more than its caller: mode is clamped, role changes follow the delegation rule, and all its calls pass a gate derived from the caller's. Tested by `subagent::tests` and `tests/subagents.rs` (read-only `explore` under `yolo`, role scope inside the child, refused delegations).
- `web_fetch` adds outbound network access, gated by user approval per host. The SSRF guard is tested against loopback, private, metadata and obfuscated forms. Prompt injection from fetched pages is not prevented; fetched text is untrusted data the model reads, as file content already is. The gate still applies to whatever the model does next.
- Background jobs can outlive a turn by design. They cannot outlive the session, and starting one passes the same shell risk classifier and mode table as a foreground command.
- Approvals from parallel subagents queue in the dialog one at a time; each shows which subagent asked.

## Verification

`cargo fmt --check`, `cargo clippy -p harness-agent --all-targets -- -D warnings` and `cargo test -p harness-agent` pass in a RAM build. Mutation checks (disable parallel scheduling, disable mode clamping, drop `apply_patch` target paths, bypass the public-address check, remove the job kill on drop) each made a test fail. The real binary was run in RPC mode with the scripted model: an `explore` subagent returned its report and streamed progress, and a `general` subagent's write was approved through `extension_ui_request`. A `web_fetch` of `https://example.com/` returned HTTP 200 and the metadata address and `localhost` were refused. Not verified: subagents with a live model (no credentials on the build host) and Windows process-tree cleanup for background jobs.

## Rollback

`"subagents": {"enabled": false}` in `settings.json` removes the `task` tool. `--tools a,b` limits a session to the listed tools, so leaving out `web_fetch` or `jobs` removes them. Reverting the commits restores the previous tool set; no session-file or protocol format changed.
