# ADR-0005: OhMyFAVE Desktop GUI (Antigravity-style Editor + Agent Manager)

- **Status:** Accepted
- **Date:** 2026-12-18
- **Scope:** New `gui/` package. Extends ADR-0001 (Pi integration) and ADR-0004 (runtime specialization). No change to Rust crates.

## Context

The operator asked for a desktop GUI modeled on Google Antigravity: a VS Code-style **Editor** surface plus an **Agent Manager** ("mission control") surface, exposing every `ohmyfave` feature in an easier form. Constraints from the operator:

1. Forking VS Code is allowed but not required ("you can fork vscode and improvise").
2. Avoid Rust commands that grow disk usage (`cargo check/build/test/clippy` create multi-GB `target/` directories). One `cargo test --workspace` run on this host produced an 8.2 GB `target/`.
3. Structured commits with frequent pushes to `dev/emkaxacdotid`.

`REQUIREMENTS.MD` lists a web/desktop UI as optional later scope ("TypeScript only if justified"). `AGENTS.MD` forbids duplicating policy, scheduling or state authority outside Rust. `PIAGENTRUNTIMEMODIFY.MD` deferred GUI work during the runtime phase; this ADR opens a new, operator-requested phase and keeps the TUI intact.

## Alternatives considered

| Option | Fidelity to VS Code / Antigravity | Disk and build cost | Security / authority | Verdict |
|---|---|---|---|---|
| A. Full `code-oss` fork | Highest | Clone and `yarn` install are several GB; full builds take a long time | Huge surface to keep patched | Rejected: conflicts with constraint 2 and with "no premature framework" |
| B. Rust GUI (Tauri, egui) | Low unless rebuilt from scratch | Needs `cargo build` (multi-GB `target/`) | Could link crates directly | Rejected: conflicts with constraint 2 |
| C. Electron shell + VS Code's own components (Monaco editor, xterm.js terminal, codicons) + Preact UI, driving the existing `ohmyfave --json` CLI | High: same editor, terminal and icon set as VS Code | About 170 MB `node_modules` plus a lazily downloaded Electron runtime; zero Rust compilation | Rust stays the only authority; GUI is a client | **Chosen** |
| D. Browser-only web app | Same as C minus desktop integration | Smallest | Same as C | Kept as a mode of C (`npm start`) |

## Decision

Build `gui/` as option C, with option D available from the same code:

- **Control plane boundary.** Every mutation goes through the installed `ohmyfave` binary with `--json`, spawned with an argv array (no shell). The GUI never writes `.harness-state/`. Rust keeps all policy, approval, workflow, and state authority. GUI-side validation (ID slugs, roles, digests) is an early rejection layer that mirrors `harness-core::ids`; the CLI re-validates.
- **Read model.** For lists the CLI does not expose (runs, plan revisions, tickets, tool events), the server opens `.harness-state/harness.db` with `node:sqlite` in read-only mode, the same way the TUI read model reads the store. No writes, no schema changes.
- **Argument safety.** Flag values use `--flag=value`, positional IDs must match `^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}$` (no leading `-`), and free text (workflow briefs) goes after a literal `--`. `--confirm-operator` is only added when the request carries `confirm: true` from an explicit confirmation dialog that shows the exact digest.
- **Surfaces.** Editor view (activity bar, explorer, Monaco tabs, source control, bottom panel with terminal/output/problems, agent side panel) and Agent Manager (inbox, agents, workflows, runs, plans + DAG, templates, approvals, context and tools, GitHub, doctor and audit). `Ctrl+Shift+M` toggles surfaces, as in Antigravity.
- **Terminals.** `node-pty` + xterm.js. Three kinds: shell, the `ohmyfave tui` launcher, and an agent terminal that opens the TUI preselected on a role and launches guarded Pi (the TUI's own `Enter` path, so Pi isolation flags and the per-session gateway are unchanged).
- **Desktop shell.** Electron with `contextIsolation`, `sandbox`, no `nodeIntegration`, a minimal preload (folder picker only), navigation and new-window blocking, and all permission requests denied.

## Security model

The local HTTP/WebSocket server is the new trust boundary.

- Binds `127.0.0.1` on a random port only.
- A 256-bit random token is generated per launch and required on every `/api/*` call (`Authorization: Bearer`). WebSockets must authenticate in their first message and must present a matching `Origin`. Tokens never go into environment variables, so terminals and agents cannot read them from `env`.
- `Host` header must be the loopback address and port (DNS-rebinding defense). No CORS headers are sent, so cross-origin scripts cannot read responses or send the custom header without a failing preflight.
- Strict Content-Security-Policy, `X-Content-Type-Options: nosniff`, `frame-ancestors 'none'`.
- File API is confined to the opened workspace after `realpath` resolution (symlink escapes rejected). Writes to `.git/`, `.harness-state/` and `.harness/` are refused. Reads are size-capped.
- The `ohmyfave` binary path is launch configuration only (`--ohmyfave-bin` / `OHMYFAVE_BIN`), never settable over HTTP.
- Markdown from artifacts and reports is rendered with raw HTML escaped.
- Same-user local processes are out of scope as attackers (they can already read the user's files and process memory); the sandboxed agent processes launched by the harness are not given the token.

## Consequences

- GUI features track CLI features. Lists that need new data rely on the SQLite schema; queries tolerate missing tables and report "not initialized".
- The interactive Pi session is a real PTY. Live LLM prompting is still credential-gated exactly as in the TUI and CLI.
- The TUI-only offline guarded-session preview (`o` key) is reached through the embedded TUI terminal rather than a new CLI command, which would need a Rust change and a rebuild.

## Rollback

`gui/` is self-contained. Removing the directory and the README link removes the feature with no effect on the Rust workspace, the TUI, or stored state.
