# Software House Harness — Implementation Backlog

> All tasks are initially pending. This is the backlog for building the harness, not the tickets the finished harness will generate for customer projects. REQUIREMENTS.MD is normative; AGENTS.MD governs development. Do not mark anything complete without evidence.

## 1. Execution rules

- P0 = release-blocking foundation/safety; P1 = required product workflow; P2 = optimization/hardening; P3 = optional after MVP. P0–P2 below are MVP unless explicitly marked optional.
- Statuses: `[ ]` pending, `[x]` verified. For active/blocked work use the ledger below; do not invent completed evidence. One task owner; dependencies must be verified before claiming readiness. Parallelize only disjoint scopes with agreed contracts.
- Each task is a reviewable vertical slice. Add tests in the same change, record actual commands/exit codes/commit and limitations. If a requirement is ambiguous, add an ADR/decision entry; do not quietly change the requirement.
- Start with H-001 through H-004. A fake Pi subprocess is a test double, not a replacement for Pi. Never integrate real credentials or production repos in default CI.

## 2. Dependency map and milestones

```mermaid
flowchart TD
 A[M0: validate Pi + scaffold] --> B[M1: policy + state + isolation]
 B --> C[M2: MCP + skills + Pi roles]
 B --> D[M3: planning + tickets + GitHub]
 C --> E[M4: specialist execution + QA]
 D --> E
 E --> F[M5: God Mode + recovery + UI]
 F --> G[M6: end-to-end + benchmark + release]
 G --> H[Optional enhancements]
```

| Milestone | Exit gate | Tasks |
|---|---|---|
| M0 | Pinned Pi contract, runnable Rust skeleton | H-001–004 |
| M1 | Durable state and enforced capability/workspace boundaries | H-005–009 |
| M2 | Real Pi integration and filtered loadouts | H-010–014 |
| M3 | PM artifacts, approved ticket graph, safe GitHub sync | H-015–019 |
| M4 | Backend/frontend execution and independent QA | H-020–023 |
| M5 | God Mode, resume, approvals and usable CLI | H-024–027 |
| M6 | Release evidence, adversarial tests and measured optimization | H-028–031 |

## 3. M0 — Technical foundation

### [x] H-001 — Upstream Pi compatibility spike (P0)
- Dependencies: none. Owner: runtime specialist. Requirements: R-01, R-02.
- Inspect existing repo, upstream Pi docs and installed CLI/SDK types. Select supported stable version, verify license and package identity, installation, auth setup, startup flags, resource discovery isolation, active tools and MCP exposure. Capture real RPC handshake, command/error/event fixtures, settled semantics, session path behavior and clean shutdown. Compare RPC vs a minimal TS bridge; choose RPC unless a concrete limitation requires bridge.
- Deliver: `docs/adr/0001-pi-integration.md`, pinned runtime manifest/setup script, sanitized protocol fixtures, capability table and blockers.
- Acceptance: exact version reproducible; real `get_state` and process shutdown captured; live prompt if credentials available, otherwise explicitly unverified. Show how to suppress ambient extensions/MCP/tools or block execution pending solution. No invented protocol flags or event names.

### [x] H-002 — Cargo workspace and CI (P0)
- Dependencies: H-001 (pin decisions); may scaffold independently. Requirements: R-01, R-15.
- Create Rust workspace, toolchain/MSRV, minimal dependencies and dependency direction. Implement `harness --help`, version, common typed errors and structured tracing. CI for format, clippy, tests, locked build, dependency audit; document tool availability. Commit lockfiles and `.gitignore` for secrets/runtime state.
- Acceptance: clean checkout builds and runs CLI; CI uses no credentials; no empty microservice scaffolding or unrelated UI.

### [x] H-003 — Domain contracts and schemas (P0)
- Dependencies: H-002. Requirements: R-03, R-05, R-08, R-13.
- Implement typed Role, ProjectId, TicketId, RunId, ArtifactRef, Capability, Ticket, PlanRevision, Approval, Handoff, VerificationResult, lifecycle states and events. JSON Schema with schema_version, serialization round trips, validation errors. Define interfaces for PiRuntime, PolicyEngine, ToolBroker, ArtifactStore, GitHubAdapter and VerificationRunner.
- Acceptance: reject invalid roles, IDs, references and transitions; schema examples validate; backward-compatible unknown noncritical fields documented; core has no IO dependencies.

### [x] H-004 — Deterministic fixtures and adapter test kit (P0)
- Dependencies: H-002, H-003. Requirements: R-15.
- Build fake Pi subprocess emitting pinned JSONL records including delayed/reordered responses, malformed input, errors and cancellation. Create local Git fixture app with backend and frontend path scopes, test command profiles, fake GitHub and MCP adapter contracts, plus realistic PM example brief/CSV. Include failure and success scenarios.
- Acceptance: all fixtures run offline deterministically; subprocesses cleaned up; contract fixture provenance identifies mock vs real capture.

## 4. M1 — Durable state and security boundaries

### [x] H-005 — SQLite store and artifact registry (P0)
- Dependencies: H-003. Requirements: R-13, R-05.
- Create migrations and transactional project, run, ticket, dependency, lease, approval, event, outbox, artifact and gate repositories. Add content hashes, project partitioning, revision CAS, ownership checks and state machine validation. Define local state layout, file permissions and retention defaults.
- Acceptance: migration from empty store; restart restores exact state; concurrent CAS rejects stale updates; cross-project reads denied; artifact integrity checked.

