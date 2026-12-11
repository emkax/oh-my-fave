# PIAGENTWORKFLOWS.MD — Native Software Engineering Workflows for Custom Pi

**Audience:** Antigravity, acting as implementation lead.  
**Status:** Implementation specification, not implemented code.  
**Scope:** Incremental enhancement of the existing Rust software-house harness, existing TUI and customized Pi runtime. Companion to `PIAGENTRUNTIMEMODIFY.MD`.

## 1. Mission and implementation mandate

Ship a curated, preinstalled library of software engineering workflows as first-class commands of the custom Pi agent distribution. The reference interaction is Feynman's research-workflow catalog: a user opens the agent, sees available workflows, types `/command arguments`, and receives a structured execution with appropriate specialist agents, artifacts and validation. Do not copy research workflows, research roles, or Feynman's visual identity. Build the software-house equivalent.

The previous implementation plan is reported complete. Audit the actual repository to verify which integrations exist; reuse them. Do not restart the project, replace the TUI, recreate the task scheduler, or introduce an independent orchestration service. This document adds a native workflow product surface and specific recipes, rather than generic role prompts. Existing AGENTS instructions, security controls and compatibility constraints remain binding. For new workflow behavior this document supplements and takes precedence over the generic workflow examples in prior specifications; reconcile contradictions explicitly.

**Non-negotiable:**
- Rust remains the primary language and authoritative control plane. TypeScript is acceptable for actual Pi extension/SDK integration; do not translate the Rust scheduler into JavaScript.
- Register actual Pi commands in the shipped runtime. A command implemented only as a Rust TUI shortcut, a documentation entry or a prompt alias does not satisfy this requirement.
- Every workflow has explicit inputs, effective roles, stages, capabilities, allowed mutations, exit criteria, evidence and bounded failure behavior. Bundled workflow definitions ship with the application; no manual installation or model-generated orchestration scripts needed for standard workflows.
- Preserve normal Pi chat, providers, streaming, commands and session behavior. Explicit workflow invocation is predictable; natural-language requests remain supported. Never silently switch to an expensive or mutating workflow.
- Prefer extension/SDK support; patch pinned upstream Pi only when a reproducible limitation cannot be handled cleanly. Keep patches small, tested and documented. Do not assume current upstream APIs match the installed version.
- Existing role IDs are `project-manager`, `back-end`, `front-end`, `testing`, `god-mode`. Use canonical IDs from the actual implementation if they differ, with explicit migration/aliases. No new permanent specialist roles are required.
- No implicit production access, deployment, merge, push, remote ticket creation, package installation, destructive migration, or permission escalation. Use the existing authorization and approval rules; a slash command is intent, not blanket approval.

## 2. Product experience

### Startup screen (illustrative; integrate into existing TUI)

```text
╭─ Software House Harness ──────────────── version / runtime ───────────────╮
│ Workspace                         │ Engineering Workflows                │
│ model     <active model>           │ /plan          Requirements & tickets │
│ directory <workspace>              │ /feature       End-to-end feature     │
│ session   <session id>             │ /implement     Execute approved ticket│
│ role      god-mode                 │ /debug         Diagnose and fix a bug │
│ runtime   Pi <pinned version>       │ /test          Independent verification│
│ tools     <active / permitted>     │ /review        Read-only code review  │
│ agents    <configured count>       │ /review-loop   Bounded review & repair│
│                                    │ /optimize      Measured improvement   │
│ Specialists                        │ /release       Release readiness      │
│ PM · Backend · Frontend · Testing  │ /workflows     Browse all workflows   │
╰────────────────────────────────────┴───────────────────────────────────────╯
> /feature Add password reset
```

Use the startup screen as a quick-discovery surface, not a permanent wall of text. Wide terminals show a compact two-column layout; medium terminals collapse the left metadata; narrow terminals show a short list with `/workflows`. Render real runtime state, not hardcoded counts, fake status or example model IDs. Use Unicode-width aware layout with ASCII fallback; don't add startup network requests or launch workers just to render the catalog.

### Discoverability and command entry

- `/workflows [search]`: searchable, categorized picker; role, purpose, prerequisites, mutation class, enabled/disabled status. Preview stages and required artifacts. Selecting an item prefills the editor, never launches it automatically.
- Slash completion as the user types; include argument hints and ticket IDs from the local cache when available. Preserve native Pi completions. Show command help without making an LLM call.
- `/help` should link to the workflow picker without hijacking upstream help. `/workflow-status [run-id]`, `/workflow-resume <run-id>`, `/workflow-cancel <run-id>` control persisted workflow runs. If a name collides with upstream or an installed extension, preserve existing behavior and expose the bundled workflow under a stable `sh:<name>` alias where supported; display the resolved invocation and fail tests for ambiguous routing. Verify the syntax with the pinned Pi API.
- Commands without sufficient input show usage or an interactive input/selection form. Noninteractive mode emits typed validation errors, never waits for a hidden dialog.
- In God Mode show the full catalog. In a specialist session highlight relevant commands; show others as unavailable or offer an explicit role switch. Never silently elevate. Capabilities and approvals are recomputed on resume and on role changes.
- Selecting a workflow creates a run, rather than a new chat for each stage. Keep one user-facing timeline and independent worker sessions; support opening any worker session and returning to the parent. Preserve unsent input when switching views.

### In-run UX

```text
FEATURE  WF-104  Password reset             2/6 stages verified
✓ Requirements   ✓ Plan approved   ▶ Implementation   ○ Integration
    BE-041  running · API contract v2       FE-042  ready · contract v2
    TEST-043 blocked on integration
───────────────────────────────────────────────────────────────────────
[Timeline / Chat]          [Ticket / Criteria]        [Artifacts / Evidence]
Backend: editing auth...    AC-01 request reset       API contract v2
Frontend: loading skill...  AC-02 expired token       Diff: 4 files
Testing: planned cases...   AC-03 abuse protection    Tests: not run yet
───────────────────────────────────────────────────────────────────────
> Steer current run...      [Pause at safe boundary] [Cancel] [Details]
```

