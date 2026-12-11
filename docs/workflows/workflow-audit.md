# OhMyFAVE Native Workflow System Audit (`PW-001`)

**Audited Pi Pin:** `@earendil-works/pi-coding-agent@0.85.1` (`dist/` inspected directly)  
**Baseline Commit:** `c9d2745` (`HEAD` after Phase-1 `H-001`..`H-040` and Phase-2 `RT-001`..`RT-023`)

## 1. Pinned Pi `0.85.1` Command, UI, and RPC Capabilities

| API / Mechanism | Verified Location in `pi-coding-agent@0.85.1` | Status & Semantics |
|---|---|---|
| `pi.registerCommand(name, { description, getArgumentCompletions, handler })` | `dist/core/extensions/types.d.ts:891-947`, `loader.js:246-253` | Native synchronous/startup registration with collision renaming (`name:N`) if duplicate extension commands collide (`runner.js:446-473`). |
| `pi.getCommands()` / RPC `get_commands` | `types.d.ts:1001`, `rpc-types.d.ts:134-147` | Returns all registered `extension`, `prompt`, and `skill` slash commands cleanly without invoking any LLM call. |
| Built-in Slash Commands (`BUILTIN_SLASH_COMMANDS`) | `dist/core/slash-commands.js:2-26` | 23 reserved commands: `settings`, `model`, `tree`, `thinking`, `scoped-models`, `export`, `import`, `share`, `copy`, `name`, `session`, `changelog`, `hotkeys`, `fork`, `clone`, `trust`, `login`, `logout`, `new`, `compact`, `resume`, `reload`, `quit`. **Zero collisions** with `WF-01`..`WF-15` (`onboard`, `plan`, `feature`, `implement`, `debug`, `test`, `review`, `review-loop`, `optimize`, `refactor`, `audit`, `design`, `sync-project`, `release`, `document`), aliases (`fix`, `ship`), or control commands (`workflows`, `workflow-status`, `workflow-resume`, `workflow-cancel`). |
| Interactive Startup & Run UI Hooks | `types.d.ts:100-136, 965-975`, `runner.js:425` | `ctx.ui.setHeader`, `ctx.ui.setWidget`, `ctx.ui.setStatus`, `ctx.ui.select`, `ctx.ui.input`, `ctx.ui.setEditorText`, `pi.sendMessage`, `ctx.ui.notify` all supported in TUI mode; headless/RPC supports `select`/`confirm`/`input`/`editor` over `extension_ui_request`/`response` and rejects `custom` UI component factories (`rpc_adapter` + `UiPromptModal`). |

**Upstream Patch Verdict:** No fork or patch of `pi-coding-agent@0.85.1` is required (`Level A + Workflow Extension Hooks`). All workflow validation, scheduling, RBAC, approvals, and state live in Rust.

## 2. Reusable Harness Components Mapped

| Component | Existing Crate / Path | Reused For |
|---|---|---|
| Roles, Capabilities, Globs, Domain Types | `crates/harness-core/src/{role,domain,ids}.rs` | `Role`, `Capability`, `Ticket`, `PlanRevision`, `ApprovalRecord`, `VerificationResult`, `Sha256Digest` |
| Deny-by-Default RBAC, `PhaseProfile`, `Redactor` | `crates/harness-policy/src/{engine,phases,profiles,redact}.rs` | Effective role checks, phase capability subsetting, secret scrubbing, protected paths |
| SQLite Store & Content-Addressed Artifacts | `crates/harness-store/src/{sqlite,artifacts}.rs` | Plan/ticket/approval/gate persistence & SHA-256 artifact registry |
| Isolated Git Worktrees, `FsBroker`, `CommandBroker` | `crates/harness-workspace/src/{worktree,fs_broker,command_broker}.rs` | Safe workspace file/patch execution and argv command profiles |
| PM Planning, DAG Scheduler, CompletionGate, QA, God Mode | `crates/harness-workflow/src/{intake,pm,plan,scheduler,completion,verification,god_mode,integration,report}.rs` | Plan validation/approval, DAG batching, SHA-bound QA verification, SHA-256 `CompletionGate`, repair tracking |
| GitHub Mock/Sync & Outbox | `crates/harness-github/src/lib.rs` | `/sync-project` dry-run preview & idempotent sync reconciliation |
| Pi Gateway, Normalizer, Bridge | `crates/harness-pi/src/{factory,rpc,protocol,runtime_hooks}.rs`, `pi-bridge/src/harness-bridge.ts` | Authenticated localhost gateway, native `registerCommand` dispatch, live Pi UI header/widget |
| OhMyFAVE TUI & CLI | `crates/harness-cli/src/{cli.rs,tui/{mod,read_model,views}.rs}` | Responsive startup catalog, `/` completion, live timeline, approve/resume/cancel controls |

## 3. Existing Gaps Closed by PW Backlog

1. **`WorkflowCatalog` & Bundled Recipes (`PW-002`, `PW-005`–`PW-008`, `PW-011`–`PW-013`):** Previous harness had low-level `TemplateRegistry` (3 plan templates) and low-level runners, but no canonical bundled 15-workflow TOML catalog or end-to-end executable recipes (`onboard`, `debug`, `review`, `review-loop`, `optimize`, `refactor`, `audit`, `design`, `release`, `document`, etc.).
2. **Native Pi Slash Commands & Workflow Gateway (`PW-003`, `PW-004`):** `harness-bridge.ts` registered only 4 dynamic control tools and no slash commands; `GatewayHttpServer` lacked `/workflows/*` dispatch/status/resume/cancel/approve endpoints; `NativeWorkflowEngine` adds idempotent run state & monotonic events.
3. **Interactive Pi Execution Gap (`PW-009`, `PW-010`):** `launch_interactive_pi` used `InteractiveMcpBackend` preview stubs instead of `FsBroker` + `LiveRuntimeHooks` + `WorkflowGatewayHooks`, and TUI Launcher lacked the live bundled Engineering Workflows startup panel.
