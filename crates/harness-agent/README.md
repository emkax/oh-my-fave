# harness-agent (`ohmyfave-agent`)

A native Rust coding agent with the Pi Coding Agent's feature set. It streams
from Anthropic and OpenAI-compatible APIs, runs file and shell tools behind a
permission gate, keeps Pi-style session trees, and speaks Pi's JSONL RPC
protocol so existing Pi clients (including `harness-pi::PiRpcClient`) can
drive it unchanged. Design and rationale: [ADR-0006](../../docs/adr/0006-native-rust-agent.md).

The crate has no dependency on other workspace crates. Wiring it into the
control plane (`harness-pi`, `harness-workflow`, the GUI) is a separate effort
and is not done here.

## Build

Builds go to RAM so they do not grow the disk (see ADR-0006). Build only this
crate; never use `--workspace`.

```sh
source scripts/ram-cargo-env.sh       # CARGO_TARGET_DIR=/dev/shm/ohmyfave-build/target, no debuginfo
cargo test -p harness-agent --offline
cargo build -p harness-agent --offline --bins
$CARGO_TARGET_DIR/debug/ohmyfave-agent --help
ram_cargo_clean                       # free the RAM when done
```

### Build cost

Measured on 2026-12-23 on Linux (4 vCPU, 7.8 GiB RAM, no swap, rustc
1.100.1), `--offline --locked`, cold target dir in `/dev/shm`. The disk
usage of `/` was the same before and after (13 GB), so nothing was written
to the SSD apart from the existing `~/.cargo/registry` cache (227 MB).

| Step | With `ram-cargo-env.sh` | With Cargo defaults (debug info + incremental) |
|---|---|---|
| Cold `cargo build --bins` | 23.9 s, target 429 MB | 30.3 s, target 1014 MB (178 MB incremental cache) |
| `ohmyfave-agent` debug binary | 28.9 MB | 122.7 MB |
| Add `cargo test --no-run` | +6.0 s, target 515 MB | +10.3 s, target 1.7 GB |
| Run the test suite | 10.0 s wall | not measured |
| Rebuild after touching `src/lib.rs` | 5.7 s | not measured |
| Cold `--release` build | 52.9 s, +385 MB (total 899 MB) | |
| Release binary | 11.9 MB, 8.8 MB stripped | |

The script cuts the debug + test target dir by 70% (1.7 GB to 515 MB) and the
debug binary by 76%. A debug, test and release build together peak at
899 MB, which fits the 3.9 GB tmpfs with room for `rustc`.