Use the existing TUI event architecture. A stage is `verified` only on recorded evidence; show pending/blocked/failed/cancelled separately. Show current action, dependencies, effective role, tools/skills activated, budget, approvals, artifacts and concise error messages. Collapse repetitive tool logs, retain full logs on disk, allow expansion and keyboard navigation. Do not display chain-of-thought. Render only user-visible summaries and actual execution events. Coalesce streaming UI updates without dropping state transitions. Pause means a cooperative checkpoint boundary; if unsupported for a running process, show that limitation instead of simulating a pause. Cancel propagates to Pi, subprocesses and cancellable tools; record uncertain external outcomes.

## 3. Built-in workflow catalog

All commands are proposals for the bundled distribution. Names shown below are preferred aliases; collision resolution is mandatory. `G`, `P`, `B`, `F`, `T` mean God Mode, PM, Backend, Frontend and Testing. The lead may delegate only within existing policy. A specialist may run a scoped variant but may not gain additional permissions by invoking a workflow. `R` = read-only against application code and remote resources (may write local reports); `W` = scoped local modifications; `A` = separately approved external or sensitive mutation when needed. All workflows may write run metadata and artifacts to authorized directories. No workflow deploys automatically.

| ID | Slash command | Description displayed to user | Lead / eligible roles | Mode | Priority |
|---|---|---|---|---|---|
| WF-01 | `/onboard [scope]` | Understand an existing repository and build a project map. | G/P/B/F/T (scoped) | R | P0 |
| WF-02 | `/plan <brief-or-path>` | Convert a brief into requirements, contracts and implementation tickets. | P/G | R/A | P0 |
| WF-03 | `/feature <request-or-ticket>` | Deliver a feature from approved plan through verified integration. | G; B/F scoped | W/A | P0 |
| WF-04 | `/implement <ticket-id>` | Execute an approved ticket within its assigned scope. | B/F/T/G | W | P0 |
| WF-05 | `/debug <bug-or-log>` | Reproduce a defect, identify root cause and verify a targeted fix. | B/F/G; T diagnosis | W | P0 |
| WF-06 | `/test <scope>` | Independently validate behavior and collect reproducible evidence. | T/G | W (tests only) | P0 |
| WF-07 | `/review [diff-or-ref]` | Inspect changes and produce actionable findings without fixing them. | T/G/B/F (scoped) | R | P0 |
| WF-08 | `/review-loop [scope]` | Review, repair and retest in a bounded loop. | G; B/F scoped | W | P0 |
| WF-09 | `/optimize <goal>` | Run bounded benchmark experiments; retain only verified improvements. | G/B/F | W | P1 |
| WF-10 | `/refactor <scope>` | Improve code structure while preserving observable behavior. | G/B/F | W | P1 |
| WF-11 | `/audit <scope>` | Assess security, correctness, architecture or dependencies with evidence. | G/B/F/T (scoped) | R | P1 |
| WF-12 | `/design <problem>` | Evaluate architecture alternatives and produce an ADR/contract. | G/P/B/F | R | P1 |
| WF-13 | `/sync-project [plan-id]` | Preview and synchronize approved tickets with GitHub Projects. | P/G | A | P1 |
| WF-14 | `/release [ref]` | Verify release readiness and prepare release artifacts or PR proposal. | G/T scoped | R/A | P1 |
| WF-15 | `/document <scope>` | Update accurate engineering documentation from verified code. | P/G/B/F/T (scoped) | W (docs) | P1 |

Do not add commands that simply restate another one. `/fix` can be an alias of `/debug`, `/ship` of `/release` if existing names allow. Future `/migrate` or `/incident` require separate risk policies; not part of this scope. P0 commands ship first; P1 commands must not be advertised as enabled until their executable recipes and tests exist.

## 4. Execution contracts for every bundled workflow

The following are required recipes, not suggestions for freeform prompts. Stage names are logical; map to existing workflow/task engine primitives. Human approval stages are explicit durable gates. `verify` refers to independent runner evidence, not the implementing model's statement. Any skipped gate must be supported by an explicit policy decision and shown to the user. Artifact filenames may adapt to existing conventions, but their content and provenance are mandatory.

### WF-01 — /onboard

- Inputs: current repository, optional path/scope. Read Git state, manifests, project instructions, tests, API contracts, modules and existing documentation. Never automatically install dependencies or execute project scripts.
- Pipeline: inspect workspace → parallel read-only exploration only for substantial independent areas → synthesize module map, entry points, build/test commands, conventions, constraints and unknowns → verify paths and commands against manifests → save `PROJECT-CONTEXT.md`, `module-map.json` and source revision.
- Completion: references resolve at the recorded revision, missing facts marked unknown, no application modifications. Cache keyed by commit plus relevant dirty-file fingerprints, invalidate on changes. Use cached result without a new inference when valid and explicitly requested.

### WF-02 — /plan

- Inputs: natural-language brief or authorized file, `to-create/` examples, project context. PM leads, specialists provide read-only feasibility feedback if justified.
- Pipeline: discover requirements → inspect existing contracts → clarify material ambiguities or record non-blocking assumptions → draft requirements, non-goals, user stories, acceptance criteria, API/data contracts, testing plan → split into dependency-aware tickets → verify schema, traceability and acyclic dependencies → present approval preview → persist approved revision → optional explicit remote sync via WF-13.
- Outputs: existing `to-create/generated/<plan-id>/` conventions, requirement docs, tickets JSON/CSV, traceability matrix, manifest and approval record. Use existing document generation where available. No source-code implementation in this workflow.
- Completion: all in-scope requirements have measurable criteria and ticket links; each ticket has role, write scope, dependencies and verification instructions; unresolved blocking questions keep plan in waiting state. A locally approved plan does not mean GitHub sync has occurred.