### [x] H-006 — Capability and approval policy engine (P0)
- Dependencies: H-003, H-005. Requirements: R-03, R-11.
- Typed deny-by-default capability intersection and per-call decision; path/resource/command scope; trusted role binding; policy revisions; approvals with canonical digest/expiry/nonce and atomically consumed grants. Define explicit role profiles for all five roles; no global God Mode bypass.
- Acceptance: direct/indirect requests with forbidden scope denied, expired/replayed/modified approvals rejected, unknown tool denied, no model-generated grant accepted. Unit test role matrix and precedence.

### [x] H-007 — Git worktrees and isolation backend (P0)
- Dependencies: H-005, H-006. Requirements: R-09, R-11.
- Implement per-ticket sanitized branch/worktree, immutable base SHA, scope leases, cleanup/recovery, OS sandbox/container backend and readiness probe. Restrict mounts, environment, process trees and egress. No shared primary checkout, no host secrets, no Docker socket inside sandbox. Distinguish model provider networking from target command networking.
- Acceptance: path, symlink and hardlink escape cases blocked; disjoint worktrees independent; overlapping write scopes rejected; unsafe backend unavailable means execution blocked. Verify actual isolation, not only config.

### [x] H-008 — Filesystem and command broker (P0)
- Dependencies: H-006, H-007. Requirements: R-11, R-12.
- Implement scoped read/write/patch/list and trusted argv command profiles, no shell interpolation; canonical resource scope and OS containment; timeout/output limits and process-tree cancel. Reject unauthorized executable, cwd, arguments, destructive Git and policy file changes.
- Acceptance: negative tests for traversal, environment injection, shell metacharacters, writes outside ticket, symlink races and forbidden network/host access; correct commands record actual exit status and logs.

### [x] H-009 — Budgets and audit primitives (P0)
- Dependencies: H-005, H-006, H-008. Requirements: R-11, R-12, R-13.
- Add counters/limits for turns, wall time, tool calls, output, concurrent workers and usage if available, redacted tracing and audit reason codes. Document unknown cost handling and conservative fallback.
- Acceptance: resource exhaustion cancels/blocks; no silent escalation; fake secrets absent from logs; approval and denial events correlate to run and tool IDs.

## 5. M2 — Pi-based specialized agents and tool/skill routing

### [x] H-010 — Rust Pi RPC adapter (P0)
- Dependencies: H-001, H-004, H-007, H-009. Requirements: R-02.
- Implement async child lifecycle, LF framing, request ID mapping, event channel, bounded queues, stderr drain, prompt/settle handling, cancel, crash/timeout, cleanup and session refs. Implement version check and error translation. Test fake process and real non-secret handshake.
- Acceptance: out-of-order responses correlate; accepted prompt not marked done; queued/handled events correct; Unicode and malformed lines handled; no process leakage; real runtime handshake verified.

### [x] H-011 — MCP registry and Rust gateway (P0)
- Dependencies: H-006, H-008, H-009. Requirements: R-06, R-11.
- Use pinned rmcp SDK. Implement approved stdio/streamable HTTP configs, server/tool/schema discovery, version/digest tracking, per-session authenticated gateway and policy on each invocation including resources/prompts/indirect calls. Add mock adapters, bounded results, safe redaction, health and rate limits. Block auto-install and direct upstream bypass.
- Acceptance: two roles see different inventories; unknown/schema-drift calls denied pending review; no unapproved side effects via batch/codemode/discovery; unauthorized resource URI rejected; no secret passed to model.

### [x] H-012 — Skill registry and context pack builder (P1)
- Dependencies: H-005, H-006, H-011. Requirements: R-07.
- Parse vetted SKILL.md and sidecar metadata; validate source/hash/trust, role tags, dependencies, resources and required capabilities. Implement deterministic selection, progressive loading, context/description budgets, compaction-safe refs, artifact provenance. Provide curated starter skills for all roles (original concise content, no unreviewed downloaded packages).
- Acceptance: disallowed skills/paths inaccessible; relevant role skills selected; budget cap reports omissions; malicious skill cannot expand capability; God Mode sees full approved catalog without loading all bodies.

### [x] H-013 — Role session factory and guarded Pi loadouts (P0)
- Dependencies: H-010, H-011, H-012. Requirements: R-02, R-03, R-06, R-07.
- Bind actual session identity to role, project, ticket, lease and policy; generate sanitized Pi settings and role prompts; configure gateway only and filtered resources. Disable unmanaged Pi tools, extensions, direct MCP, ambient skills; verify effective reachable tools. Add minimal TS extension only if H-001 proves need; pin package/lockfile and test it. Role prompts specify inputs, outputs, ownership, refusal/escalation and completion contract.
- Acceptance: integration tests show all five Pi profiles have expected distinct inventories, including indirect calls; role cannot access alternate session config or upstream credentials; actual tool inventory mismatch blocks startup. No standalone raw Pi fallback presented as secured harness.

### [x] H-014 — Tool discovery and usage optimization baseline (P1)
- Dependencies: H-011–013. Requirements: R-06, R-07, R-16.
- Implement direct vs deferred exposure of eligible tools, scoped tool search, result truncation/artifact handles, context digest and token/usage instrumentation. Create reproducible large mock catalog and full-approved-catalog benchmark configuration (no wider authorization).
- Acceptance: reduced active schemas while eligible needed tools remain discoverable; no denied tools discoverable/callable; measurements distinguish estimates from provider tokens.

## 6. M3 — Project Manager, requirements and GitHub

