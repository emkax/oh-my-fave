# OhMyFAVE Native Workflows — Operator Guide

This guide covers using the bundled native software engineering workflows directly inside **Pi Coding Agent (`0.85.1`)**, inside the **OhMyFAVE** `ratatui` TUI, and from the `ohmyfave` CLI.

## 1. Quickstart

- **Interactive TUI + Pi launcher:**
  ```sh
  ohmyfave
  ```
  - On the **1 Agent Launcher** tab, select your active role (`j`/`k`), browse the **Engineering Workflows** startup catalog, press `/` to open the interactive Slash Command & Workflow Palette, or press `Enter` to launch guarded interactive **Pi `0.85.1`**.
- **CLI parity (zero LLM tokens for catalog/inspect/deterministic runs):**
  ```sh
  ohmyfave workflows list
  ohmyfave workflows inspect plan
  ohmyfave workflows run /onboard --role god-mode --dir .
  ohmyfave workflows run /plan --role project-manager --dir . -- "Add health endpoint"
  ohmyfave workflows status
  ohmyfave workflows approve <run-id> --role project-manager --dir .
  ohmyfave workflows resume <run-id> --role project-manager --dir .
  ohmyfave workflows cancel <run-id> --dir .
  ```

## 2. Architecture & Security Guarantees

1. **Single Authoritative Rust Control Plane (`NativeWorkflowEngine`):**
   - Whether invoked from Pi's native slash commands (`/plan`, `/review`, `/feature`, `/sync-project`, etc.), the TUI `/` palette, or `ohmyfave workflows run`, execution routes through `crates/harness-workflow/src/native/engine.rs`.
   - Pi's thin bridge (`pi-bridge/src/harness-bridge.ts`) handles only command registration (`pi.registerCommand`), autocomplete, and localhost HTTP forwarding using the ephemeral session bearer token (`HARNESS_SESSION_TOKEN`).
2. **Fail-Closed RBAC & Filesystem Confinement:**
   - Every workflow checks `eligible_roles` in Rust before starting or resuming.
   - Workspace MCP calls are served by `WorkspaceFsBackend` over `harness_workspace::FsBroker`, enforcing `DefaultPolicyEngine` capabilities and `resolve_confined_path`.
   - Path traversal (`..`) and shell meta-syntax in workflow arguments are rejected fail-closed by `validate_workflow_args`.
3. **Explicit Approval Gates & Revision-Bound Resumption:**
   - `/plan`, `/feature`, and `/sync-project` pause in `waiting_approval` until an operator approves (`ohmyfave workflows approve <run-id>`, `/workflow-approve <run-id>` in TUI, or gateway `/workflows/approve`).
   - `/resume` verifies Git `HEAD` and workspace dirty-tree fingerprint before continuing, blocking safely if the workspace drifted.
4. **External Side-Effect Boundaries:**
   - `/sync-project` produces `SYNC-PREVIEW.json` first, pauses for explicit approval, and executes idempotently via `MockGitHubAdapter` + SQLite outbox without live network calls unless explicitly configured.
   - `/release` (`/ship`) checks clean revision, QA gate evidence on the target `HEAD` SHA, and security findings (`Ready` vs `NotReady`) without pushing tags or deploying.

## 3. Rollback / Opt-Out

To disable bundled workflow slash registration while preserving all OhMyFAVE role isolation, policy checks, MCP gateway rules, and secret redaction:

```sh
ohmyfave --workflows-mode disabled doctor
ohmyfave --workflows-mode disabled
```

Or via environment variable:

```sh
OHMYFAVE_WORKFLOWS_MODE=disabled ohmyfave
```

When disabled:
- Existing durable workflow state under `.harness-state/` is preserved untouched.
- `HARNESS_WORKFLOW_CATALOG_PATH` is omitted and `/workflows/*` gateway endpoints are deactivated on Pi launch.
- Standard Pi chat and OhMyFAVE runtime guardrails continue to function normally.