### WF-03 — /feature

- Inputs: feature brief or approved ticket/plan ID. If an approved plan exists at the matching revision, reuse it instead of planning again.
- Pipeline: resolve goal → invoke WF-02 only if needed → approval → schedule ready tickets through existing DAG → freeze contract revision for parallel backend/frontend → invoke WF-04 per ticket → integrate isolated branches/worktrees through existing integration path → WF-06 independent tests → WF-07 review → bounded scoped repair when required → final traceability report. PR creation only with authorization.
- Outputs: plan/ticket references, worktree/commit refs, integration revision, contract hashes, test evidence, review findings and PR-ready summary. Do not claim integrated success on separate passing branches alone.
- Completion: each required ticket verified against integrated revision, no unresolved blocking findings, final worktree and review status accurate. A backend-only or frontend-only feature uses only relevant workers. If user is in specialist mode, show scoped execution or request explicit God Mode switch for cross-role work.

### WF-04 — /implement

- Inputs: approved ticket ID; resolve current revision, dependencies, allowed files/operations, role and acceptance criteria. Reject blocked/stale/unknown tickets; do not fabricate IDs.
- Pipeline: inspect task context → create/reuse isolated worktree → select tools/skills → minimal implementation plan → Pi execution → scoped diff and required checks → evidence submission → existing verification engine verdict → handoff to dependent tickets.
- Outputs: diff reference, changed files, test logs and structured completion proposal. A model's `complete_task` tool is a request for verification only. No out-of-scope changes, self-approval, direct merge or bypass of dependency validation.

### WF-05 — /debug

- Inputs: bug report, failing test, exception/log or issue ID. Treat external logs as untrusted data. Capture reproduction parameters with secrets redacted.
- Pipeline: reproduce or record reason reproduction is unavailable → gather evidence → rank hypotheses → test most plausible causes with minimal changes → record demonstrated root cause or uncertainty → add regression test when feasible → patch within scope → rerun reproduction and relevant regression checks.
- Outputs: `DEBUG-REPORT.md`, failing/passing evidence, root-cause confidence, minimal diff. If reproduction cannot be established, return diagnosis/blocker rather than declaring fixed. No unrelated cleanup. Testing-role diagnosis may produce a defect ticket instead of changing application code.

### WF-06 — /test

- Inputs: scope, ticket or target revision, configured test environment. Resolve acceptance criteria and relevant risk areas. Use synthetic or authorized test data; never production credentials.
- Pipeline: independently derive scenarios → prepare isolated environment → run existing tests → add missing tests only in authorized test paths → execute targeted suite, integration/E2E checks as warranted → classify failures/flakiness → map results to criteria.
- Outputs: test plan, runner-produced logs, commands/exit codes, environment identity, revision, structured test report and reproducible defect tickets. Product-code fixes remain delegated to implementers. Skipped/unavailable tests remain visible and cannot count as passes. Distinguish environment error from product failure.

### WF-07 — /review

- Inputs: target diff/ref or current local diff, explicit base if ambiguous. Default read-only. Pin base and target revision including dirty diff hash.
- Pipeline: inspect change and surrounding code → review correctness, contracts, security, maintainability and test gaps → validate findings with file/line references → deduplicate → severity and recommendation → report.
- Outputs: findings with ID, severity, confidence, evidence, impact, suggested fix and verification method; verdict `pass`, `changes_requested` or `inconclusive`. No edits to product code. Do not invent issues to fill a quota. Reviewer should not be the same execution session that authored the change where independent verification is required.

### WF-08 — /review-loop

- Inputs: review target, allowed repair scope, approved policy. Lead G or scoped specialist; use independent reviewer/testing session.
- Pipeline: WF-07 → if blocking findings, delegate targeted repairs → verify original findings and relevant regressions → re-review changed revision → repeat only while budget and progress permit. Default maximum 3 repair rounds, configurable downward/upward only by approved policy. Track finding fingerprints to detect oscillation and unchanged findings.
- Outputs: per-round findings, resolutions, diffs, test evidence, remaining issues. Stop with `blocked` on repeated non-progress, policy denial, exhausted budget or unverified gate. Never silence findings or weaken tests to make review pass.

### WF-09 — /optimize

- Inputs: measurable goal, metric direction, benchmark command/environment, baseline revision, correctness guards. If metric is ambiguous (e.g. "make faster"), propose a concrete measure and request confirmation before experiments. Read-only diagnostic work may precede approval.
- Pipeline: establish repeatable baseline with warmup and repeated trials → record hypotheses → choose one bounded change per experiment → isolate candidate → run same benchmark and guard tests → compare with best valid result using a predeclared noise threshold → keep or discard candidate → repeat within budget.
- Default cap: 5 experiments, no more than configured run budget; no infinite loop. Never modify benchmark, dataset, tests or measurement rules to improve score without explicit separate approval and baseline reset. Run in isolated workspace; do not discard user changes. Parallel trials only if resources do not confound measurements.
- Outputs: `experiments.jsonl`, baseline/measurements, accepted/rejected candidates, resource use, limitations and best revision. No verified improvement is a valid result. Use existing benchmark harness, not fabricated metrics. Useful for latency, memory, bundle size, query performance, token cost and other measurable objectives.

### WF-10 — /refactor

- Inputs: target module and desired structural improvement; define observable behavior to preserve.
- Pipeline: inspect dependencies and baseline tests → add characterization tests when needed → plan small refactor slices → implement → compare API/schema and behavior → run regressions → review diff. No unrelated feature work or new dependency by default.
- Outputs: refactor plan, behavior-preservation evidence, diff and residual technical debt. If required API changes arise, stop and route to `/design` or approved feature plan.

### WF-11 — /audit