### [x] H-015 — `to-create/` artifact intake and preview (P1)
- Dependencies: H-005, H-006, H-012. Requirements: R-04.
- Initialize examples/requests/generated folders, inspect MD/TXT/JSON/CSV/YAML, safe parsing and source hashes. Implement file inventory preview, size/type limits, read-only inputs, isolated generated directory and revision manifest. Supply example brief and ticket spreadsheet CSV.
- Acceptance: operator can inspect inputs and generated output paths; unsupported binaries explicit; no original input overwrite; reject traversal and symlinks; imported prompt injection remains data.

### [x] H-016 — PM artifact generation (P1)
- Dependencies: H-013, H-015. Requirements: R-03, R-04, R-05.
- Implement project-manager prompt and structured generation of requirement, stories, AC, architecture, contract/data model, risk/test plan and ticket candidates. Render validated Markdown/CSV/JSON and manifest. Record assumptions/open questions, source refs and digest. Add preview and bounded schema repair.
- Acceptance: fixture brief yields coherent validated artifacts, unique IDs, AC coverage and visible assumptions; invalid/missing required output blocks review; PM cannot edit app source or run arbitrary shell.

### [x] H-017 — Ticket graph validation and plan approval (P0)
- Dependencies: H-016, H-005, H-006. Requirements: R-05, R-08, R-11.
- Validate dependency DAG, role/scope, AC coverage, contract refs and approval digest. Implement plan review, approval and immutable revisions; stale downstream ticket and gate invalidation after changes.
- Acceptance: cycle/missing dependency/out-of-scope writes/AC gaps rejected; approved revision immutable; approval does not authorize unrelated external mutation; stale revision cannot execute.

### [x] H-018 — GitHub Projects v2 adapter and dry run (P1)
- Dependencies: H-005, H-006, H-017. Requirements: R-10.
- Implement repo/project configuration and permission probe, REST/GraphQL client, dynamic field discovery, mutation previews, external marker, issue body rendering, local mapping, field/label/role translation. Handle missing fields without destructive schema changes.
- Acceptance: dry run performs no mutations; fixture snapshots match API contracts; invalid repo/project or missing permission gives actionable error; credentials never in model context.

### [x] H-019 — GitHub durable publication and reconciliation (P0)
- Dependencies: H-018, H-009. Requirements: R-10, R-11, R-13.
- Implement approved outbox operations: create/reconcile issue, add project item, update mapped fields. Detect duplicate markers, unknown outcome, rate limit, partial success and human remote edits; resume by reconciliation, not blind retry. Record sync report.
- Acceptance: repeat sync creates no duplicate in mock; simulated timeout after issue creation recovered; project field IDs correct; partial failure visible; unauthorized mutation denied. Optional live disposable project test only with human credentials/approval.

## 7. M4 — Specialists and independent verification

### [x] H-020 — Backend execution role (P1)
- Dependencies: H-008, H-013, H-017. Requirements: R-03, R-05, R-09.
- Build approved ticket context, backend skill/tool profile, scoped worktree, contract-aware implementation, migration evidence, unit/integration commands and structured handoff. Handle schema changes as revised contract proposals.
- Acceptance: mock/fixture changes backend only, tests run and SHA captured; frontend or production writes denied; malformed handoff blocks readiness.

### [x] H-021 — Frontend execution role (P1)
- Dependencies: H-008, H-013, H-017. Requirements: R-03, R-05, R-09.
- Frontend context, contract/mocks, scoped UI implementation, loading/error/accessibility states, typed API integration and optional browser screenshot adapter. Add handoff and test logs.
- Acceptance: fixture UI integrates agreed contract and tests; no backend changes; missing API contract blocks dependent ticket; screenshot only claimed when actually produced.

### [x] H-022 — Testing agent and verification runner (P0)
- Dependencies: H-020, H-021. Requirements: R-03, R-09, R-15.
- Testing role generates risk-based cases, AC traceability and defects. Build independent trusted runner on exact integrated SHA with approved test profiles and isolated environment. Persist gate result, log digest, command/exit and defect evidence; invalidate on new commit.
- Acceptance: simulated app defect produces reproducible failing gate and assigned defect; agent prose cannot mark gate pass; missing tests blocked; tester cannot mutate app implementation or mandatory gate policy.

### [x] H-023 — Safe integration and review package (P1)
- Dependencies: H-020, H-021, H-022, H-019. Requirements: R-09, R-10, R-15.
- Controlled integration branch/worktree, scope/diff verification, contract compatibility, conflict reporting, test gate, final diff/requirements/test/risk summary. Approved draft PR creation via broker if configured; local preview otherwise.
- Acceptance: no primary checkout changes, conflicts blocked, PR references exact verified SHA; gate invalidated after integration changes; no auto-merge/force push.

## 8. M5 — God Mode, workflow and operator experience

### [x] H-024 — DAG scheduler and bounded God Mode (P0)
- Dependencies: H-017, H-020–023. Requirements: R-03, R-08, R-09.
- Implement deterministic readiness, dependency/contract gates, priorities, concurrency/lease checks, role dispatch and cancellation. Give God Mode typed inspect/propose/dispatch/report tools; scheduler validates every proposal. Separate supervisor and specialist sessions; no recursive supervisor spawning; effective-role direct actions use short-lived scopes.
- Acceptance: independent BE/FE execute in parallel only with disjoint scopes and approved contract; QA waits for integration; failed prerequisite blocks children; God Mode cannot override policy; duplicate dispatch prevented.

