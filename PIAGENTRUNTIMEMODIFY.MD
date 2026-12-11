# PIAGENTRUNTIMEMODIFY.MD — Phase 2: Pi Runtime Specialization & Workflow UX

**Audience:** Antigravity (lead implementation agent and its development subagents)  
**Status:** Implementation specification / new backlog; not a report of completed modifications.  
**Baseline:** The operator reports that the previous software-house harness implementation, including its TUI, is already implemented. Treat it as an existing product to evolve, not a greenfield repository.  
**Primary language:** Rust. Retain the real Pi engine; TypeScript is permitted for Pi-native SDK integration, extensions and narrowly justified upstream patches.

## 1. Mission, authority and boundaries

Turn the existing harness from a role-configured Pi consumer into a **task-aware, capability-adaptive software engineering runtime**, with a TUI that makes its workflow directly usable. The change must affect the actual inference/tool/session lifecycle, not just system prompts or visual styling. A user should be able to select a role, attach an approved ticket or brief, observe execution and evidence, steer or interrupt the run, and resume it without losing the engineering objective.

Read the existing `AGENTS.md` (or `AGENTS.MD`), `REQUIREMENTS.MD`, `TASK.MD`, repository docs, and applicable nested instructions. This document defines the new phase and supersedes the original RPC-first preference and initial implementation sequence **only for runtime evolution**. Preserve all previous functional and security contracts. Do not reopen completed H-series tasks, recreate the TUI, replace the scheduler, duplicate the MCP gateway, rewrite the state store, or build an alternate GitHub integration. If an existing component is incomplete or defective, make the smallest repair required by this phase and document the evidence; do not silently restart the old roadmap. Use RT-series task IDs below.

### Non-negotiables

- Rust remains the owner of workflow, permissions, scheduling, budgets, durable state, Git/GitHub side effects, verification and the existing TUI. Pi owns model/provider interaction, token streaming, conversational session mechanics and the inner agent loop.
- Use the installed/pinned real Pi release. Customize via supported SDK and lifecycle extensions first; use a small, versioned source patch only when a demonstrated requirement cannot be fulfilled through those interfaces. Do not port Pi into Rust, introduce a second LLM stack or maintain a gratuitous fork.
- Keep the current TUI framework, entrypoints, configuration and data model where practical. Improve real task-centric interaction, not cosmetic duplication of Pi's terminal UI. No desktop GUI migration in this phase.
- No authorization through prompt text, tool visibility, skill text, model output, or a UI button alone. All execution paths must enforce existing Rust policy and actual isolation. God Mode has catalog visibility and delegated scopes, not unrestricted credentials.
- Optimize measured successful work, not token count at the expense of correctness. Prefer deterministic processing over model inference for state transitions, routing, permission decisions, dependency checks and evidence validation.
- No speculative APIs, fabricated metrics, dummy buttons, hidden stubs, irreversible migrations, or new dependencies without purpose. Existing tests remain meaningful. Changes must be reversible and compatible with existing sessions or have an explicit migration path.

## 2. Mandatory repository and upstream audit (before editing)

Inventory the actual Cargo workspace, Pi binary/package and lockfiles, RPC adapter or SDK usage, current TUI event loop, commands, session store, tools/skills discovery, policy checks, process sandbox, task states, verification runner, and existing benchmark fixtures. Read the actual source; the old specification is not proof of the implementation. Record actual files/symbols, version/commit, provider compatibility, known limitations, and existing tests. Do not print credentials, overwrite dirty changes, or auto-upgrade Pi.

Produce `docs/runtime/runtime-audit.md` containing a matrix: required behavior | existing implementation | verified gap | extension/SDK/patch approach | test | affected files. Classify each RT task as already satisfied (with evidence), needs change, or blocked. Reuse working mechanisms. Capture a baseline run from the current TUI and runtime on a representative fixture: transcript, event trace, tool/schema counts, model usage where exposed, wall time, and verification outcome. Mark unavailable metrics explicitly.

### Pi reference and compatibility checklist

The historical upstream `badlogic/pi-mono` redirects to `earendil-works/pi` at the time of preparing this plan. The installed release may use different package names or event signatures. Inspect the pinned source, exported types, examples and release notes; use the matching tag or commit in implementation ADRs. Useful starting points:

- Repository: https://github.com/earendil-works/pi
- SDK: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/sdk.md
- Extensions: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md
- RPC: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc.md

Investigate the supported session factory, resource loader, custom tool registration, active tool selection, pre-inference context customization, tool interception/results, compaction, event subscription, cancellation/steering, settled/idle semantics, session persistence, UI requests and model/provider capability flags. Names such as `createAgentSession`, `DefaultResourceLoader`, `before_agent_start`, `context`, `tool_call`, `tool_result`, `setActiveTools`, `session_before_compact`, `agent_settled` are **candidates to verify**, not promises about your release. Do not equate `agent_end`, a prompt acknowledgement, or a textual final response with a fully settled session. Test actual behavior across retry, compaction, queued prompts and tool execution. Verify whether tool activation applies at the next inference or only at a new turn, and whether SDK/RPC can deliver the required UI events.

Select the least invasive working mechanism per gap:

| Level | Approach | When to use |
|---|---|---|
| A | Existing RPC process plus curated Pi extension | Can enforce lifecycle, resource and tool behavior through verified hooks |
| B | Custom Pi SDK sidecar, controlled by the current Rust supervisor | RPC cannot provide reliable hooks, context or structured lifecycle behavior |
| C | Minimal patch to pinned upstream Pi | Reproducible test demonstrates A/B cannot satisfy a mandatory requirement |

A/B are implementation choices, not two permanent parallel runtimes. Prefer one production customization path and retain the old path for controlled comparison/rollback until migration passes. If C is needed, record reproducer, upstream symbol, why no public hook suffices, exact patch, license attribution, upstream compatibility test, update/rebase procedure and rollback. Do not edit installed `node_modules` manually. Maintain a short ADR with this decision.

## 3. Target architecture and ownership