The dependency graph has 15 direct dependencies, 158 unique crates (163 with
build scripts) and 206 compile units. The slowest units are `harness-agent`
itself (4.6 s), `tokio` (4.1 s), `rustls` (3.9 s), `syn` 3 (3.7 s),
`clap_builder` (2.3 s), `darling_core` (2.2 s) and `syn` 2 (2.2 s). TLS
(`rustls`, `ring`) and the proc-macro stack (`syn`, `darling` through
ratatui's `instability`, `clap_derive`) dominate.

Four crates are built twice: `syn` 2/3 (ratatui's `strum_macros` vs clap and
darling), `base64` 0.22/0.23 (this crate vs `hyper-util`), `getrandom`
0.2/0.4 (`ring` vs `uuid`) and `unicode-width` 0.1/0.2 (ratatui's
`unicode-truncate`). All are transitive, so removing them means upgrading
ratatui or reqwest. That is not done here.

New tools and subagents must not add crates. They reuse `reqwest`, `tokio`
and `serde_json`, which are already in the graph.

## Quick start

```sh
export ANTHROPIC_API_KEY=...          # or OPENAI_API_KEY, GEMINI_API_KEY, ...
ohmyfave-agent                        # full-screen TUI in the current folder
ohmyfave-agent "explain src/main.rs"  # TUI, first prompt sent right away
ohmyfave-agent -p "list the TODOs" @src/lib.rs   # print mode: reply on stdout, then exit
ohmyfave-agent -p --mode json "fix the build"    # JSONL events on stdout
ohmyfave-agent --mode rpc             # Pi RPC protocol on stdin/stdout
ohmyfave-agent -c                     # continue the last session for this folder
```

Without any API key the agent selects the offline `scripted/scripted` model
and the TUI shows a warning. That model replies from `OHMYFAVE_SCRIPT` (JSON)
or `OHMYFAVE_SCRIPT_FILE`, which is how the tests and demos run offline.

Model selection order: `--model`, then `defaultProvider`/`defaultModel` in
settings, then the first of `anthropic/claude-sonnet-4-5`, `openai/gpt-5`,
`google/gemini-2.5-pro`, `openrouter/anthropic/claude-sonnet-4.5`,
`xai/grok-4`, `deepseek/deepseek-chat` whose provider has a key, then
`scripted/scripted`.

## Command-line options

| Option | Meaning |
|---|---|
| `[PROMPT]...` | Prompt words. `@path` inserts that file's content (print/json mode and the first TUI prompt). |
| `-p, --print` | Run one prompt, print the final reply, exit. |
| `--mode text\|json\|rpc` | Output interface. `json` streams events as JSONL; `rpc` reads commands from stdin. |
| `-m, --model <spec>` | `provider/id`, an id, or a fuzzy name. `:level` sets thinking, e.g. `-m sonnet:high`. |
| `--provider <name>` | Restrict `--model` lookup to one provider. |
| `--thinking <level>` | `off`, `minimal`, `low`, `medium`, `high`, `xhigh`. |
| `--permission-mode <mode>` | `plan`, `ask` (default), `auto-edit`, `yolo`. See [Permissions](#permissions). |
| `--role <role>` | Restrict writes to an OhMyFAVE role's paths. |
| `--allow <rule>` | Always allow calls matching a rule, e.g. `"bash(cargo test*)"`. Repeatable. |
| `--approve-tools` | Non-interactive modes: approve calls that would ask. Hard denies still apply. |
| `-c, --continue` | Continue the most recent session for this folder. |
| `--session <file\|id>` | Open a session file or id prefix. |
| `--no-session` | Do not save the session. |
| `--session-dir <dir>` | Store sessions here (also `PI_CODING_AGENT_SESSION_DIR`). |
| `--agent-dir <dir>` | Config folder (default `$OHMYFAVE_AGENT_DIR`, then `$PI_CODING_AGENT_DIR`, then `~/.ohmyfave/agent`). |
| `--cwd <dir>` | Working directory. |
| `-t, --tools a,b` | Expose only these tools. `--no-builtin-tools` exposes none. |
| `--system-prompt <text\|file>` | Replace the system prompt. `--append-system-prompt` appends instead. |
| `--no-context-files` | Skip `AGENTS.md` / `CLAUDE.md`. |
| `--no-skills`, `--no-prompt-templates` | Skip skills or prompt templates. |
| `--no-approve` | Ignore the project's `.ohmyfave/` settings, skills and prompts (Pi's flag of the same name). |
| `--list-models` | Print the model table and exit. |

Pi's `--offline`, `--no-extensions` and `--no-themes` are accepted and have no
effect, so `PiLaunchConfig` argument lists work as they are.

In print and json mode, a call that needs approval is denied unless
`--approve-tools` or a matching `--allow` rule is given.

## Interactive TUI

The TUI has a header (cwd, git branch, role, mode), the transcript (markdown,
collapsible thinking, tool cards with diffs and command output), the editor,
and a status line (state, model, thinking level, context gauge, tokens, cost).

| Key | Action |
|---|---|
| `Enter` | Send. While the agent runs, queue a steering message that it reads before its next step. |
| `Shift+Enter`, `Alt+Enter`, `Ctrl+J`, trailing `\` | New line. |
| `Esc` | Stop the run. Queued messages return to the editor. |
| `Ctrl+C` | Stop the run, or clear the editor; twice on an empty editor quits. `Ctrl+D` on an empty editor quits. |
| `Shift+Tab` | Cycle permission mode. |
| `Ctrl+T` / `Ctrl+L` | Cycle thinking level / open the model picker. |
| `Ctrl+O` | Expand or collapse all tool output and thinking. |
| `PageUp` / `PageDown`, `Shift+Up/Down`, `Ctrl+Home/End` | Scroll the transcript. |
| `Up` / `Down` | Move in the editor; at the first or last line, recall history. |
| `Ctrl+A/E/W/U/K`, `Alt+B/F`, `Ctrl+Left/Right` | Line editing. |
| `/` | Command palette. `Tab` completes, `Enter` runs the highlighted command. |
| Permission dialog | `y` or `Enter` allow once, `a` always allow (adds the shown rule), `n` or `Esc` deny. |

Slash commands: `/help`, `/model [spec]`, `/models`, `/thinking [level]`,
`/mode [mode]`, `/role [role|none]`, `/allow <rule>`, `/rules`,
`/compact [focus]`, `/new`, `/resume [n|id]`, `/fork [n]`, `/branch <n>`,
`/tree`, `/name <name>`, `/export [path]`, `/session`, `/todo`, `/context`,
`/agents`, `/jobs [kill <id>]`,
`/copy` (copies the last reply via OSC 52 in the TUI), `/clear`, `/quit`.
Skills run as `/skill:<name> [args]` and prompt templates as `/<name> [args]`.
`/model`, `/resume`, `/thinking` and `/mode` without arguments open pickers.

Colors are truecolor when the terminal reports it (`COLORTERM`,
`TERM_PROGRAM`, Windows Terminal, kitty) and xterm-256 otherwise; set
`OHMYFAVE_256COLOR=1` to force 256 colors. The Kitty keyboard protocol (which
makes `Shift+Enter` distinct) is only requested from terminals known to
support it; override with `OHMYFAVE_KITTY_KEYS=1` or `0`.

## Tools

| Tool | Kind | Notes |
|---|---|---|
| `read` | read | Line-numbered pages (`offset`, `limit`); PNG/JPEG/GIF/WebP returned as images. |
| `grep` | read | Regex or literal, glob filter, context lines, gitignore-aware. |
| `find`, `ls` | read | Glob search and directory listing, gitignore-aware. |
| `write` | edit | Whole-file write, atomic. Refuses to overwrite a file that changed since the agent last read it. |
| `edit` | edit | One or more exact replacements; each match must be unique. Returns a unified diff. |
| `apply_patch` | edit | Adds, updates, moves and deletes several files in one call (`*** Begin Patch` format). All or nothing: every file is checked before any is written, and earlier writes are restored if a later one fails. Every touched path, including move targets, goes through the gate. |
| `bash` | execute | Own process group, timeout, streamed output, killed on abort. Output over 50 KB is truncated and the full log saved to a temp file. Secret env vars are removed and their values redacted. `background: true` starts a job and returns its id at once. |
| `jobs` | internal | Background jobs started by `bash`: `list`, `output` (new output since the last read, or `all`), `wait` (with timeout), `kill` (whole process group). At most 8 run at once; all are stopped when the session ends or on `/new`. |
| `web_fetch` | network | GET a public http(s) URL. HTML becomes Markdown-like text, JSON and text pass through, images come back as images. Pages by line (`offset`), 5 MB body cap, 30 s default timeout. See [web_fetch](#web_fetch). |
| `task` | delegate | Starts a subagent with its own context window and returns its report. See [Subagents](#subagents). |
| `todo` | internal | The agent's task list, shown in the TUI. |

Read-only calls in one assistant message run in parallel, together with
`web_fetch` calls, `jobs list|output` and `task` calls whose subagent runs in
plan mode. Edits and commands run one at a time, in order.

### web_fetch

`web_fetch` only reaches public hosts:

- `http` and `https` only, and no user name or password in the URL.
- Every address the host resolves to must be public. Loopback, private,
  link-local (including the cloud metadata address `169.254.169.254`),
  CGNAT, documentation, benchmarking, multicast and reserved ranges are
  refused, as are their IPv4-mapped, IPv4-compatible, NAT64 and 6to4 forms.
  Decimal and hex IPv4 forms (`http://2130706433/`) are normalized first.
- The connection is pinned to the checked addresses, so a DNS answer that
  changes between the check and the connect cannot redirect it. The peer
  address is checked again after connecting, and proxy environment variables
  are not used.
- Redirects are followed by hand, at most 5, and only within the same host.
  A redirect to another host is returned to the model, which must call
  `web_fetch` again, so the new host is checked by the gate.
- No cookies, credentials or custom headers are sent. A URL that contains a
  known secret is always denied.

Use `bash` (with `curl`) for local servers; the shell risk classifier and
the mode table apply there.

## Subagents

The `task` tool starts a subagent: a separate agent loop with a fresh
context, a fresh todo list and read-tracking, the same working directory and
background jobs, and the caller's abort signal. The subagent sees only the
prompt it was given. Its final reply comes back as the tool result, followed
by a line like `[explore subagent: plan mode, 2 turns, 1 tool calls, 1345
tokens]`. Its tool calls stream into the `task` card while it runs.

| Agent | Mode | Role | Tools |
|---|---|---|---|
| `explore` | `plan` (read-only) | inherited | `read`, `grep`, `find`, `ls`, `bash` (read-only commands only) |
| `general` | inherited | inherited | all of the caller's tools except `task` |
| `back-end`, `front-end`, `testing`, `reviewer`, `security`, `devops`, `project-manager` | inherited | that role | all of the caller's tools except `task` |
| Files in `<agent_dir>/agents/` and `.ohmyfave/agents/` | from the file | from the file | from the file |

Several `explore` calls in one message run at the same time. At most
`subagents.maxParallel` subagents run at once (default 4); the rest wait for
a slot.

**Permissions never widen.**

- The subagent's mode is the stricter of the caller's mode and the agent's
  `mode`. A project file that says `mode: yolo` still runs in `ask` when the
  caller is in `ask`.
- Role: an agent without a `role` inherits the caller's. A session without a
  role may start any role, which only narrows access. `god-mode` may start
  any specialist role; this is how God Mode coordinates without writing code
  itself. Any other role may only start subagents in its own role. Nobody can
  start `god-mode` as a subagent.
- The subagent's gate keeps the caller's workspace, allowed folders and
  always-allow rules. Rules the user adds while answering a subagent's
  request stay in that subagent.
- Subagents do not get the `task` tool, so they cannot start subagents.
- Their permission requests appear in the caller's dialog (or RPC
  `extension_ui_request`), labelled `<agent> subagent: …`.