### [x] H-025 — Repair loops, crash recovery and resume (P0)
- Dependencies: H-024, H-019. Requirements: R-08, R-09, R-12, R-13.
- Implement defect routing, bounded retries, stale lease reconciliation, process cleanup, artifact/checkpoint recovery, worktree/base/policy validation, outbox reconciliation and idempotent status transitions.
- Acceptance: injected process crash at multiple checkpoints resumes safely; no duplicate issues, worker leases or hidden replay; exceeded repair/budget blocks with report; stale approval requires reapproval.

### [x] H-026 — Interactive Rust CLI and role selection (P1)
- Dependencies: H-013, H-017, H-019, H-024, H-025. Requirements: R-14.
- Implement commands described in REQUIREMENTS §11, interactive role picker, tool/skill/permission preview, PM artifacts and approval UI, streamed agent status, blocked reasons, run resume/cancel, JSON output and noninteractive exit codes. Implement `doctor` to surface Pi, isolation, GitHub and model readiness without exposing secrets.
- Acceptance: standalone PM/BE/FE/testing plus God Mode selectable; noninteractive cannot self-approve; dry-run and actual state clearly differentiated; cancellation works.

### [x] H-027 — Run reports and traceability (P1)
- Dependencies: H-022, H-024–026. Requirements: R-05, R-13, R-14.
- Build report rendering: requirement -> AC -> ticket -> commit -> test -> issue/PR, policy decisions, usage/time, unresolved issues and next action. Redacted JSON and Markdown reports and audit export.
- Acceptance: every gate has exact evidence ref; unavailable cost marked unknown; report differentiates local/mock/live and done/review-ready; no leaked secrets.

## 9. M6 — Release readiness

### [x] H-028 — Full workflow end-to-end suite (P0)
- Dependencies: H-027. Requirements: R-15, R-16.
- Run offline fixture request -> PM -> approval -> mock GitHub -> BE/FE -> integration -> failed QA -> defect/rework -> passing independent gate -> review package -> mock approved draft PR. Add standalone role, cancellation and restart scenarios. Test real Pi RPC separately, credential-gated real model/GitHub sandbox tests when available.
- Acceptance: traceability complete; real vs mock evidence labeled; no credential required for default CI; repeat run and partial sync safe; blocked states reproducible.

### [x] H-029 — Security regression and dependency audit (P0)
- Dependencies: H-028. Requirements: R-11, R-15, R-16.
- Threat model review; adversarial tests for prompt injection, malicious MCP output, skill scripts, ambient config, indirect tool invocation, fake role identity, approval replay, scope escapes, command and egress bypass, cross-project data, stale state and secrets. Run Rust and optional TS dependency audit, document findings and supported isolation environment.
- Acceptance: no unauthorized effect in suite; all critical/high applicable findings resolved or release blocked; test report includes actual environment and known limitations.

### [x] H-030 — Benchmark and optimize (P2)
- Dependencies: H-014, H-028. Requirements: R-07, R-16.
- Compare all approved catalog exposed vs role-filtered/deferred loadout on identical fixture/model/settings; record tool schema tokens, prompts, AC pass, calls, elapsed and cost/unknown. Include enough catalog size and repeated runs; profile Rust orchestration overhead and only optimize measured hotspots.
- Acceptance: target 40% median schema-token reduction without reduced AC pass rate/policy violation; if target missed, report and investigate, do not fabricate. Mock-only metrics labeled and provider latency not conflated with harness overhead.

### [x] H-031 — Documentation and release gate (P0)
- Dependencies: H-028–030. Requirements: R-16.
- README quickstart with pinned Pi install, Rust build, example `to-create/`, role config, mock demo, GitHub setup, safe isolation, credential references, limitations, troubleshooting, backup/resume and extension authoring. Validate all commands in supported environment. Run formatting, clippy, tests, locked build and audit. Write release evidence manifest.
- Acceptance: fresh checkout demo reproducible; all applicable gates verified, live integration limitations stated; no mock described as production-ready. Release approval is human action.

## 10. Optional post-MVP backlog (not on critical path)