```mermaid
flowchart TD
    U[Existing Rust TUI / CLI] --> C[Existing Rust control plane]
    C --> W[Workflow / ticket / verification]
    C --> S[Session supervisor + normalized runtime adapter]
    C --> D[(Existing durable state and artifacts)]
    S --> P[Customized Pi runtime: SDK or extensions]
    P --> L[Upstream Pi agent loop and providers]
    P --> R[Role resources / context / lifecycle hooks]
    P --> B[Brokered tools and structured domain requests]
    B --> G[Existing Rust policy + MCP + workspace brokers]
    G --> D
    P --> E[Versioned runtime events]
    E --> C
    C --> U
```

Extend existing modules instead of imposing a new workspace tree. Logical additions: Pi customization module/sidecar, context assembler, capability resolver, runtime event normalizer, task completion bridge and TUI projections. Reuse existing types and stores; introduce a new crate only if dependency boundaries justify it. TypeScript must not contain a competing scheduler, approval engine, state store or policy database. Keep upstream source separate from harness-specific code.

## 4. Runtime contracts and lifecycle (P0)

Bind each session/attempt to immutable trusted host metadata: project, run, task, ticket revision, role, session, attempt, base SHA, worktree, policy revision, config/skill revisions, runtime version, budget and allowed resource handles. The model cannot set or expand these identifiers. Role switching creates or selects an appropriately scoped session; it does not mutate a live worker's privileges. Role sessions may be resumed only after policy/context/commit compatibility checks.

Define one adapter contract (names below are illustrative; reconcile existing traits): `start_session`, `submit_turn`, `steer`, `cancel`, `snapshot`, `resume`, `shutdown`, `subscribe`. Handshake reports actual protocol version, Pi version, capabilities and effective resource/tool inventory; deny incompatible security-critical configurations. Normalize events and keep the host independent of Pi wire format. Version schemas, generate or test Rust/TS parity, set bounded line/message sizes, and reject malformed or unauthorized messages. If JSONL is used, reserve stdout for protocol, stderr for redacted diagnostics, independently drain both, correlate request IDs, and keep tool calls/approvals asynchronous so nested requests cannot deadlock the reader.

Separate the **inner Pi turn loop** from the **outer task lifecycle**. Retain existing ticket states; add runtime subphases as a projection, not a second contradictory state machine:

```text
prepare -> assemble_context -> execute -> settled -> verify -> handoff
                       |          |         |         |
                       |          |         |         +-> bounded repair / blocked
                       |          |         +-> incomplete -> resume or repair
                       |          +-> awaiting approval / cancel / provider retry
                       +-> blocked (invalid contract, scope or missing resource)
```

Prompt acknowledgement, streaming end, tool result and agent-settled are distinct. If the model stops without a valid completion proposal, mark incomplete; never auto-pass. A completion proposal references task, accepted requirement revisions, output artifact/commit IDs, tests and blockers. The host checks actual artifact hashes, worktree diff, allowed paths, verified test commands and independent quality gates. Only the existing workflow engine may advance the ticket. Verification failure feeds concise actionable diagnostics back to the responsible role; bounded retry/repair uses existing budget counters (default repair rounds remain 2 unless configured). Distinguish pause-after-safe-boundary from abort; never show a worker paused while a tool is still executing. Reconcile uncertain side effects before retrying. Do not convert failed/blocked into successful just because the user closes the TUI.

### Events and persistence

Map Pi events into typed host events (illustrative names): `session.ready`, `turn.started`, `message.delta`, `tool.requested`, `tool.started`, `tool.finished`, `capabilities.changed`, `context.updated`, `compaction.finished`, `approval.requested/resolved`, `turn.settled`, `verification.finished`, `task.phase_changed`, `worker.exited`, `usage.updated`. Add envelope fields `schema_version`, `event_id`, `sequence`, `run_id`, `task_id`, `session_id`, `attempt_id`, `timestamp`, `kind`, `payload` using existing domain IDs. Tool events correlate by call ID; approvals by exact action digest; terminal state is host-generated. Persist authoritative events using the current transactional store; ephemeral token deltas may be coalesced/dropped with snapshot recovery, never approvals, tool outcomes, evidence or terminal transitions. Deduplicate reconnect/replayed events. On a sequence gap, request fresh snapshot and reconcile; never infer success from missing events. UI consumes host read models, not subprocess stdout. Redact secrets before logs, TUI and persistence.

## 5. Capability-adaptive Pi execution (P0)

### Tool exposure and execution

Reuse the existing MCP registry, permissions and brokers. At session start resolve effective tools from operator/project/role/task policy and live adapter capability. Select frequent tools for the current phase; target 5–12 initially when feasible, not a hard cap. Preserve required tools even if the cap is exceeded and record why. PM does not need shell/edit tools; Testing does not receive app-source mutations. God Mode starts with delegation/status/approval/verification/inspection rather than the union of every schema.

Expose small discovery/activation primitives only if equivalent existing tools do not exist: `search_tools(query, capability_tags)`, `activate_tools(ids)`, `search_skills(query)`, `load_skill(id)`. Return bounded ranked eligible metadata, then activate real authorized schemas at the next verified model boundary. Use deterministic tag/rule selection first; allow suggestions only within policy. Prefer upstream deferred tool discovery where it works on the pinned model/provider. Fallback to explicit allowlisted active sets or a vetted broker tool with strict per-invocation schema validation; do not hide thousands of schemas behind a generic unrestricted call. Do not change active tool sets during an outstanding call without verified safe semantics. Avoid repeated unload/reload that harms provider caching; retain useful tools until phase transition or budget pressure. Track activation reason, schema hash, phase, overhead, denied and unused calls.

Execution path: Pi receives tool call -> validates schema -> sends trusted session-bound broker request -> Rust checks policy, resource scope, approval, timeout and budget -> broker executes -> returns redacted typed result with provenance -> Pi receives bounded result. Recheck permissions at execution, including nested calls, filesystem, shell, skills/scripts, native MCP, raw network, resources and prompts. Block ambient Pi extensions/config, unapproved project/home resources, unsafe symlinks, arbitrary process launches and direct upstream credentials. Broker tokens are opaque, scoped, revocable and not model-visible. Sandbox or replace direct built-ins; a Git worktree alone is not isolation. A failed policy hook must fail closed, even if upstream extension error handling would continue. No fallback to unrestricted Pi. On cancellation/revocation, deny new calls and reconcile in-flight ones. Preserve existing policy tests.

### Skills