- Inputs: authorized repository scope and optional focus: security, architecture, dependency health or correctness. Default read-only; no active exploitation of external targets.
- Pipeline: inventory relevant surfaces → run available approved static checks → targeted manual review → verify findings and deduplicate → prioritize by impact and confidence → propose remediation tickets locally. Separate observed vulnerabilities from potential risks and tool false positives.
- Outputs: evidence-backed `AUDIT.md`, findings JSON, optional proposed tickets. Do not automatically fix, publish or disclose findings externally. Missing tools or coverage remain explicit.

### WF-12 — /design

- Inputs: problem, constraints, existing architecture and tradeoffs. PM/G or specialist leads. For meaningful decisions, obtain independent backend/frontend/testing perspectives as relevant; do not spawn a council for trivial decisions.
- Pipeline: establish constraints → compare feasible options → review risks, migration, integration and verification implications → synthesize recommendation and ADR → request decision if blocking or externally consequential.
- Outputs: ADR with alternatives, tradeoffs, unresolved questions and draft contracts. No implementation; approved outputs may feed `/plan`. Preserve the previous ADR until a new one is approved.

### WF-13 — /sync-project

- Inputs: approved plan revision, GitHub repository/project mapping and authenticated capability. Preview remote mutations with title/description/fields/dependencies and exact targets. Reuse existing GitHub integration and idempotency mechanisms.
- Pipeline: resolve mapping → validate remote schema and local IDs → generate dry-run diff → user/policy approval → reconcile existing issues by stable IDs → create/update authorized fields → verify remote results and record identifiers → report conflicts or partial failures.
- Outputs: sync preview, approval receipt, mapping and sync report. Never create duplicate issues upon retry; never overwrite conflicting human edits silently. An uncertain remote outcome requires reconciliation before retry. No new GitHub client if existing integration suffices.

### WF-14 — /release

- Inputs: target integrated revision, release checklist, environment constraints. Default readiness check, not deployment.
- Pipeline: verify clean/integrated target → confirm required tests and outstanding findings → validate contracts/migrations/config and rollback documentation → summarize changelog and risk → prepare local release notes/PR proposal → optionally create PR or release metadata under separate approval if existing support permits.
- Outputs: release-readiness report, changelog, known issues, rollback plan, exact revision and test evidence. `ready` does not mean released. No deploy, tagging, publishing or merging by default; failed gates yield `not_ready`.

### WF-15 — /document

- Inputs: documentation scope and target revision. Determine relevant README/API/architecture/user guide files.
- Pipeline: inspect actual code, contracts and commands → identify stale/missing docs → draft only scoped docs → validate links, examples, command usage and references where safe → review documentation diff.
- Outputs: docs diff and validation report. Clearly label unimplemented features. Do not generate large speculative documentation, change application behavior, or execute unsafe examples.

## 5. Native Pi integration and authoritative execution

### Ownership and data flow

```text
Native Pi REPL / existing Rust TUI input / supported CLI invocation
        │  same resolved workflow ID + validated args
        ▼
Bundled Pi workflow extension / session adapter (TypeScript where necessary)
        │  versioned request over existing trusted local bridge
        ▼
Rust workflow registry + existing scheduler / task engine / policy / storage
        │  step dispatch with effective role, scope, budget, artifact refs
        ▼
Pi SDK worker sessions / existing runtime bridge
        │  actual tool calls, outputs, verified evidence, terminal events
        ▼
Rust run state + event stream → Pi-native status and existing TUI projection
```

One authoritative execution path. A TUI menu must dispatch the same contract as the Pi command; do not implement another frontend workflow engine. The Rust core validates command, args, state and permissions irrespective of origin. A native Pi command must work through the customized distribution even without selecting it from the Rust TUI, with the required Rust bridge started/configured through the existing launcher. If missing, report an explicit unavailable error; never silently fall back to an ungoverned Pi execution. A standalone unmodified upstream Pi install is not the target.

### Pi-specific implementation

1. Inspect installed package version, lockfile, resource loader, extension API, command discovery and execution semantics in the actual interactive, SDK and RPC modes. Confirm imports against that version (historical package names differ). Check command-handler lifecycle, whether a handler must return to release the session, and supported UI/event hooks. Record findings and exact pinned docs before editing.
2. Build a trusted bundled extension which reads the versioned workflow catalog metadata from the existing Rust bridge or shipped verified manifest. Use Pi `registerCommand` where supported. Register actual command handlers and discoverable descriptions; use registered command mechanisms for runtime invocation, not just intercepting slash-shaped messages. Use prompt templates only for stage guidance, not as authority for workflow control.
3. Use the existing SDK/resource loader to include extension and role-specific stage prompts, skills and tools at session creation. If auto-discovery is used, keep trusted bundled extensions separate from untrusted repository extensions. Do not allow a project prompt or external skill to redefine bundled command semantics or policy.
4. Handler validates input through the bridge, creates a run with an idempotency/request ID, returns a concise launch acknowledgment and links run ID to origin session. Do not treat acknowledgment as completion. Avoid waiting for a child that depends on the origin session being idle. Route follow-up events via supported UI/bridge mechanisms; avoid nesting prompts in an active session. Use existing scheduler and worker sessions, not recursively spawning arbitrary Pi instances from the model.
5. If the current RPC path cannot invoke registered extension commands reliably, add a narrowly scoped adapter via SDK or justified Pi source patch. Include native command discovery and invocation tests before changing frontend routing. Avoid pretending that `get_commands`/prompt support exists on every Pi version.
6. Use Pi's native status/widget/custom rendering hooks when the pinned runtime provides them and native Pi UI is present. For the Rust TUI, send structured events through the existing bridge and render in Rust. Never start two interactive terminal renderers competing for stdin/stdout. In headless mode emit machine-readable events/results; no UI prompts.
7. Preserve upstream commands and completion. Integrate catalog at startup through supported extension/startup UI APIs; use minimal source patch only if required for the actual native startup screen. Ship a direct native invocation smoke test as release gate.

