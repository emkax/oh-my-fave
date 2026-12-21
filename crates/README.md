# crates

Rust Cargo workspace crates forming the OhMyFAVE control plane, CLI/TUI, and native coding agent.

## Child Folders

- `harness-core/` — IO-free domain models, roles, traits, and JSON Schema contracts.
- `harness-store/` — SQLite durable state (migrations v1/v2), CAS transitions, artifacts, and tenant ACLs.
- `harness-policy/` — Deny-by-default RBAC, approvals, budgets, redaction, and custom roles.
- `harness-workspace/` — Git worktrees, exclusive leases, isolation probes, `FsBroker`, and `CommandBroker`.
- `harness-mcp/` — `rmcp` gateway, schema pinning, SSRF guards, and document/design connectors.
- `harness-context/` — Skill registry, context packs, manifests, tool-loadout optimization, and folder navigation (`structure.rs`).
- `harness-pi/` — Pinned Pi `0.85.1` RPC transport, session factory, and localhost gateway HTTP server.
- `harness-github/` — GitHub REST/GraphQL client, Project v2 outbox sync, and signed webhooks.
- `harness-workflow/` — Intake, PM artifacts, DAG scheduler, BE/FE/QA runners, recovery, reports, and native workflows.
- `harness-cli/` — Global `ohmyfave` / `harness` binaries and 6-tab `ratatui` TUI.
- [`harness-agent/`](harness-agent/README.md) — Standalone native Rust coding agent (`ohmyfave-agent`), multi-provider auth, and workspace map (`nav.rs`).