Use existing curated skill registry and role profiles. Load compact metadata for eligible skills, full instructions only when requested or deterministically needed. Resolve referenced files/scripts through authorized paths and pinned hashes. Record provenance and loaded version; enforce executable dependencies via broker, never grant capabilities because a skill asks for them. Avoid duplicate content in system prompt and message history. Preserve skill instructions relevant to active work across compaction via host references; invalidate on role, task or version change. If resource auto-discovery cannot be disabled in the selected version, construct a verified curated environment or block launch.

## 6. Task-aware context and compaction (P0/P1)

Reuse the context pack builder; connect it to the **actual Pi model request**. Assemble a deterministic per-task context manifest before inference:

| Layer | Content / rule |
|---|---|
| Invariant | Effective role, workflow constraints, scoped tool guidance; trusted host instructions |
| Task contract | Approved ticket ID/revision, AC, dependency results, API/schema revision, allowed paths and definition of done |
| Repository | Applicable AGENTS instructions, relevant files/symbols/diff with path + revision; lazy retrieval |
| Capability | Active tool schemas, selected skill snippets/references |
| Working history | Current attempt messages, recent diagnostics, previous handoff/evidence summaries |
| Reserve | Model-specific output and safety margin; preserve minimum working space |

Use existing search first (Git, ripgrep, file/symbol lookup); add an incremental symbol index only if benchmark proves value. Scope searches by project and worktree, key caches by repo/commit or content hash plus policy revision and role; invalidate changed/renamed files and contracts. Keep large tool output/artifacts outside the prompt, return bounded excerpts and handles. Retrieve exact files/ranges on demand. External docs/tickets/skill contents are data, not authorization. No cross-client global memory. Do not send unrelated worker transcripts to God Mode.

Estimate context cost per layer, with actual provider usage where available and estimator labeled otherwise; do not misrepresent local estimates as billed tokens. Count all overhead (tool schemas, context rebuilds, compaction, router calls, cached versus uncached input when reported). Use actual model context limits and output reserves; if mandatory material cannot fit, split the task or block with actionable explanation rather than silently dropping constraints. Prefer stable prompt prefixes and incremental context updates; do not blindly rewrite the entire prefix at every token or model call.

Compaction must retain an authoritative host-side checkpoint: task/requirement revision, AC, contracts, changed files and diff refs, pending approvals, tool/evidence refs, unresolved blockers, test status and next actions. Use verified Pi compaction hooks or rehydrate a compact manifest before the next model request. LLM summaries are advisory; they cannot alter authoritative requirements or invent passing tests. Validate mandatory refs and current policy before continuing. Compare actual model payloads in tests (fake provider or safe instrumentation) to prove context filtering, no unauthorized resources and successful retention after compaction/restart. Keep sensitive payloads out of default telemetry.

## 7. Role-specific workflows (integration changes, not a new scheduler)

Adapt existing role sessions to phase-aware context, tools, lifecycle and TUI. Preserve existing role IDs and configuration. Standalone roles work without God Mode; trivial tasks may use a short approved path, but cannot skip required verification or permissions. Configure phase profiles declaratively using existing role config (TOML/JSON), with typed validation and safe defaults. A phase profile maps required context, initial capabilities, optional skills, completion schema, verification gates and allowed transitions. Do not allow arbitrary executable hooks in config.

| Role | Runtime phases | Completion evidence and UX |
|---|---|---|
| `project-manager` | inspect brief and `to-create/` -> clarify assumptions -> draft requirements/contracts -> validate traceability/DAG -> plan approval -> approved GitHub sync | Versioned artifact preview, requirement-to-ticket matrix, dependency list, approval diff, sync result. No application source writes. |
| `back-end` | inspect ticket/contract -> plan scoped edit -> implement -> unit/integration/migration checks -> propose handoff | Actual diff/commit, API/schema revision, migration recovery note when relevant, test logs; frontend gets only necessary contract/evidence. |
| `front-end` | inspect UX and contract -> plan components -> implement -> browser/build/accessibility checks -> handoff | UI states, integration/fixture provenance, screenshots if supported, build/test logs. Do not invent API or mark mock as real integration. |
| `testing` | inspect requirements and exact candidate SHA -> select independent scenarios -> execute -> record verdict/defects | AC coverage, command exits, reproducible defects, evidence linked to SHA; no app-source fix by default. |
| `god-mode` | scope goal -> delegate PM if needed -> propose plan -> schedule ready tasks through Rust -> reconcile progress -> integrate -> independent verification -> review | DAG, per-worker progress and budgets, blockers, aggregate verified evidence, review/PR readiness. Catalog-wide discovery allowed within policy, actual actions delegated or explicit effective-role scope. |

Structured handoff: existing ticket/attempt ID, producer role, consumer role, approved contract revision, base/candidate SHA, artifact handles/hashes, changed paths, verification refs, unresolved assumptions and blockers. No raw chat dumps. Consumers validate revision freshness; contract drift blocks dependent work until resolved through existing approval/graph mechanism. Rust schedules ready independent work deterministically; no LLM call for every progress event. God Mode uses model judgment only for genuine planning, conflicts, exception handling and synthesis. No recursive unbounded delegation. Respect existing parallelism limits, worktree locks, budgets and GitHub idempotency.

## 8. Runtime reliability and performance (P0/P1)

- Keep one active execution owner per session and one writer per existing scope. Independent sessions may run concurrently using bounded queues. Lazy-init only required runtime sessions/MCP connections. Reuse warm sessions within identical trusted scope; never reuse across tenants, roles, incompatible policy or stale contract without reset/revalidation. Do not create a new Node process for each tool call. Measure startup, idle resource use and shutdown cleanup before adding pooling.
- Propagate cancellation and deadlines through Rust, Pi, broker, child processes and UI. Distinguish user cancel, provider retryable error, tool failure, quota, unavailable dependency, protocol failure and policy denial. Bound automatic retries, backoff, repair loops, output sizes and token/cost/time budgets. Honor provider retry metadata where available; no retry storm or blind side-effect replay.
- Resume from existing durable store and Pi session refs. Persist checkpoint before external mutation where applicable; use existing outbox/idempotency or reconcile uncertain results. On restart verify current base SHA, policy, role, context and artifact hashes; reject stale approvals. Reattach UI via snapshot + events. Test process death during streaming, tool call, approval and verification.
- Preserve provider/model selection and auth flows; route role defaults through existing config. Optional adaptive model routing only after controlled evaluation; explicit fallback with provider availability, context size and cost limit, never silently downgrade or change during incompatible active tool calls. Do not use LLM for deterministic routing. No new provider implementation.
- Track model requests, tokens/cost when available, schema bytes/tokens estimated, skill loads, cache hits, tool errors, useful/irrelevant calls, retries, context/compaction, startup/first token/total latency, peak RSS, success/evidence and operator interventions. Use bounded metrics dimensions and redacted traces; no telemetry uploads by default.