- A subagent's turn budget is `subagents.maxTurns` (default 40), lowered by
  an agent's `max-turns`, and never above the caller's `maxTurns`.

The subagent's token usage and cost are stored in the tool result and added
to the run's and the session's totals, including after `/resume`.

**Agent files.** Markdown with frontmatter. The body is appended to the
subagent's system prompt. All keys are optional; the file name is the
default `name`.

```markdown
---
name: docs-writer
description: Writes and updates documentation
tools: read, grep, find, ls, edit, write
mode: auto-edit
role: front-end
model: anthropic/claude-haiku-4-5
max-turns: 30
---
You write concise, accurate docs. Check every claim against the code.
```

A file with an unknown `mode`, an invalid `name` or `role`, or a
non-positive `max-turns` is skipped and reported by `/agents`; it is never
loaded with a looser default. Project files are ignored with `--no-approve`.
`/agents` lists every agent with its source, mode, role and tools.

## Permissions

Every tool call goes through the gate before it runs. A denial is returned to
the model as a tool error with the reason, so it can change course.

The gate checks, in order:

1. **Hard denies** (no mode or rule overrides them): commands the shell risk
   classifier rates catastrophic (for example `rm -rf /`, writes to block
   devices, `curl … | sh`, sending secrets over the network), URLs that
   contain a known secret, and writes to
   protected paths: `.git/`, `.harness/`, `.harness-state/`,
   `.ohmyfave/sessions/`, `config/roles/`, `config/mcp/`, and secret-like files
   (`.env`, `.env.*` except `.env.example`/`.env.sample`, `*.pem`, `*.key`,
   `*.p12`, `*.pfx`, `id_rsa*`, `id_ed25519*`, …). Paths are checked both as
   written and after resolving symlinks.