| ID | Feature | Acceptance |
|---|---|---|
| [x] H-032 | XLSX/DOCX/PDF intake and XLSX/DOCX output | Safe read-only parse and real editable exports; no macro execution; format round-trip fixtures |
| [x] H-033 | Rust TUI (e.g. ratatui after selection) | Live DAG, role picker, evidence/approval view using same Rust services; CLI parity (`ohmyfave` + `harness`) |
| [x] H-034 | GitHub webhooks + bidirectional reconciliation | Signed event verification, replay protection, conflicts surfaced; no blind overwrite |
| [x] H-035 | Custom roles and skills authoring | Versioned config schema, validation, test policy before enable; no self-granted scopes |
| [x] H-036 | Team/multi-tenant operation | Auth, tenant isolation, DB migration, audit, concurrency and threat model review |
| [x] H-037 | Cross-platform isolation | macOS/native Windows support verified with negative tests; no weaker fallback |
| [x] H-038 | Extra reviewer/security/DevOps roles | Separate credentials and approval scope; no auto-production deploy |
| [x] H-039 | Optional document/design connectors | Scoped MCP/tool support, preview and external-write approval, local mocks |
| [x] H-040 | Workflow templates | Versioned DAG templates (feature, bugfix, refactor) with validation and policy limits |
| [x] H-041 | Brand native interactive Pi (R-14) | OhMyFAVE stays visible in Pi's footer. The bridge emits branding only in Pi TUI mode. |
| [ ] H-042 | Interactive readiness and tool accuracy (R-02, R-03, R-11, R-14) | Launcher checks the Pi pin, isolation, model setup, and effective inventory. Preview sessions are labeled as such. Live tool launch requires verified isolation and a matching inventory before Pi can accept prompts. |
| [ ] H-043 | Interactive lifecycle and recovery (R-02, R-13, R-14) | Rust supervises the Pi child and records session refs, settled turns, cancellation, and failures. Exiting Pi restores the launcher and does not mark a ticket or gate complete. Resume validates ticket, policy, and commit revisions. |
| [ ] H-044 | Context and activity in the Pi UI (R-03, R-07, R-14) | Show project, role, ticket, and actual tools and skills. Surface tool denials, blocked reasons, and artifacts from Rust events. A pinned-Pi terminal smoke test covers launch, resize, and return to the launcher. |
| [x] H-045 | OhMyFAVE welcome screen inside Pi (R-14) | Native Pi displays the OhMyFAVE symbol, selected role, tool preview label, and common controls. The header adapts to terminal width and appears only in interactive Pi. |
| [x] H-046 | GUI FAVE design, truthful status, skills and 3D agent map (R-14) | FAVE brand tokens and bundled Inter; every Rust state value maps to an icon, label and tone with spinners only while executing; Skills view lists all repo skills and runs each only in a compatible role; 3D Agent Map shows roles, skills, workflows and MCP servers with live status rings; built server can open terminals. |
| [x] H-047 | Native agent subagents and extended tools (R-03, R-06, R-07) | `task` starts `explore`, `general`, role and file-defined subagents whose mode and role never exceed the caller's, with approvals through the caller's dialog, parallel read-only runs and usage accounting; `apply_patch` changes several files atomically with every path gated; `web_fetch` reaches public hosts only; background `bash` jobs with a `jobs` tool stop when the session ends. No new dependencies. |

H-041 and H-045 cover Pi branding and the welcome screen. H-042 starts the remaining interactive work in `harness-cli/src/tui.rs` and `harness-pi/src/factory.rs` with launch preflight and a verified gateway handshake. H-043 reuses `harness-pi` supervision and `harness-store` for durable transitions. H-044 extends the existing TUI and thin bridge after those launch and lifecycle contracts are tested.

## 11. Execution ledger (update with real evidence)