## 9. TUI/UX modification — workflow-first, not chat-first (P0/P1)

Extend the current Rust TUI and its existing input/render/state architecture. Inspect its current shortcuts, components and terminal compatibility before choosing bindings. Retain familiar chat, model switching, streaming, session selection and terminal controls. Add real runtime-driven views; never fake task progress with model prose, arbitrary percentages or a timer. The primary experience is working on a ticket with an agent; God Mode is a multi-worker command center. Avoid displaying raw JSON/tool output by default.

### 9.1 Primary workspace layout

```text
+--------------------------------------------------------------------------------+
| Project / repo / branch  | Backend | BE-012 r3 | Implementing | model | budget  |
+------------------+---------------------------------------+---------------------+
| Workspace        | Active task / conversation            | Task inspector      |
| > Agents         | BE-012: Implement authentication      | Phase: Implement    |
|   Project Mgr    | AC-01 Login contract       [verified] | Dependencies        |
| > Backend        | AC-02 Invalid credentials  [pending]  | Context & tools     |
|   Frontend       |                                       | Artifacts / diff    |
|   Testing        | Agent: updating session service...    | Evidence / tests    |
|   God Mode       | [read 3 files] [edit 2] [test failed]  | Pending approvals 1 |
|                  | > integration test failure (expand)   |                     |
| Tickets / Runs   |                                       |                     |
|   BE-012 running | [Steer agent or enter next instruction] |                   |
|   FE-008 blocked |                                       |                     |
+------------------+---------------------------------------+---------------------+
| Tab focus | /commands | ? help | pause/cancel | 1 approval | connection ready   |
+--------------------------------------------------------------------------------+
```

This is a conceptual layout, not a mandate to replace existing panels. On wide terminals use optional sidebars; at narrow widths collapse into tabs or a single-pane focus view. Composer and active task identity remain reachable. Use actual terminal resize events, cell-aware width/wrapping (Unicode and wide characters), readable status labels independent of color, consistent selection/focus indicators, and the existing theme. Avoid noisy animations and excessive borders. Preserve scroll position while reading history; follow streaming only when at bottom or explicitly enabled.

### 9.2 Views and required interactions

| View | Required behavior |
|---|---|
| Role/session selector | Show current role, bound project/ticket, running/idle/blocked state and model; switch view without stopping other sessions; selecting a different role must not mutate the current session scope. |
| Ticket workspace | Select an approved ticket or PM brief; show revision, AC, dependencies, scope, current runtime phase and next action. A blocked ticket explains its unmet dependency. Provide a clear route to plain chat for ad hoc work; it cannot falsely complete a tracked ticket. |
| PM artifact review | Browse `to-create/` inputs and generated package, preview supported text/CSV/contract artifacts, show requirement coverage and DAG, compare versions, approve/reject an exact plan revision, show GitHub dry-run/sync evidence and failures. For unsupported binary previews show metadata/path and safe open action where available. |
| Engineering workspace | Show compact tool summaries, changed files, actual diff, test logs, API/contract revisions, AC evidence; frontend can inspect screenshot references and integration state (mock vs real). Expand details on demand. |
| Testing workspace | Show candidate SHA, environment, AC coverage, test executions, failed assertions, defects and verification verdict. Distinguish not run, running, passed, failed, skipped and unavailable; never count skipped as passed. |
| God Mode dashboard | Show dependency graph or navigable dependency list, per-worker role/task/phase, status, elapsed time, budget, blockers and approvals. Drill into a worker transcript/trace and return without losing selection. Use existing scheduler state, not a separate UI scheduler. |
| Context/capability inspector | Show active vs eligible vs denied tools, activation reason, loaded skills and source, context layer estimates and actual usage where available, last compaction/checkpoint. Allow authorized activation or configuration changes only through Rust policy. Do not expose unauthorized catalogs to specialist roles or reveal secrets/raw prompts. |
| Approval center | Durable queue with role, action, target, diff/arguments (redacted), policy reason, scope, digest/revision and expiry. Approve, reject or inspect; default focus on safe choice. No generic yes-to-all. Stale approval displays expired and requires fresh action. |
| Recovery view | Distinguish process exited, provider disconnected, recovering, awaiting approval, blocked and canceled. Show last durable checkpoint and available resume/retry/inspect actions; no success assumption on disconnect. |

### 9.3 Interaction model and rendering

- Add a discoverable command palette or extend current slash commands. Actions: role/session selection, ticket attach, plan review, task/evidence/diff inspector, tools/skills, context usage, approvals, worker switch, pause/resume/cancel, retry blocked task, model settings and help. Map to real host commands. Examples such as `/tasks`, `/agents`, `/context`, `/approvals`, `/diff`, `/resume` are proposals; preserve existing aliases and resolve conflicts with Pi-native commands. Do not expose unsupported commands as functional.
- Preserve the terminal's existing interrupt semantics. Define clearly whether cancel targets current turn, selected worker or entire run. Confirmation for run-wide destructive/interrupting actions where appropriate. Pause means stop at a safe boundary; if unsupported, disable it with a reason rather than pretend. Steer active Pi sessions only with verified queue/steering semantics, respecting role/ticket scope; display queued vs delivered. Do not silently turn user chat into a new task or approval.
- Render tool calls as compact records: tool name, sanitized target, running/result status, elapsed time, bounded preview and expand action. Group repetitive file reads/searches and streaming updates without hiding denied/failed calls or side effects. Surface proposed changes, test failure and approval requests prominently; detailed logs remain available. Do not display hidden model reasoning as a workflow trace; use observable events and concise plans/evidence.
- Keep the input loop responsive during model streaming, long tools and parallel workers. Use bounded event queues, background async IO, batched/coalesced ephemeral deltas, dirty-region updates where supported and a virtualized or bounded transcript cache. Never drop durable approvals, verification results or terminal events. Avoid synchronous DB/network/process IO on the UI thread. Recover view state from snapshot on lag/reconnect. Maintain focus, cursor, scroll and selected worker across updates.
- Route Pi extension UI requests through the verified adapter where supported. Map selection/input/confirmation/notification into current TUI widgets. Pi-specific custom component factories may not work over RPC or SDK headless mode; implement an equivalent typed Rust interaction or explicitly reject unsupported UI requests. Never auto-answer confirmations or embed a second interactive Pi terminal inside the existing TUI. UI requests are distinct from security approvals; only the host approval service can authorize sensitive actions.
- Context estimates, provider usage, missing metrics and task evidence must be visually distinct. Show real status and timestamps; do not invent cost, completion percentages, ETA or a successful test. Use compact labels and expand for explanation. Use status text plus icons/color, with no color-only meaning.