2. **Role** (`--role`): writes must match the role's globs; roles without
   execute rights may only run read-only commands.
3. **Plan mode**: no writes, read-only commands only.
4. **Workspace confinement**: writes outside the working directory (and
   `allowedDirs`) ask, except in `yolo` mode or with a matching rule.
5. **Mode table**, after which a matching always-allow rule turns "ask" into
   "allow":

| | read tools | file edits | read-only commands | other commands | `web_fetch` |
|---|---|---|---|---|---|
| `plan` | allow | deny | allow | deny | ask |
| `ask` | allow | ask | allow | ask | ask |
| `auto-edit` | allow | allow | allow | ask | ask |
| `yolo` | allow | allow | allow | allow | allow |

`task` is always allowed: the subagent gets its own gate, which is never
looser than the caller's, and every call it makes passes that gate. `todo`
and `jobs` change only agent state and are always allowed; starting a job
passes the `bash` checks.

Role write scopes:

| Role | May write | Runs non-read-only commands |
|---|---|---|
| `project-manager` | `to-create/generated/**` | no |
| `back-end` | `server/**`, `contracts/**`, `migrations/**` | yes |
| `front-end` | `web/**`, `frontend/**`, `contracts/**` | yes |
| `testing` | `tests/**`, `reports/**` | yes |
| `god-mode` | nothing | no |
| `reviewer` | `reports/reviews/**` | no |
| `security` | `reports/security/**` | yes |
| `devops` | `infra/**` | yes |