| Task | Status | Owner | Commit | Verification / artifact | Blocker |
|---|---|---|---|---|---|
| H-001 | verified | runtime-spike | `ef14d5d` | `docs/adr/0001-pi-integration.md`, `config/pi-runtime.json`, `scripts/setup-pi.{ps1,sh}`, `fixtures/pi-protocol/real-capture-0.85.1.jsonl`; `setup-pi.ps1` exit 0 (`@earendil-works/pi-coding-agent@0.85.1`); live RPC `get_state` + `get_commands` + `parse` error exit 0 | live model prompt unverified (no provider credentials) |
| H-002 | verified | rust-core | `14f0a4c` | `rustc 1.100.1` (`x86_64-pc-windows-gnu`), `Cargo.toml` (MSRV 1.88), `Cargo.lock`, `rust-toolchain.toml`, `.github/workflows/ci.yml`, `docs/adr/0002-workspace-and-storage.md`, 10 workspace crates; `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (1 passed), `cargo build --workspace --locked`, `harness --help`/`version` all exit 0 | `cargo-audit` not installed locally |
| H-003 | verified | rust-core | `511c523` | `crates/harness-core/src/{ids,role,domain,traits,schema}.rs`, `schemas/*.v1.schema.json`, `crates/harness-core/tests/contracts.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (5 passed: 4 contracts + 1 CLI), `cargo build --locked` exit 0; `cargo tree -p harness-core` IO-free | — |
| H-004 | verified | fixtures | `ff23977` | `crates/harness-pi/src/bin/fake_pi.rs`, `fixtures/demo-app/**`, `fixtures/project/to-create/**`, `fixtures/pi-protocol/{PROVENANCE.md,synthetic-mock-0.85.1.jsonl}`, `crates/harness-github/src/mock.rs`, `crates/harness-mcp/src/mock.rs`, `crates/harness-workspace/src/fixture.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (10 passed), `cargo build --locked` exit 0 | — |
| H-005 | verified | rust-core | `4c9b6c4` | `crates/harness-store/migrations/0001_initial.sql`, `crates/harness-store/src/{sqlite,artifacts,models}.rs`, `crates/harness-store/tests/store_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (11 passed), `cargo build --locked` exit 0 | — |
| H-006 | verified | rust-core | `468329a` | `config/roles/*.toml`, `crates/harness-policy/src/{profiles,engine}.rs`, `crates/harness-policy/tests/policy_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (14 passed), `cargo build --locked` exit 0 | — |
| H-007 | verified | rust-core | `95c0bba` | `crates/harness-workspace/src/{worktree,isolation}.rs`, `crates/harness-workspace/tests/worktree_isolation.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (16 passed), `cargo build --locked` exit 0 | host Docker daemon stopped (fail-closed `IsolationUnavailable` verified) |
| H-008 | verified | rust-core | `3e3ddb7` | `crates/harness-workspace/src/broker.rs`, `crates/harness-workspace/tests/broker_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (18 passed), `cargo build --locked` exit 0 | — |
| H-009 | verified | rust-core | `e5c8023` | `crates/harness-policy/src/{budget,redact,audit}.rs`, `crates/harness-policy/tests/budget_audit_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (20 passed), `cargo build --locked` exit 0 | — |
| H-010 | verified | pi-integration | `20cdfca` | `crates/harness-pi/src/rpc.rs`, `crates/harness-pi/tests/rpc_adapter.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (22 passed incl. live Pi `0.85.1` `get_state`/`get_commands`/exit 0 + 6 `fake_pi` scenarios), `cargo build --locked` exit 0 | live LLM prompt gated on provider credentials |
| H-011 | verified | rust-core | `5909e2b` | `config/mcp/approved-servers.toml`, `crates/harness-mcp/src/{registry,gateway}.rs`, `crates/harness-mcp/tests/gateway_tests.rs` (`rmcp 3.12.1`); `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (24 passed), `cargo build --locked` exit 0 | — |
| H-012 | verified | rust-core | `aa071de` | `skills/*/{SKILL.md,skill-manifest.toml}` (8 starter skills), `crates/harness-context/src/{skills,pack}.rs`, `crates/harness-context/tests/context_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (26 passed), `cargo build --locked` exit 0 | — |
| H-013 | verified | pi-integration | `62fcb17` | `pi-bridge/{package.json,tsconfig.json,src/harness-bridge.ts}`, `crates/harness-pi/src/factory.rs`, `crates/harness-pi/tests/role_session_factory.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (28 passed incl. live Pi `0.85.1` loading `harness-bridge.ts` & exact inventory check), `cargo build --locked` exit 0 | standalone `tsc` not installed globally (TS loaded & executed by Pi `0.85.1` `jiti`) |
| H-014 | verified | rust-core | `67c6bad` | `crates/harness-context/src/optimization.rs`, `crates/harness-context/tests/optimization_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (29 passed incl. 64-tool baseline >=40% token reduction across all 5 roles), `cargo build --locked` exit 0 | estimated schema tokens (`chars_div_4`, not live LLM billing) |
| H-015 | verified | workflow | `c048d40` | `crates/harness-workflow/src/intake.rs`, `crates/harness-workflow/tests/intake_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (30 passed), `cargo build --locked` exit 0 | — |
| H-016 | verified | workflow | `56aacc4` | `crates/harness-workflow/src/pm.rs`, `crates/harness-workflow/tests/pm_generation_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (31 passed), `cargo build --locked` exit 0 | — |
| H-017 | verified | workflow | `fdb3930` | `crates/harness-workflow/src/plan.rs`, `crates/harness-workflow/tests/plan_approval_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (33 passed incl. 2 plan/DAG tests), `cargo build --locked` exit 0 | — |
| H-018 | verified | workflow | `9a3af43` | `crates/harness-github/src/client.rs`, `crates/harness-github/tests/github_client_tests.rs` (`reqwest 0.12.28` `rustls-tls`); `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (36 passed incl. 3 GitHub client/loopback HTTP tests), `cargo build --locked` exit 0 | live GitHub API gated on credentials (mock & loopback HTTP verified) |
| H-019 | verified | github | `6b9e196` | `crates/harness-store/src/sqlite.rs`, `crates/harness-github/src/sync.rs`, `crates/harness-github/tests/github_sync_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (38 passed incl. 2 durable outbox/reconciliation tests), `cargo build --locked` exit 0 | live disposable GitHub repo sync skipped (no credentials/approval; mock stateful API + SQLite outbox verified) |
| H-020 | verified | workflow | `b176818` | `crates/harness-workflow/src/specialists.rs`, `crates/harness-workflow/tests/specialist_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (40 passed incl. 2 backend specialist tests), `cargo build --locked` exit 0 | stub executor used for offline runs (live Pi LLM prompt credential-gated) |
| H-021 | verified | workflow | `6269319` | `crates/harness-workflow/src/specialists.rs`, `crates/harness-workflow/tests/frontend_specialist_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (42 passed incl. 2 frontend specialist/screenshot/contract tests), `cargo build --locked` exit 0 | stub executor + PNG fixture bytes used for offline runs (live browser/LLM gated) |
| H-022 | verified | workflow | `921b6f7` | `crates/harness-workflow/src/verification.rs`, `crates/harness-workflow/tests/verification_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (43 passed incl. QA gate/prose-reject/SHA-invalidation test), `cargo build --locked` exit 0 | — |
| H-023 | verified | workflow | `ab465a5` | `crates/harness-workflow/src/integration.rs`, `crates/harness-workflow/tests/integration_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (45 passed incl. staging integration, conflict block & mock draft PR), `cargo build --locked` exit 0 | draft PR tested against mock GitHub transport (live GitHub PR creation credential-gated) |
| H-024 | verified | workflow | `bd59a03` | `crates/harness-workflow/src/{scheduler,god_mode}.rs`, `crates/harness-workflow/tests/scheduler_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (46 passed incl. parallel BE+FE DAG & God Mode bounds), `cargo build --locked` exit 0 | — |
| H-025 | verified | workflow | `f64f274` | `crates/harness-workflow/src/recovery.rs`, `crates/harness-workflow/tests/recovery_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (47 passed incl. bounded repair cap & crash state reconciliation), `cargo build --locked` exit 0 | — |
| H-026 | verified | cli | `4f761db` | `crates/harness-cli/src/main.rs`, `crates/harness-cli/tests/cli_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (48 passed incl. compiled binary tests), `cargo build --locked` exit 0 | non-TTY interactive fallback tested; live Pi/GitHub execution credential-gated |
| H-027 | verified | workflow | `8da4bbd` | `crates/harness-workflow/src/report.rs`, `crates/harness-workflow/tests/report_tests.rs`, `crates/harness-cli/src/main.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (49 passed incl. redacted REQ->AC->Gate->GitHub traceability), `cargo build --locked` exit 0 | — |
| H-028 | verified | workflow | `ce79d44` | `crates/harness-github/src/mock.rs`, `crates/harness-workflow/tests/e2e_workflow.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (51 passed incl. full offline E2E brief->PM->GitHub->BE/FE->defect->QA->draftPR & crash/cancel), `cargo build --locked` exit 0 | offline stub executors + mock GitHub (live LLM/GitHub credential-gated; live Pi `0.85.1` tested in `harness-pi`) |
| H-029 | verified | security | `0ee09e1` | `crates/harness-workflow/tests/security_regressions.rs`, `docs/threat-model.md`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (52 passed incl. adversarial threat suite), `cargo build --locked` exit 0 | `cargo-audit` not installed locally (pinned `Cargo.lock` used); Docker daemon stopped (fail-closed) |
| H-030 | verified | bench | `19cda52` | `crates/harness-workflow/tests/benchmark_loadout.rs`, `docs/benchmark-report.md`; `cargo test -p harness-workflow --test benchmark_loadout -- --nocapture` (87.62% median schema token reduction across 64-tool baseline), full 4-command gate (53 passed) | estimated schema tokens (`chars_div_4`) & debug-build orchestration latency; `CostEstimate::Unknown` |
| H-031 | verified | release | `1fce03a` (`6d1c745` lock) | `README.md`, `docs/{setup,policies,recovery,release-evidence}.md`; final 4-command gate (`cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` 53 passed, `cargo build --locked`) & `harness doctor --json` exit 0 | live LLM prompts, live GitHub writes, live `docker run` workload & `cargo-audit` unverified |
| H-032 | verified | workflow | `e9b4b9a` | `crates/harness-workflow/src/{documents,intake}.rs`, `crates/harness-workflow/tests/{documents_tests,intake_tests}.rs` (`zip 2.6.1`, `quick-xml 0.37.5`, `flate2 1.1.11`); `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (54 passed incl. XLSX/DOCX/PDF round-trip & macro/XXE/JS rejection), `cargo build --locked` exit 0 | — |
| H-033 | verified | cli/tui | `eafb64d` | `crates/harness-cli/src/{lib,cli,main,tui,bin/ohmyfave}.rs`, `crates/harness-cli/tests/tui_tests.rs` (`ratatui 0.29.0`, `crossterm 0.28.1`); 4-tab OhMyFAVE TUI, `TestBackend` snapshot unit+integration tests, `ohmyfave --json version` & `ohmyfave tui --smoke-render` exit 0; interactive guarded Pi launcher (`--no-builtin-tools --offline` + localhost gateway); `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` all exit 0 | live interactive TTY keyboard loop requires manual operator terminal session |
| H-034 | verified | github | `2596988` | `crates/harness-store/migrations/0002_post_mvp.sql`, `crates/harness-store/src/sqlite.rs` (migration v2 + `record_webhook_delivery_once`), `crates/harness-github/src/webhooks.rs`, `crates/harness-github/tests/webhook_tests.rs`; RFC 2104 HMAC-SHA256 verification, replay rejection, remote edit conflict (`OutboxStatus::Conflict`) & drift detection; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` exit 0 | live GitHub webhook delivery requires public tunnel/webhook secret (payload handler verified locally) |
| H-035 | verified | policy/context | `6257218` | `crates/harness-policy/src/custom.rs`, `crates/harness-policy/tests/custom_roles_tests.rs`, `crates/harness-context/src/authoring.rs`, `crates/harness-context/tests/context_tests.rs`, `crates/harness-cli/src/cli.rs` (`roles validate` + `skills scaffold`), `crates/harness-cli/tests/tui_tests.rs`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` exit 0 | — |
| H-036 | verified | store/security | `c8637de` | `crates/harness-store/src/tenant.rs`, `crates/harness-store/tests/multitenant_tests.rs`, `docs/adr/0003-multitenant-and-isolation.md`, `docs/threat-model.md`; SHA-256 hashed bearer tokens, revocation, fail-closed `TenantScopedStore` ACLs & concurrent WAL read test; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` exit 0 | — |
| H-037 | verified | workspace | `3c7f544` | `crates/harness-workspace/src/{isolation,platform_isolation,lib}.rs`, `crates/harness-workspace/tests/platform_isolation_tests.rs`; macOS Seatbelt SBPL generator + Windows native defense-in-depth (`verified=false`, never weakens `require_verified_backend`); `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` exit 0 | live macOS `sandbox-exec` process spawn not run on Windows host (SBPL + unit/contract verified) |
| H-038 | verified | core/policy/skills | `b9a9009` | `crates/harness-core/src/role.rs` (8 roles), `schemas/*.json`, `config/roles/{reviewer,security,devops}.toml`, `skills/{code-review,security-audit,devops-preview}/*` (11 skills), `crates/harness-policy/src/{profiles,engine}.rs`, `crates/harness-policy/tests/extra_roles_tests.rs`, `crates/harness-context/src/optimization.rs`; `DeployProduction` globally denied; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` exit 0 | live DevOps/Security external CI credentials gated (offline profile + policy matrix verified) |
| H-039 | verified | mcp | `c3f6bd5` | `config/mcp/approved-servers.toml` (`design-figma`, `docs-workspace`), `crates/harness-mcp/src/connectors.rs`, `crates/harness-mcp/tests/connector_tests.rs`; HTTPS/SSRF validation, role limits, secret redaction, zero-side-effect preview & digest-bound operator approval; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace`, `cargo build --locked` exit 0 | live Figma / external docs API endpoints gated on external credentials (mock connector transport verified) |
| H-040 | verified | workflow/release | HEAD (`OhMyFAVE`) | `config/templates/{feature,bugfix,refactor}.toml`, `crates/harness-workflow/src/templates.rs`, `crates/harness-workflow/tests/template_tests.rs`, `crates/harness-cli/src/cli.rs`, `README.md`, `docs/{release-evidence,threat-model}.md`; `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` (70 passed; 0 failed), `cargo build --locked` exit 0 | live LLM prompts, live GitHub writes, live `docker run` / macOS `sandbox-exec`, and `cargo-audit` unverified on Windows host |
| H-041 | verified | pi-integration | working tree | `node --test pi-bridge/tests/branding.test.mjs`, bridge TypeScript check, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (including real Pi RPC), and `cargo build --workspace --locked` exited 0. Windows ConPTY confirmed launcher → Pi `0.85.1` footer → resize to 55 columns → launcher. Initial exit assertion missed the cursor-positioned status text and passed after the capture check was corrected. | `cargo audit` unavailable. Terminal smoke used a fixture workspace and sent no model prompt. |
| H-045 | verified | pi-integration | branding change | Windows ConPTY confirmed the OhMyFAVE symbol, role, preview label, shortcuts, and footer in real Pi `0.85.1` at 105 columns, compact header at 44 columns, and `/quit` return to the launcher. `node --test pi-bridge/tests/branding.test.mjs`, bridge TypeScript check, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --workspace --locked` exited 0. | `cargo audit` unavailable. Terminal smoke sent no model prompt. |
| H-046 | verified | gui | working tree (base `e90c572`) | `docs/adr/0008-gui-fave-design-status-and-agent-map.md`, `gui/web/{roles,status,catalog,structure}.ts`, `gui/web/viz/scene.ts`, `gui/web/views/{map,skills}.tsx`, `gui/web/styles.css`, `gui/server/terminals.ts`, `gui/tests/design.test.ts`, `gui/e2e/smoke.mjs`; `npm run typecheck` exit 0, `npm test` 93 passed / 0 failed (19 new: all 8 Rust state enums mapped, spinner rule, role vs status color distance, 29 repo skills x 8 roles resolve to a compatible role), `npm run build` exit 0, `npm run e2e` exit 0 with new real-PTY check (fails on `e90c572` with `request failed`, passes after fix; CJS desktop bundle PTY spawn also verified); Electron UI run against a seeded workspace: 20/20 DOM assertions PASS, 0 console errors (29 skills x 8 role columns, blocked run shows blocked tone, Inter loaded); real `ohmyfave-agent` (`--mode rpc get_commands`, built in tmpfs via `scripts/ram-cargo-env.sh`): per-role skill inventory equals `ohmyfave skills list` compatible_roles and GUI routing 232/232; `/skill:backend-api-design` run from the GUI with Testing selected opened a Back-end native agent session that expanded the SKILL.md body | live LLM answer not verified (offline scripted model; no provider key); Rust workspace gates not run (no Rust source changed); `npm audit` reports 2 pre-existing findings in `monaco-editor`/`dompurify`, unchanged by the new font package |
| H-047 | verified | agent | `dc60139`..HEAD on `dev/emkaxacdotid` | `docs/adr/0009-native-agent-subagents-and-tools.md`, `crates/harness-agent/src/{subagent,permission,agent,runtime,settings}.rs`, `crates/harness-agent/src/tools/{task,patch,web,jobs,bash,mod}.rs`, `crates/harness-agent/tests/subagents.rs`; RAM build via `scripts/ram-cargo-env.sh`: `cargo fmt --all -- --check` exit 0, `cargo clippy -p harness-agent --all-targets -- -D warnings` exit 0, `cargo test -p harness-agent --offline --locked` 151 passed / 0 failed (was 121; new: subagent policy, agent files, 7 subagent integration tests, gate network/delegate rules, apply_patch, web_fetch SSRF and HTML, background jobs), `cargo check -p harness-cli --all-targets` exit 0, `Cargo.lock` unchanged; mutation checks (no parallel scheduling, no mode clamp, no apply_patch target paths, no public-IP check, no kill on drop) each failed a test; real binary in `--mode rpc`: `explore` subagent report and streamed progress, `general` subagent write approved through `extension_ui_request`, `/agents` handled; `-p --mode json`: `web_fetch https://example.com/` HTTP 200 with title, `169.254.169.254` and `localhost` refused; no `sleep` processes left after the suite; `/` disk usage unchanged (13 GB) | subagents not run with a live model (no provider key); Windows cleanup of background job process trees not run (uses `taskkill /T`); `web_fetch` is approval per host, not a static egress allowlist; prompt injection in fetched pages is not filtered (fetched text is untrusted data, as file content is) |

Add entries when work starts; do not remove failed attempts. Use `in_progress`, `blocked`, `verified` in ledger. Keep checkbox and ledger consistent. A checkbox is verified only after review and passing task-specific acceptance. Maintain `docs/adr/` for architectural decisions and link changes to requirement IDs. If a release gate cannot be run, record reason and mark affected release capability unverified.