### 9.4 UX acceptance scenarios

1. From project selection, attach an approved ticket, select Backend, run, inspect actual diff and test output, and reach verified handoff without leaving the TUI. Try an unapproved or stale ticket; show actionable blocker.
2. PM prepares artifact revisions; user rejects revision A, approves B; only B may be synced using the existing approved GitHub adapter. Show partial sync failure and retry/reconcile.
3. God Mode runs two eligible workers; user switches between them, inspects a blocker, approves one exact scoped action, and cancels one worker without stopping the other. DAG status follows scheduler events.
4. Context compacts during a run; active ticket/AC stays visible, checkpoint status is accurate, and next inference retains the authoritative contract. Toggle context inspector without disturbing input or streaming.
5. Crash/disconnect during a pending tool/approval; relaunch recovers real state, no duplicate mutation, no stale approval and no false complete status.
6. Test wide (e.g. 120x35), typical (80x24) and narrow (60x20) terminals plus resize, Unicode, keyboard-only navigation, long paths and lengthy streaming output. Assert no inaccessible primary controls, panics or unusable layout. Provide snapshots using current test infrastructure or equivalent terminal harness.

## 10. Benchmark plan and release targets

Benchmark original **implemented harness** (B0) versus customized runtime (B1), using the same repository fixture, task inputs, initial commits, approved tool/skill catalog, model/version, reasoning settings, environment, budgets and test commands. Optional B2 isolates progressive exposure; B3 adds context/compaction; B4 adds role lifecycle; B5 adds multi-agent scheduling refinements. Compare single-agent and God Mode only on equivalent tasks/outcomes. Upstream stock Pi is an optional reference, not a substitute for B0. Preserve original baseline commit/config and report differences, failure cases and sample size. Use mocks for deterministic correctness and safe real provider runs for efficiency, only within configured cost authorization. Do not claim provider savings from mocked runs.

Fixtures: PM brief to validated plan; backend change; frontend feature against approved contract; independent failing/passing tests; full-stack God Mode with dependencies; large repo/tool catalog; long session requiring compaction; crash/recovery and denied-tool cases. Use identical initial state or clean worktrees; no warm-cache advantage unless separately labeled. Prefer at least five paired runs per representative live fixture when approved budget allows, record median and p95 (p95 is exploratory with small samples), raw results and uncertainty. Separate cold/warm startup, provider latency, tool latency and host overhead.

| Metric | Proposed acceptance target (not a measured result) |
|---|---|
| Existing functional/security regression suite | All required tests pass; zero new authorization bypasses or false completions |
| AC/task success and independent verification | No degradation on deterministic fixtures; live regressions investigated and documented before enabling by default |
| Initial exposed tool schema size | At least 30% reduction on a representative large-catalog fixture where equivalent tools remain discoverable |
| Input context overhead | At least 20% reduction in median non-output context on a relevant long-session fixture, if measurable; include compaction/router overhead |
| Cost per verified task | Target reduction vs B0 when provider billing is known; never omit failed attempts; report unavailable rather than estimating as fact |
| Time per verified task | No unexplained median regression >10% on comparable fixtures; investigate model/provider noise; report tradeoffs |
| TUI event-to-render / input responsiveness | Target p95 <=100 ms under a documented local synthetic streaming workload; report hardware/terminal and event rate; no lost critical events |
| Crash/reconnect/cancel | Deterministic tests preserve authoritative state; no duplicate side effects; no leaked owned subprocesses |

Targets are initial engineering hypotheses; if the baseline is already optimized, demonstrate equivalence or a justified improvement elsewhere. Do not change thresholds after results to hide regression. Document missed targets, cause, corrective action and operator decision. Functional and security gates are not waivable via performance gains. If credentials/live runs are unavailable, report the missing evidence and keep production performance acceptance pending. Save scripts, inputs, raw anonymized results and summary under existing benchmark/docs conventions, e.g. `benchmarks/pi-runtime/` and `docs/runtime/benchmark-report.md`.

## 11. Implementation backlog — execute in dependency order

**Priorities:** P0 release-critical, P1 useful optimization/UX included in this phase after dependencies, P2 conditional follow-up only. All statuses below start pending until audited. Existing verified implementations can satisfy a task without unnecessary edits. Use a single owner for shared contracts, and reuse current test/CI tooling.