Rules have the form `tool(pattern)`: `bash(cargo test*)` matches commands by
prefix glob, `edit(src/**)` matches paths, `web_fetch(docs.rs)` or
`web_fetch(*.github.com)` matches the URL's host, and a bare `read` matches
every call to that tool. Add them with `--allow`, `/allow`, or `a` in the
permission dialog. They last for the session.

This gate is defense in depth and a usable standalone policy. It does not
replace `harness-policy` when the agent runs under the control plane, and it
is not an OS sandbox: an allowed command runs with the user's privileges.

## Configuration files

Global files live in the agent dir (`~/.ohmyfave/agent` by default):

| File | Purpose |
|---|---|
| `settings.json` | Defaults (see below). |
| `models.json` | Extra providers and models, merged over the built-ins. |
| `auth.json` | API keys when the env var is not set: `{"anthropic": "sk-…"}` or `{"anthropic": {"type": "api_key", "key": "sk-…"}}`. Keep it `chmod 600`. |
| `AGENTS.md` | Global instructions added to every system prompt. |
| `skills/<name>/SKILL.md`, `prompts/<name>.md` | Skills and prompt templates. |
| `agents/<name>.md` | Subagent definitions for the `task` tool (see [Subagents](#subagents)). |
| `sessions/` | Session files, one folder per working directory. |

A project can add `.ohmyfave/settings.json`, `.ohmyfave/skills/`,
`.ohmyfave/prompts/` and `.ohmyfave/agents/`. Project settings come with the
repository, so they may only make `permissionMode` stricter, and
`allowedDirs` and `shellPath` are read from the global file only.
`--no-approve` ignores the project folder entirely.

`settings.json` keys (camelCase, all optional):

```json
{
  "defaultProvider": "anthropic",
  "defaultModel": "claude-sonnet-4-5",
  "defaultThinkingLevel": "off",
  "permissionMode": "ask",
  "maxTurns": 200,
  "compaction": { "enabled": true, "reserveTokens": 16384, "keepRecentTokens": 20000 },
  "retry": { "enabled": true, "maxRetries": 3, "baseDelayMs": 2000, "maxDelayMs": 60000 },
  "steeringMode": "one-at-a-time",
  "followUpMode": "one-at-a-time",
  "shellPath": null,
  "allowedDirs": [],
  "showThinking": true,
  "subagents": { "enabled": true, "maxParallel": 4, "maxTurns": 40 }
}
```

`models.json` (Pi's shape):

```json
{
  "providers": {
    "lmstudio": {
      "baseUrl": "http://127.0.0.1:1234/v1",
      "api": "openai-completions",
      "models": [{ "id": "qwen2.5-coder-32b", "contextWindow": 32768, "maxTokens": 8192 }]
    }
  }
}
```

Built-in providers and key variables: `anthropic` (`ANTHROPIC_API_KEY`),
`openai` (`OPENAI_API_KEY`), `openrouter` (`OPENROUTER_API_KEY`), `google`
(`GEMINI_API_KEY`), `groq` (`GROQ_API_KEY`), `xai` (`XAI_API_KEY`), `deepseek`
(`DEEPSEEK_API_KEY`), `mistral` (`MISTRAL_API_KEY`), `cerebras`
(`CEREBRAS_API_KEY`), and `ollama` (local, no key). Run `--list-models` for
the model table.

Context files: `AGENTS.md` (or `CLAUDE.md` when there is no `AGENTS.md`) from
the agent dir and from each folder between the git root and the working
directory.

## Sessions and compaction

Sessions are Pi v3 JSONL files: a header line, then entries linked by
`id`/`parentId`, so one file holds a tree. `/branch <n>` continues from before
user message *n* in the same file; `/fork [n]` copies the path into a new
file; `/tree` shows the tree; `/export` writes Markdown.

When context tokens exceed `contextWindow - reserveTokens`, the agent
summarizes older messages with the current model and keeps about
`keepRecentTokens` of recent context verbatim. It never splits a tool call
from its result. The summary carries the list of files read and modified
forward through later compactions. If the model call fails, an offline
summary is used instead.

## RPC mode

`--mode rpc` implements Pi's JSONL protocol: one JSON object per line, split
only on `\n`. Commands may carry an `id`; the matching
`{"type":"response","command":…,"success":…}` repeats it. Session events
(`agent_start` … `agent_settled`) stream without ids.

Commands: `prompt` (with `streamingBehavior: "steer" | "followUp"` while
running), `steer`, `follow_up`, `abort`, `abort_retry`, `abort_bash`, `bash`,
`clear_queue`, `get_state`, `get_messages`, `get_entries`, `get_tree`,
`get_fork_messages`, `get_session_stats`, `get_last_assistant_text`,
`get_commands`, `get_available_models`, `get_available_thinking_levels`,
`set_model`, `cycle_model`, `set_thinking_level`, `cycle_thinking_level`,
`set_steering_mode`, `set_follow_up_mode`, `set_permission_mode`,
`set_auto_compaction`, `set_auto_retry`, `set_session_name`, `compact`,
`new_session`, `switch_session`, `fork`, `clone`, `export_markdown`,
`export_html` (writes Markdown; see the parity table), and
`extension_ui_response`.

Commands that change the model, session or settings return an error while a
run is active; send `abort` or wait for `agent_settled`.

Events: `agent_start`, `turn_start`, `message_start`, `message_update`
(carrying `text_delta`, `thinking_delta`, `toolcall_*` and similar
sub-events), `message_end`, `tool_execution_start|update|end`,
`permission_request`, `permission_resolved`, `queue_update`,
`auto_retry_start|end`, `auto_compaction_start|end`, `notice`, `turn_end`,
`agent_end`, `agent_settled`, plus `bash_execution_update` for the `bash`
command.

Approvals: a call that needs approval is sent as
`{"type":"extension_ui_request","id":…,"method":"select","title":"Allow write?","options":["Allow once","Allow always (write(**))","Deny"],"message":…}`.
Answer with `{"type":"extension_ui_response","id":…,"value":"Allow once"}` (or
`"confirmed": true`). With `--approve-tools` calls that would ask are approved
automatically.

`tests/rpc_conformance.rs` starts the real binary with the same flags and
environment as `PiLaunchConfig::isolated_real_pi` and checks the handshake,
prompt and event sequence, steering, approvals over `extension_ui_request`,
and error responses.

## Pi parity

Compared with Pi Coding Agent 0.85.1 as used by OhMyFAVE.

| Pi feature | Status | Notes |
|---|---|---|
| Interactive TUI, print mode, JSON event mode | Ported | Own ratatui design; same keys where Pi has them. |
| RPC JSONL protocol | Ported | Command and event names as above; conformance-tested against the binary. |
| Anthropic Messages (streaming, thinking, prompt caching) | Ported | Tested against a loopback server only. |
| OpenAI-compatible Chat Completions | Ported | OpenAI, OpenRouter, Google, Groq, xAI, DeepSeek, Mistral, Cerebras, Ollama, custom `models.json`. |
| OpenAI Responses API, Google native API, Bedrock, Vertex | Not ported | Google goes through its OpenAI-compatible endpoint. |
| OAuth subscription login (Claude Pro/Max, ChatGPT, Copilot) | Not ported | API keys only (env or `auth.json`). |
| Built-in tools `read`, `write`, `edit`, `bash`, `grep`, `find`, `ls` | Ported | Plus `todo`, `apply_patch`, background `bash` jobs with `jobs`, `web_fetch` and `task`. |
| Subagents | Extended | Pi has none built in; `task` with `explore`, `general`, role and file-defined agents, never wider than the caller. |
| Permission prompts | Extended | Pi has none by default; this agent has modes, roles, rules and a shell risk classifier. |
| Steering and follow-up queues, abort, auto-retry | Ported | |
| Session tree, resume, branch, fork, name | Ported | Same v3 JSONL format. |
| Compaction (auto and `/compact`) | Ported | Plus an offline summary fallback. |
| `AGENTS.md` / `CLAUDE.md`, skills, prompt templates | Ported | |
| HTML export, `/share` (gist) | Not ported | `export_html` writes Markdown; no upload. |
| TypeScript extensions and custom tools | Not ported | `--no-extensions` is accepted and ignored. |
| Themes | Not ported | One built-in palette, shared with the GUI terminal. |
| Pi packages | Not ported | |
| MCP inside Pi | Not ported | In OhMyFAVE, MCP stays in `harness-mcp`. |
| Image input | Partial | `read` returns images to the model; no image paste in the TUI. |
| Hotkey configuration | Not ported | Fixed key map. |

## Operator guide

**Run it standalone on a repository.** Start in `ask` mode. Use `--role` when
the agent should stay inside one part of the tree. Switch to `auto-edit` once
you trust the task and want to review only commands. Use `plan` to explore
without changes.

**Run it non-interactively** (CI, scripts). Use `-p` or `--mode json` with
explicit `--allow` rules for the commands the job needs, for example
`--allow "bash(cargo test*)" --allow "edit(src/**)"`. Avoid `--approve-tools`
outside disposable environments.

**Use it in place of Pi.** Point the client at `ohmyfave-agent --mode rpc`
with the same flags. Answer `extension_ui_request` records, or pass
`--approve-tools` if the client enforces its own policy (as the control plane
does through `harness-policy`).

**Credentials.** Keys come from the provider's env var, then `auth.json`.
Variables whose names look like secrets (`*_API_KEY`, `*_TOKEN`, `*SECRET*`,
`*PASSWORD*`, …) are removed from `bash` child environments, and their values
are redacted from tool output.

**Sessions** are plain JSONL under `<agent-dir>/sessions/`. They contain the
full conversation and tool output, so treat them as sensitive. Use
`--no-session` for throwaway runs.

**Troubleshooting.**
- The TUI says the scripted model is active: no provider key was found. Set
  one or pass `--model`.
- A call is denied: the reason is shown in the tool card and sent to the
  model. Check `/mode`, `/role` and `/rules`.
- Garbled colors: try `OHMYFAVE_256COLOR=1`.
- `Shift+Enter` sends instead of adding a line: the terminal does not report it
  distinctly; use `Alt+Enter`, `Ctrl+J` or a trailing `\`.

## Tests

```sh
source scripts/ram-cargo-env.sh
cargo test -p harness-agent --offline
cargo clippy -p harness-agent --all-targets --offline -- -D warnings
```

The suite runs offline: the scripted provider drives the agent loop, the
HTTP providers are tested against a loopback server, the RPC test starts the
real binary, and the TUI tests render to ratatui's `TestBackend` with golden
snapshots in `src/tui/snapshots/` (regenerate with
`OHMYFAVE_UPDATE_SNAPSHOTS=1`).

Not verified: calls to live model APIs (no keys on the build host), so
subagents have only run against the scripted model; and Windows (the `bash`
tool's and background jobs' process-group handling is Unix-specific; other
platforms fall back to `taskkill /T` on the direct child's tree).
`web_fetch` was checked once against `https://example.com/` (HTTP 200); the
unit tests use a loopback server.