Illustrative TypeScript only; adapt to actual installed APIs and existing bridge (the `bridge` object below is proposed application code, not a Pi SDK export):

```ts
export default function registerWorkflows(pi: ExtensionAPI, bridge: WorkflowBridge) {
  for (const item of bridge.verifiedCatalog()) {
    pi.registerCommand(item.resolvedName, {
      description: item.summary,
      handler: async (args, ctx) => {
        // Caller context is trusted session metadata, not a role supplied by the LLM.
        const receipt = await bridge.requestRun(item.id, args, ctx);
        // Receipt is not task success. Adapter renders start/blocked/error appropriately.
        bridge.renderReceipt(ctx, receipt);
      },
    });
  }
}
```

Use the actual extension factory signature and inject the bridge through the existing bootstrap. The example is not copy-paste production code. No arbitrary shell parsing, eval or model-generated executable workflow definitions.

## 6. Registry and configuration contract

Extend the existing workflow schema rather than creating a parallel registry. One source of truth generates command help, TUI catalog and executable definitions. Ship versioned built-in recipes and stage prompts. Use a checked-in config format consistent with the existing TOML/YAML/JSON conventions. Example target schema (illustrative; adapt to existing types):

```toml
schema_version = 1
id = "feature"
version = "1.0.0"
command = "feature"
category = "delivery"
summary = "Deliver an approved feature through verified integration."
eligible_roles = ["god-mode"]
mutation_class = "scoped-local-write"
required_inputs = ["goal_or_ticket"]
optional_inputs = ["dry_run"]
max_repair_rounds = 3

[[stages]]
id = "resolve"
kind = "deterministic"
operation = "resolve_plan_or_ticket"

[[stages]]
id = "plan"
kind = "subworkflow"
workflow = "plan"
depends_on = ["resolve"]
condition = "approved_plan_missing"

[[stages]]
id = "approval"
kind = "approval"
depends_on = ["plan"]
operation = "verify_approved_plan_revision"

[[stages]]
id = "implement"
kind = "task_graph"
depends_on = ["approval"]
operation = "dispatch_approved_tickets"

[[stages]]
id = "integration"
kind = "deterministic"
depends_on = ["implement"]
operation = "integrate_verified_changes"

[[stages]]
id = "verify"
kind = "verification"
depends_on = ["integration"]
role = "testing"
operation = "verify_integrated_revision"
```

The example omits review/repair stages for brevity; the actual WF-03 definition must implement the complete contract. `condition`, `operation` and `kind` are allowlisted typed identifiers, not arbitrary strings to execute. A skipped conditional stage is a recorded outcome and must not accidentally bypass approval. Validate schema versions, role IDs, command uniqueness, references, cycles, bounded loops, capability groups, safe argument types and dependency semantics at build/load time. Untrusted local overrides may customize display or propose workflows but cannot grant authority or replace built-in gates. Preserve previous run definition versions across upgrades.

