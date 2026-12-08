# Environment Setup & Pinned Runtime Guide

## 1. Prerequisites

- **Rust:** Stable Rust >= MSRV `1.88` (verified on `rustc 1.100.1` / `cargo 1.100.1` with `rustfmt` and `clippy`).
  - On Windows (`x86_64-pc-windows-gnu`), ensure MinGW64 `gcc.exe` (e.g., `C:\msys64\mingw64\bin`) and `%USERPROFILE%\.cargo\bin` are on `PATH`.
- **Git:** Standard `git` CLI with `worktree` support.
- **Node.js:** v22/v24+ (`node --test` used by `fixtures/demo-app` and executing pinned Pi `0.85.1`).
- **Pi Coding Agent:** Exact pinned version `@earendil-works/pi-coding-agent@0.85.1` verified in `config/pi-runtime.json`.

## 2. Installing & Verifying Pinned Pi (`0.85.1`)

Run the setup script from repository root:

- **Windows PowerShell:** `.\scripts\setup-pi.ps1`
- **Linux / macOS:** `./scripts/setup-pi.sh`

Then confirm runtime discovery without starting live paid prompts:

```sh
cargo test -p harness-pi --test rpc_adapter
cargo test -p harness-pi --test role_session_factory
```

## 3. Isolation Backends

`harness-workspace::IsolationProbe::probe()` checks in order:
1. Running Docker daemon (`docker info`) using hardened root-read-only container invocation (`--cap-drop=ALL`, `--security-opt=no-new-privileges`, `--network=none` by default).
2. Linux `bubblewrap` (`bwrap --version`).
3. Otherwise returns `IsolationKind::Unavailable`, causing `IsolationProbe::require_verified_backend()` to fail closed in production command execution.

Offline CI tests explicitly pass `ExecutionBoundary::TestFixtureOnly(...)`.

## 4. Credential Environment Variables (Live Mode Only)

Never place secrets in config files, repo fixtures, ticket bodies, or model context. When enabling live external integrations, supply environment variables externally:
- `GITHUB_TOKEN`: scoped GitHub PAT/token for Issues & Projects v2 (used by `harness github sync` without `--mock`).
- `ANTHROPIC_API_KEY` or `OPENAI_API_KEY`: LLM provider credentials for live Pi sessions.