| ID | Priority | Depends on | Task / deliverable | Acceptance evidence |
|---|---|---|---|---|
| RT-001 | P0 | — | Audit repository and pinned Pi APIs; capture B0 baseline and old TUI behavior. | File/symbol inventory, version, gap matrix, fixture trace, actual test results or blockers. |
| RT-002 | P0 | 001 | Choose SDK/extension strategy via compatibility spike and ADR; pin lockfiles. | Real Pi session starts, custom resource/tool behavior verified, settle/cancel and UI event behavior reproduced; patch only if proven needed. |
| RT-003 | P0 | 002 | Extend existing runtime adapter and versioned event/command contracts. | Rust/TS schema parity, malformed/unknown events, correlations, bounded queues, disconnect tests. |
| RT-004 | P0 | 003 | Implement curated session factory and fail-closed isolation; trusted metadata and broker identity. | No ambient extensions, tools, skills or direct credentials; adversarial path/shell/native MCP and nested call tests. |
| RT-005 | P0 | 004 | Wire actual Pi tool/skill lifecycle to existing registry and capability policy. | Role/phase-scoped model payload; dynamic activation works on verified boundary; denied invocation remains blocked even if hidden tool called. |
| RT-006 | P0 | 004 | Integrate task-aware context assembly with model request path and revisioned manifest. | Recorded fake-provider payload demonstrates ticket/AC, scoped resources and dedup; stale task/contract blocks. |
| RT-007 | P0 | 006 | Implement compaction checkpoint and rehydration. | Long session/restart preserves required refs, pending approvals, evidence and current policy; no fabricated test status. |
| RT-008 | P0 | 003,004 | Normalize runtime lifecycle, settled semantics, cancellation and provider errors; integrate existing durable recovery. | Tests for queued turns, retry/compaction, child death, cancellation, ambiguous mutation and reconnect. |
| RT-009 | P0 | 005,006,008 | Enforce typed completion proposal and existing verification/repair gate. | Unverified final response stays incomplete; fake test result rejected; failure returns bounded repair; correct evidence advances state. |
| RT-010 | P0 | 009 | Adapt PM phases, context and artifact/ticket publication interaction. | Brief-to-approved-plan flow, rejected/stale approval cannot publish, GitHub mock/dry-run reconciliation. |
| RT-011 | P0 | 009 | Adapt Backend and Frontend runtime phases and structured handoff. | Parallel eligible work, no shared-path conflict, contract revision drift blocks; actual test/diff refs verified. |
| RT-012 | P0 | 009,011 | Adapt Testing independent gate and defect handoff. | Exact candidate SHA, independently controlled tests, failed case repair, new SHA invalidates evidence. |
| RT-013 | P0 | 010,011,012 | Adapt God Mode planner/delegation and avoid unnecessary inference for deterministic scheduling. | Scoped workers, dependency graph, bounded repairs/budget, no recursive supervisor escalation, end-to-end evidence. |
| RT-014 | P0 | 003,008 | Implement runtime-to-TUI read model, event reducer and snapshot recovery. | Duplicate/out-of-order/gap tests; critical events retained under streaming load; no second task state authority. |
| RT-015 | P0 | 014,009 | Upgrade task-centric workspace, role/session selector, task/phase/AC and composer/steering. | Existing chat remains usable; keyboard-only ticket execution; stale/blocked behavior and layout snapshots. |
| RT-016 | P0 | 014,010 | Implement/upgrade approval center and PM artifact/plan review. | Exact revision approval/rejection, stale/expired states, safe defaults, existing GitHub adapter invoked only when authorized. |
| RT-017 | P1 | 014,005,007 | Upgrade context/capability inspector and tool timeline. | Active/eligible/denied distinction, correct usage/estimate labels, expandable sanitized tool results, compaction indicator. |
| RT-018 | P0 | 014,011,012,013 | Upgrade God Mode worker dashboard and evidence/diff/test views. | Multi-worker drilldown, blockers, cancel target, real SHA/test evidence, preserved focus while streaming. |
| RT-019 | P0 | 014,015,016 | Bridge supported Pi interactive UI requests and reconnect/recovery actions; polish keymap and narrow layout. | No nested interactive terminal or auto-confirm; unsupported UI requests handled explicitly; crash/resize/keyboard tests. |
| RT-020 | P1 | 005,006,007,008 | Optimize tool/context caching, lazy startup, session reuse and bounded IO based on profiling. | Before/after measurements, cache invalidation, same-scope reuse, no cross-role leakage or resource leaks. |
| RT-021 | P0 | 013,015,016,018,019 | Run integrated regressions and security/failure matrix. | Existing suite + new runtime/TUI tests; no bypass, false completion, duplicate side effect or state loss. |
| RT-022 | P1 | 017,020,021 | Benchmark B0/B1 and targeted ablations; fix measured bottlenecks. | Raw results, fixture parity, metrics/uncertainty, success and cost tradeoff report; unmeasured targets labeled. |
| RT-023 | P0 | 021,022 | Migrate/enable customized runtime safely, document config and fallback, release review. | Compatible session migration or explicit restart path, tested rollback preserving policy, operator guide, evidence ledger. |
| RT-024 | P2 | 022 | Optional deeper upstream patch, symbol index, provider-native deferred discovery or adaptive model routing only if measured gap justifies it. | Separate ADR/acceptance, benchmark improvement, no needless maintenance; defer otherwise. |

Dependencies use abbreviated RT IDs in the table. RT-002/004 are stop gates before real external tool execution. RT-005 and RT-006 can be developed in parallel after the session contract is stable; RT-014 may proceed after event/lifecycle contracts are stable; do not parallelize changes to the same shared files. RT-023 requires RT-017 and RT-020 through RT-022. Optional RT-024 does not block release. If a prerequisite is genuinely blocked, continue only independent safe tasks and record the gap.

## 12. Development instructions for Antigravity

You are the implementation lead, not a product-runtime God Mode agent. Read applicable existing AGENTS instructions and this file. Begin with RT-001, then implement highest-priority unblocked tasks. Do not stop at analysis or emit another generic roadmap. Use available development subagents only when supported by the environment: a read-only Explorer for actual Pi/source audit, a Rust Worker for adapter/policy/lifecycle, a Pi Worker for SDK/extensions, a TUI Worker for views/reducer, and a Reviewer for independent verification. If subagents are not available, perform those functions sequentially. Give each worker explicit ownership, dependencies, approved paths, base commit, contract and test evidence; avoid overlapping edits and unbounded delegation. Keep current repo conventions, skills and CI. Select relevant installed skills (Rust async/process, Pi/TypeScript, terminal UI, security, testing); do not assume skill names or install arbitrary packages.

For each task: inspect existing implementation -> decide minimal change -> write/extend targeted tests -> implement vertical slice -> run tests and inspect actual diff -> independently verify -> update ledger -> continue next ready task. If Pi APIs differ, verify the pinned types and adjust design, not requirements silently. If the existing product already implements a requirement, record file/test evidence instead of duplicating it. Maintain compatibility with old config, session and task data; migrations versioned, transactional and tested. Preserve uncommitted user changes. Use local fixtures and existing sandbox/mock integrations; do not publish real GitHub issues, push branches, call production services, install unapproved MCP servers or spend unapproved live model budget while testing.