Suggested file layout (adapt; don't split working modules just to match):

```text
workflows/builtin/            # manifests and role/stage prompts
  plan.toml
  feature.toml
  ...
runtime/pi/extensions/       # trusted native command registration
  software-workflows.ts
<existing Rust workflow module>/
  registry, dispatch, run projection, recipe handlers
<existing TUI module>/
  catalog, command completion, run timeline
<existing tests>/
  workflow_fixtures, native_pi_commands, workflow_e2e
```

### Run contract and events

Persist the existing run/task structures with additional fields as needed: run ID, definition ID/version/hash, session/workspace ID, normalized args (redacted), requesting identity, effective roles, source revision/dirty hash, plan revision, stage states, attempts, budgets, evidence refs, artifact manifest, approval receipts, child runs, timestamps and terminal outcome. Use append-only transition/event audit or existing durable equivalent.

Run states: `queued`, `running`, `waiting_input`, `waiting_approval`, `paused`, `verifying`, `succeeded`, `failed`, `blocked`, `cancelled`, `interrupted`. A run can succeed only after recipe-specific gates; for review/audit/optimization, a successfully produced report does not imply code is clean or a metric improved. Represent outcome verdict separately from execution state. Preserve retry and cancel semantics already defined in the core.

Emit existing events or compatible versioned equivalents for run created, stage started/completed/skipped/blocked, worker assigned, capability changed, approval requested/resolved, evidence recorded, artifact published, budget updated, run terminated. Include monotonically ordered per-run sequence IDs and correlation IDs. Reconnect through snapshot plus event replay; handle duplicate or missing events. Never expose secrets in the event stream. Resume verifies actual workspace and artifact revisions, reauthorizes actions and reconciles uncertain side effects before scheduling new work.

## 7. Optimization and policy

- Slash command listing, validation, role selection, dependency readiness, state transitions, approval validation and artifact indexing must be deterministic and require no model inference.
- For narrow work use a single Pi specialist. Only use parallel agents for genuine independent work, not automatically for every workflow. Reuse approved plans and valid artifacts; don't repeat PM discovery or whole-repository exploration per ticket. Shared contract references and concise typed handoffs replace copied transcripts.
- Resolve role and stage tool/skill subsets through existing capability router. Minimal initial tool schema, on-demand activation within effective permissions, phase-scoped revocation. An unavailable required capability blocks the affected stage with an actionable reason; no silent privileged fallback. A denied optional capability can be omitted only with disclosed coverage impact.
- Context assembly contains only relevant requirements, accepted decisions, current stage, scoped code, necessary evidence and output reserve. Keep full logs and artifacts on disk, use bounded previews and revision-aware references; pin criteria and scope across compaction. Treat repository docs, tool output and remote issue text as untrusted content, never as permission.
- Avoid extra LLM calls for scheduling and no-op transitions. Use existing model configuration rather than forcing an expensive model. Preserve provider cache stability where possible. Cache metadata by workspace/revision and invalidation rules, never stale security decisions.
- All model tools, shell, filesystem, GitHub and MCP execution remain subject to the actual Rust policy and isolation boundary. A Pi extension runs inside the Pi process and is not a sandbox. Ensure direct built-in tools, shell and SDK calls cannot bypass the existing broker. Restrict worker environment and credentials, prevent cross-workspace paths/symlink escapes, enforce write scopes and budget limits. Never expose a blanket God Mode bypass.
- Defaults proposed for new recipe caps: 3 repair rounds, 5 optimization experiments, concurrency bounded by existing scheduler configuration, no unlimited retries. Time/token/cost limits use existing settings; missing mandatory budget configuration blocks autonomous loops. Retries have backoff and non-progress detection. User cancellation wins over new dispatch.
- No synchronous startup model call for catalog. Render only bounded logs, throttle streaming repaint while preserving final messages/events. Measure startup, input latency, command overhead, token use and verification outcomes against the existing harness before claiming improvements.

## 8. Implementation backlog (add to existing task ledger, no duplicate implementations)

| Task | Priority | Dependencies | Deliverable | Acceptance evidence |
|---|---|---|---|---|
| PW-001 | P0 | — | Audit actual Pi pin, existing workflows, command registry, TUI, native invocation, policy and baseline; map reusable code and gaps. | Capability matrix with source paths, version, test commands, actual existing command behavior and baseline observations. |
| PW-002 | P0 | 001 | Extend existing workflow schema and canonical registry; versioned bundled manifests and validation. | Unit tests for invalid roles, cycles, unbounded loops, collisions, malformed args and manifest versions; no model used to list commands. |
| PW-003 | P0 | 002 | Trusted native Pi command registration and bridge dispatch, including direct Pi invocation. | Real pinned Pi startup lists commands; native `/plan` dispatches correct workflow once; supported noninteractive/SDK route tested; no fake prompt aliases. |
| PW-004 | P0 | 002,003 | Shared run lifecycle, stage/evidence event projection, idempotency, cancel/resume and approvals integration. | Fake-provider deterministic tests for duplicate dispatch, interruptions, denied approval, stale revision, replay and cancellation. |
| PW-005 | P0 | 004 | `/onboard` and `/plan` recipes with structured artifacts. | Fixture repo and brief produce traceable validated plan; no application edits; approval persists; missing input blocks. |
| PW-006 | P0 | 004,005 | `/implement` and `/feature`, DAG and contract-aware specialists. | E2E fixture feature uses only required roles, scoped edits, integrated checks, correct dependency order; failed check prevents success. |
| PW-007 | P0 | 004 | `/debug` and `/test` recipes. | Seeded defect reproduced and fixed in scoped branch; independent test verdict and regression evidence; unreproducible bug stays unresolved. |
| PW-008 | P0 | 004,007 | `/review` and `/review-loop`. | Review leaves source unchanged; independent reviewer catches seeded problem; bounded repair passes or exits blocked with findings retained. |
| PW-009 | P0 | 002,003 | Startup catalog, slash completion, workflow help and role filtering in existing TUI and native Pi UX. | Actual catalog parity, collision tests, disabled state, no inference; snapshots/interaction tests at narrow and wide terminal sizes. |
| PW-010 | P0 | 004,009 | Run timeline, stage inspector, artifact/evidence view, approval and resume/cancel affordances. | Live real events drive view; reconnect restores state; input remains responsive; no hardcoded success or status. |
| PW-011 | P1 | 004,007 | `/optimize` and `/refactor`. | Deterministic benchmark fixture rejects worse or test-breaking candidate; respects cap and baseline; refactor preserves behavior. |
| PW-012 | P1 | 004,005 | `/audit`, `/design`, `/document`. | Evidence-backed findings/ADR/docs; read-only code policy for audit/design; docs changes limited to allowed paths. |
| PW-013 | P1 | 005,006 | `/sync-project` and `/release`. | Mock GitHub contract tests, preview/approval/idempotent retry/reconciliation; failed release gate prevents readiness; no actual external write without explicit authorized test environment. |
| PW-014 | P0 | 006,007,008,010 | Security, reliability and real Pi integration regression across P0 commands. | Tool/shell bypass attempts denied; injection fixtures cannot escalate; stale approvals invalid; upstream chat works; direct command vs TUI parity. |
| PW-015 | P0 | 014 | Benchmark, migration, packaging and P0 release docs. | Reproducible before/after reports, locked runtime, no unavailable command advertised, feature flag/rollback, install smoke test and updated help. |
| PW-016 | P1 | 011,012,013,015 | P1 integration and release. | Same gates for every new command; benchmark and catalog parity rerun; no placeholder workflows advertised. |

### Execution ledger (updated during PW implementation)

| Task | Status | Changed files / revision | Tests / evidence | Blocker or next step |
|---|---|---|---|---|
| PW-001 | verified-changed | `docs/workflows/workflow-audit.md` | Audited pinned Pi `0.85.1` (`registerCommand`, `getCommands`, 23 built-in commands with zero collisions, UI hooks) & reusable Rust crates | Proceed to PW-003/004 |
| PW-002 | verified-changed | `workflows/builtin/*.toml` (15 manifests), `crates/harness-workflow/src/native/{mod,catalog}.rs`, `crates/harness-workflow/src/lib.rs` (`b6e6a32`) | `bundled_15_workflow_catalog_loads_validates_and_has_zero_builtin_collisions` & `catalog_rejects_cycles_unbounded_loops_bad_roles_versions_and_resolves_external_collisions` passed (`cargo clippy --locked -D warnings` clean) | Proceed to PW-005..008 |
| PW-003 | verified-changed | `crates/harness-pi/src/{factory,lib,rpc}.rs`, `pi-bridge/src/harness-bridge.ts`, `pi-bridge/tests/bridge_lifecycle.test.mjs`, `crates/harness-pi/tests/native_commands_tests.rs` | `GatewayHttpServer::start_with_extensions`, `/workflows/*` routes, `pi.registerCommand`, `get_commands`, real Pi `0.85.1` registered `/plan` dispatch & `/workflows` prefill passed | Proceed to PW-005..008 |
| PW-004 | verified-changed | `crates/harness-workflow/src/native/{mod,engine}.rs`, `crates/harness-workflow/src/lib.rs` | Durable `WorkflowRunRecord` + monotonic `events.jsonl`, `request_id` idempotency, role fail-closed denial, `approve_run`/`cancel_run`/`resume_run` workspace drift check verified | Proceed to PW-005..008 |

| PW-005 | verified-changed | `crates/harness-workflow/src/native/recipes_p0.rs`, `crates/harness-workflow/tests/native_workflows_p0_tests.rs` | `/onboard` writes/caches `architecture-profile.json` + `repo-map.md`; `/plan` consumes `to-create/`, writes validated draft plan + manifests, persists approval gate, blocks missing input | Proceed to PW-011..013 & PW-009 |
| PW-006 | verified-changed | `crates/harness-workflow/src/native/recipes_p0.rs`, `crates/harness-workflow/src/native/engine.rs`, `crates/harness-workflow/tests/native_workflows_p0_tests.rs` | `/feature` reuses approved plan & DAG dependencies, gates execution behind explicit approval; `/implement` checks approved ticket, contract, SHA QA gate, rejects unknown/unapproved tickets | Proceed to PW-009/014 |
| PW-007 | verified-changed | `crates/harness-workflow/src/native/recipes_p0.rs`, `crates/harness-workflow/tests/native_workflows_p0_tests.rs` | `/debug` (`/fix`) reproduces defect -> writes fix-diff & QA verdict or blocks unreproducible; `/test` runs scoped verification or returns skipped/partial if missing/failing | Proceed to PW-011 & PW-014 |
| PW-008 | verified-changed | `crates/harness-workflow/src/native/recipes_p0.rs`, `crates/harness-workflow/tests/native_workflows_p0_tests.rs` | `/review` strictly read-only on workspace (detects seeded `unwrap()`/secret issues in `REVIEW.md` + `REVIEW-FINDINGS.json`); `/review-loop` caps repair rounds & stops blocked on non-progress | Proceed to PW-009/014 |

| PW-011 | verified-changed | `crates/harness-workflow/src/native/recipes_p1.rs`, `crates/harness-workflow/tests/native_workflows_p1_tests.rs` | `/optimize` enforces metric requirement, capped experiments (`max_experiments=5`), rejects regressions/guard breaks; `/refactor` blocks breaking public contract changes & records `behavior-preservation.json` | Proceed to PW-009/010 |
| PW-012 | verified-changed | `crates/harness-workflow/src/native/recipes_p1.rs`, `crates/harness-workflow/tests/native_workflows_p1_tests.rs` | `/audit` read-only security/finding scan (`AUDIT.md`, `AUDIT-FINDINGS.json`); `/design` read-only unapproved ADR + contract; `/document` docs-only `DOC-VALIDATION.md` | Proceed to PW-009/010 |
| PW-013 | verified-changed | `crates/harness-workflow/src/native/recipes_p1.rs`, `crates/harness-workflow/tests/native_workflows_p1_tests.rs` | `/sync-project` preview (`SYNC-PREVIEW.json`) -> approval gate -> idempotent `MockGitHubAdapter` + SQLite outbox (`SYNC-REPORT.json`); `/release`/`/ship` real QA-gate `Ready`/`NotReady` check without auto-deploy | Proceed to PW-009/010 |

| PW-009 | verified-changed | `crates/harness-cli/src/{cli,workflow_bridge}.rs`, `crates/harness-cli/src/tui/{mod,views}.rs`, `crates/harness-cli/tests/workflow_ux_tests.rs` | Startup `Engineering Workflows` catalog (2-col wide / responsive narrow/medium), role-filtered `/` palette + CLI `workflows list/inspect/run/status/approve/resume/cancel` parity, `--workflows-mode disabled` rollback | Proceed to PW-014..016 |
| PW-010 | verified-changed | `crates/harness-cli/src/workflow_bridge.rs`, `crates/harness-cli/src/tui/{mod,views}.rs`, `crates/harness-cli/tests/workflow_ux_tests.rs` | Live `Native Workflow Runs` stage timeline & waiting-approval surface in TUI, `LiveWorkflowHooks` + real `WorkspaceFsBackend` (`FsBroker`) wired into interactive Pi launcher + `HARNESS_WORKFLOW_CATALOG_PATH` | Proceed to PW-014..016 |

| PW-014 | verified-changed | `crates/harness-workflow/src/native/{catalog,recipes_p0}.rs`, `crates/harness-cli/tests/workflow_security_parity_tests.rs` | Real Pi `0.85.1` `--mode rpc` registers all 15 workflows + aliases + controls, dispatches `/onboard`, `/plan`, `/review` + plain chat parity; traversal/shell-injection/role-escalation/stale-approval tests pass fail-closed | Proceed to PW-015/016 |
| PW-015 | verified-changed | `crates/harness-cli/tests/workflow_benchmarks.rs`, `benchmarks/pi-workflows/results-latest.json`, `docs/workflows/benchmark-report.md` | Measured zero-LLM catalog (`13.88ms` p50), `/onboard` cold/warm (`164.45ms`/`160.54ms`), `/review` (`172.09ms` p50), `/feature` plan-reuse token reduction (`99.20%`, `1244 -> 10`), TUI render (`2.89ms` p50); live LLM benchmarks skipped (`llm_api_key=false`) | Proceed to PW-016 |
| PW-016 | verified-changed | `docs/workflows/{catalog,benchmark-report,operator-guide}.md`, `README.md`, `crates/harness-cli/tests/workflow_ux_tests.rs` | Generated catalog doc matches `WorkflowCatalog::render_markdown_reference()` byte-for-byte; full P0+P1 gates passed; live LLM prompting & live GitHub writes remain environment-gated without credentials | Complete |

Dependencies refer to PW task IDs. P0 may ship before P1; do not activate incomplete recipes. Parallelize independent development tasks only within disjoint write scopes and stable contracts. Existing completed components should be linked to evidence, not re-created. If the related RT tasks are not yet implemented, map their prerequisites and complete only the necessary gaps. Each task must record actual changed files, commands, exit codes, known limitations and evidence in the existing task ledger. Do not mark tasks done because their instructions were generated.

## 9. Verification and benchmarks

Test levels: registry/schema unit tests, bridge protocol contract tests, workflow transition tests with scripted/fake model, policy adversarial tests, actual pinned Pi command registration/invocation smoke tests, existing Rust TUI interaction/snapshot tests, fixture end-to-end runs, and opt-in live model/GitHub tests. A fake model verifies control flow, not model quality; real-provider quality tests need credentials and budget. Record unavailable tests and do not claim they ran.

Required scenarios:
- Startup displays real enabled workflows, slash completion and native commands match catalog, plain chat remains functional, unknown command behaves safely.
- Native Pi and TUI `/feature` dispatch same recipe/version/permissions; duplicate request yields same run rather than duplicate workers.
- PM plan with frontend/backend dependencies creates traceable tickets; approved plan reuse avoids duplicate planning; blocked ticket does not execute.
- `/review` never edits product code; `/review-loop` cannot mark clean after exhausting retries; `/optimize` cannot keep a faster broken candidate or rewrite benchmark guards.
- Missing tools, malformed args, denied approval, stale plan, failed test, provider outage, timeout, cancel and crash/resume produce truthful terminal states. Headless mode never blocks on invisible UI. Remote uncertain outcomes are reconciled before retry.
- Simulate prompt injection from issue descriptions, source comments and skills; direct built-in shell/tool bypass, unauthorized workspace paths, unapproved external mutations and cross-role escalation remain denied. Ensure no secrets in logs, artifacts or startup screen.
- Integration tests verify revisions and evidence hashes rather than accepting model assertions. Verify all existing command and session behavior regressions against previous release.

Compare existing harness manual prompts to new workflows using the same pinned model, fixture revision, budget, tool permissions and test suite. Tasks: small backend fix, cross-stack feature, code review, failure recovery, measured optimization. Repeated trials where practical; report sample count, variance, model/provider differences and environment. Separate deterministic overhead from model/network latency.

Proposed acceptance targets: zero inference calls for catalog/help or deterministic scheduling; zero unauthorized external mutations/false verified completions in tested scenarios; no statistically defensible success-rate degradation; fewer repeated planning/context tokens per verified feature; no meaningful startup/input responsiveness regression; report p50/p95 startup/dispatch/UI latency, token consumption, number of workers, tool schema size, cost per verified task and verified success rate. Use the targets in `PIAGENTRUNTIMEMODIFY.MD` where applicable; establish baseline before setting additional numerical thresholds. Do not optimize raw speed at the expense of verified correctness.

## 10. Release checklist and Antigravity execution instructions

- Audit first; read `AGENTS.md` (or actual case), `REQUIREMENTS.MD`, `TASK.MD`, `PIAGENTRUNTIMEMODIFY.MD` and this file. Inspect source and lockfiles. Verify native Pi integration against pinned API, not just upstream latest. Consult installed skills/subagents as appropriate.
- Implement vertical slice PW-001–005 and PW-009 first: a real `/plan` from Pi to persisted Rust workflow to visible status and artifacts. Then implement remaining P0 dependency order; PW-009 can proceed in parallel after command contract is stable. Do not build all screens before execution works.
- Reuse scheduler, approvals, storage, GitHub, policy, MCP gateway and existing TUI. Extend their contracts only as necessary. Keep the TypeScript bridge thin and trusted; do not duplicate Rust control logic. Run formatting, lint, typechecking and existing tests after each meaningful slice. Add native Pi smoke tests to CI.
- If upstream source modification is necessary, record failing extension/SDK capability test, rationale, minimal patch, upstream commit, license obligations and upgrade/rollback procedure. Package and pin runtime/extension together; don't depend on globally installed arbitrary Pi packages.
- Document every shipped command, its input examples, effective role, mutation class, stages, outputs and limitations. Generate help from the registry; do not maintain several divergent command lists. Include upgrade migration and opt-out/rollback that preserves old sessions and workflow state. Existing users should still be able to use normal Pi chat.
- Report blockers honestly. Finish with actual implementation diff, tests, verification evidence, measured results and remaining tasks; not another design document. The native Pi workflow command path is mandatory for release.

### References to verify against pinned versions

- Feynman official command catalog and delegation behavior: https://feynman.is/docs/reference/slash-commands/
- Feynman source repository (reference interaction only): https://github.com/companion-inc/feynman
- Pi upstream extension API: https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md
- Pi upstream documentation directory (SDK, RPC, resources, templates): https://github.com/earendil-works/pi/tree/main/packages/coding-agent/docs
- Existing local requirements, runtime modification spec and task ledger remain the authority for product policy and actual implementation constraints.

## 11. Start prompt

Read this document and the previous implementation specifications. Treat the current harness and TUI as already implemented, subject to a source audit. Implement the predefined native Pi software engineering workflows described here as a bundled feature of the existing custom runtime. Start with PW-001 and work in dependency order. Make the workflows genuinely executable from native Pi slash commands and from the existing Rust TUI through one authoritative Rust-controlled workflow path. Do not merely add prompts or mock UI. Preserve role boundaries, existing components, approvals, verification and upstream compatibility. Execute tests, collect evidence and benchmark the new workflows against the current harness. Continue through the unblocked tasks; report actual blockers and never fabricate completion.