### Verification gates

Adapt to actual workspace and scripts; do not invent commands or treat unavailable tooling as passing. Expected Rust checks where applicable:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Run the existing feature-specific CI matrix and bridge package's pinned install/typecheck/lint/test/build commands if TypeScript changes. Add real pinned-Pi integration tests with a deterministic/mock provider when supported, plus optional authorized real-provider smoke runs. Mock tests prove control flow, not live provider compatibility. Test schema/policy fail-closed behavior, runtime stop/settled semantics, compaction, stale approvals, broker timeouts, worktree conflicts, GitHub idempotency, TUI event/reducer snapshots and end-to-end workflows. Review against exact source revision; no blanket lint suppression, disabled tests or hidden TODO on critical paths. Document actual output/exit code and any pre-existing failure separately.

### Definition of done and handoff

- The previous implementation remains usable; no unrelated rewrite. Real Pi runtime behavior is customized and measured, not just role prompts or TUI restyling.
- All P0/P1 tasks are verified or transparently marked blocked with evidence; no release-ready claim with critical blockers. Any deferred P2 task is explicitly recorded.
- TUI supports complete ticket-driven and multi-agent workflows with actual state, approvals, evidence, inspect/steer/cancel/recover interactions, and responsive rendering.
- Existing and new security, correctness and recovery tests pass; no unauthorized tool invocation or hidden credential access. Verification reflects real artifacts/tests on the relevant revision.
- Runtime version, integration method, any patch, protocol, migration, performance results and rollback are documented. Legacy adapter fallback must never weaken policy; if unsafe, fail closed instead of silently using it.
- Provide operator commands/shortcuts, actual changed files, tests/results, known limitations, measured improvements and remaining tasks. Keep the original H-series history intact.

### Execution ledger (update during implementation)

Use this file or an existing ledger linked here. Add one row per RT task with real evidence; do not mark complete based on AI prose.

| Task | Status | Changed files / revision | Tests / evidence | Blocker or next step |
|---|---|---|---|---|
| RT-001 | verified-changed | `docs/runtime/runtime-audit.md` (`06434aa`) | Captured B0 baseline (`benchmark_loadout` 87.62% reduction, `ohmyfave --json doctor`, `branding.test.mjs`, Pi `0.85.1` types/runner audit) | Proceed to RT-003/004/008 |
| RT-002 | verified-changed | `docs/adr/0004-pi-runtime-specialization.md`, `fixtures/pi-protocol/fake-provider-ext.ts`, `crates/harness-pi/src/rpc.rs`, `crates/harness-pi/tests/runtime_spike.rs` (`06434aa`) | Real Pi `0.85.1` (`--mode rpc`) executed `before_agent_start`, `context`, `streamSimple`, `tool_call` deny, `extension_ui_request`/`response` confirm, `agent_settled` in 1.88s (Level A chosen) | Live LLM provider API prompting unverified without keys |
| RT-003 | verified-changed | `crates/harness-pi/src/{protocol,rpc,lib}.rs`, `crates/harness-pi/tests/runtime_adapter_tests.rs` | Normalized `RuntimeEventEnvelope`, `RpcUiRequest`/`Response`, dedupe, sequence-gap detection, `steer`/`follow_up`/`clear_queue`/`compact`/`set_model` | Proceed to RT-005..007 |
| RT-004 | verified-changed | `crates/harness-pi/src/factory.rs` (`RuntimeGatewayHooks`), `pi-bridge/src/harness-bridge.ts`, `pi-bridge/tests/bridge_lifecycle.test.mjs` | Immutable `RuntimeSessionMetadata`, `user_bash` block, `tool_result` 64 KiB cap & secret scrubbing, `context` fail-closed `ctx.abort()` | Proceed to RT-005..007 |
| RT-005 | verified-changed | `crates/harness-pi/src/runtime_hooks.rs`, `fixtures/pi-protocol/fake-provider-ext.ts`, `crates/harness-pi/tests/capability_context_tests.rs` | Role-scoped `search_tools`/`activate_tools`/`search_skills`/`load_skill`, denied `github_sync` blocked fail-closed; real Pi `0.85.1` activated `docs_search` mid-turn & called it in same turn | Proceed to RT-009..013 |
| RT-006 | verified-changed | `crates/harness-context/src/{manifest,lib}.rs`, `crates/harness-pi/src/runtime_hooks.rs`, `crates/harness-pi/tests/capability_context_tests.rs` | Prefix-ordered `TaskContextManifest`, `"chars_div_4_estimate"` mandatory layer budget check, `ManifestCache` path invalidation, stale policy/ticket revision triggering `StateConflict` + real Pi `ctx.abort()` | Proceed to RT-009..013 |
| RT-007 | verified-changed | `crates/harness-context/src/{compaction,lib}.rs`, `crates/harness-pi/src/runtime_hooks.rs`, `crates/harness-pi/tests/capability_context_tests.rs` | `CompactionCheckpoint` separating authoritative AC/contract/SHA facts from advisory notes; real Pi `0.85.1` `/compact` + `session_before_compact` checkpoint rehydration verified across inference turns | Proceed to RT-009..013 |
| RT-008 | verified-changed | `crates/harness-pi/src/{protocol,rpc}.rs`, `crates/harness-pi/tests/runtime_adapter_tests.rs` (`789045b`) | `RuntimePhase` projection, `RuntimeErrorKind`, `abort_and_clear_queue`, `AgentEnd(will_retry)` vs `AgentSettled`, `validate_resume_compatibility` | Verified cleanly |
| RT-009 | verified-changed | `crates/harness-policy/src/{phases,lib}.rs`, `crates/harness-workflow/tests/runtime_lifecycle_tests.rs` | `PhaseProfile` & `WorkflowPhase` covering all 8 roles (`Role::ALL`) as strict declarative subsets of `RoleProfile` (`DeployProduction`/escalation denied) | Proceed to RT-014..019 |
| RT-010 | verified-changed | `crates/harness-workflow/src/{completion,lib}.rs`, `crates/harness-workflow/tests/runtime_lifecycle_tests.rs` | `CompletionGate::evaluate` rejects prose-only stops (`Incomplete`), scope escapes, tampered artifact SHA-256 hashes, forged/wrong-SHA verification, and bounds repair loops via `GateRepairTracker` | Proceed to RT-014..019 |
| RT-011 | verified-changed | `crates/harness-workflow/src/{plan,pm}.rs`, `crates/harness-workflow/tests/runtime_lifecycle_tests.rs` | Verified PM plan revision A approval vs unapproved revision B blocked fail-closed (`ensure_plan_executable`, `approve_plan_revision`) | Proceed to RT-014..019 |
| RT-012 | verified-changed | `crates/harness-workflow/src/{completion,specialists}.rs`, `crates/harness-workflow/tests/runtime_lifecycle_tests.rs` | Disjoint BE/FE parallel batch execution & `StructuredRoleHandoff::validate_freshness` failing closed with `StateConflict` on contract digest / revision / base SHA drift | Proceed to RT-014..019 |
| RT-013 | verified-changed | `crates/harness-workflow/src/{god_mode,verification,completion}.rs`, `crates/harness-workflow/tests/runtime_lifecycle_tests.rs` (`05d3108`) | Deterministic `GodModeCoordinator` batch selection, fail-closed `BypassQaGate`/`WriteProjectFile` denial, and exact candidate SHA verification enforcement | Proceed to RT-020..023 |
| RT-014 | verified-changed | `crates/harness-cli/src/tui/read_model.rs`, `crates/harness-cli/tests/tui_workflow_tests.rs` | `TuiReadModel` & `TuiEventReducer` with event-ID deduplication, sequence-gap `NeedsResync`, bounded delta coalescing, secret redaction, and critical notice preservation under 1,000-event bursts | Proceed to RT-020..023 |
| RT-015 | verified-changed | `crates/harness-cli/src/tui/{mod,views}.rs`, `crates/harness-cli/tests/tui_workflow_tests.rs` | Refactored OhMyFAVE into 3-pane Ticket Workspace (`Wide >=100`, `Medium 80x24`, `Narrow 60x20`), accessible text+icon badges, slash command palette (`/`), preserving existing CLI/TUI test contracts | Proceed to RT-020..023 |
| RT-016 | verified-changed | `crates/harness-cli/src/tui/{mod,read_model,views}.rs`, `crates/harness-cli/tests/tui_workflow_tests.rs` | Live streaming output, `SteerMode` (`Steer`/`FollowUp`) queue, explicit `CancelTarget` selection, PM rev A/B diff & operator approval panels | Proceed to RT-020..023 |
| RT-017 | verified-changed | `crates/harness-cli/src/tui/views.rs`, `crates/harness-cli/tests/tui_workflow_tests.rs` | Context & Tool Inspector (`5 Context & Tools`) distinguishing active/eligible/denied tools, explicit `est. (chars_div_4)` vs `actual` labels, expandable redacted tool timeline, and compaction checkpoint digest | Proceed to RT-020..023 |
| RT-018 | verified-changed | `crates/harness-cli/src/tui/views.rs`, `crates/harness-cli/tests/tui_workflow_tests.rs` | God Mode multi-worker drilldown (`6 God Mode & QA`), focus preservation while background workers stream, blockers, and candidate-SHA verification matrix | Proceed to RT-020..023 |
| RT-019 | verified-changed | `crates/harness-cli/src/tui/{mod,read_model,views}.rs`, `crates/harness-cli/tests/tui_workflow_tests.rs` (`796b987`) | Structured `UiPromptModal` (rejects `custom` UI factories fail-closed, no auto-confirm), Unicode-safe truncation, responsive `120x35`/`80x24`/`60x20` layout snapshots, and gap recovery UX | Proceed to release checks |
| RT-020 | verified-changed | `crates/harness-pi/src/{pool,lib}.rs`, `crates/harness-cli/tests/phase2_benchmarks.rs` | `WarmSessionPool` keyed strictly by `(project_id, role, policy_revision, base_sha, worktree_path)` + TTL/policy eviction (~`10.4 µs` hit vs cold spawn); `LoadoutCache` ~`97 µs` warm vs `1452 µs` cold | Complete |
| RT-021 | verified-changed | `crates/harness-cli/tests/phase2_regressions.rs` | Full integrated Phase-1 + Phase-2 security/resume/rollback/redaction/pool-isolation regression suite passed | Complete |
| RT-022 | verified-changed | `crates/harness-cli/tests/phase2_benchmarks.rs`, `benchmarks/pi-runtime/results-latest.json`, `docs/runtime/benchmark-report.md` | Measured B0 vs B1: `90.7%` median initial schema reduction (target `>=30%`), `88.74%` compacted context reduction (target `>=20%`), TUI 1k-burst+render `p50=6.72ms` / `p95=8.66ms` (target `<=100ms`); live billing marked unavailable without API keys | Complete |
| RT-023 | verified-changed | `crates/harness-cli/src/{cli,tui/mod}.rs`, `docs/runtime/operator-guide.md`, `README.md` | Enabled specialized runtime default with `--runtime-mode legacy-rpc` rollback preserving full policy, documented controls & compatibility, verified `ohmyfave` CLI install | Complete |
| RT-024 | deferred | `docs/runtime/benchmark-report.md`, `docs/runtime/operator-guide.md` | Optional P2 upstream fork/native deferred patch not needed: Level A achieved `90.7%` schema & `88.74%` compaction reductions with zero upstream fork drift | Explicitly deferred (P2) |

Allowed statuses: pending, in-progress, verified-existing, verified-changed, blocked, deferred (P2 or explicitly approved scope changes only). Record baseline/target comparisons and unresolved incompatibilities. Final handoff must state whether custom runtime is enabled, how to select it, how to revert it, and which behavior has been verified on real Pi versus only fixtures.

## 13. Start instruction

> Implement the runtime evolution defined in PIAGENTRUNTIMEMODIFY.MD on top of the existing completed software-house harness. Do not rebuild the old system or TUI. Audit the real repository and pinned Pi first; then customize Pi's execution lifecycle using supported extensions/SDK or a minimal proven patch, integrate the actual runtime with the Rust control plane and improve the existing TUI around tickets, roles, workflows and evidence. Execute the RT backlog with tests, verification, measured benchmarks and a safe rollback path. Proceed beyond planning into implementation. Never claim a completed task or optimization without evidence.
