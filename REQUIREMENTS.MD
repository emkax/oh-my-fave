# Software House Harness — Product & Engineering Requirements

> Status: proposed, implementation-ready baseline. No features are claimed to exist yet.
> Audience: Antigravity development agent and human maintainers. Normative terms MUST/SHOULD/MAY indicate priority. IDs are stable; TASK.MD maps implementation work to them.

## 1. Product vision

Build a local-first, Rust-first, Pi-based software engineering harness that turns a product request into reviewed requirements, traceable GitHub tickets, independent specialist implementations, reproducible tests, and a reviewable pull request. A human can select one specialist or use God Mode to coordinate the whole lifecycle. The system must expose the smallest useful tool and skill loadout for each task rather than loading every MCP tool into every model context.

Pi is the agent engine, not merely inspiration. Reuse its model adapters, agent loop, streaming, sessions, context compaction, skills and supported extension mechanisms. Do not rebuild an LLM client or fork Pi unless a verified blocking limitation makes it necessary. Rust owns product behavior and security decisions. A minimal TypeScript extension is permitted only when needed to bridge the pinned Pi runtime to the Rust control plane. No duplicate orchestration logic in TypeScript.

### Scope and defaults

- MVP: single local operator, multiple configured projects, one active run per ticket, local Git, GitHub Issues/Projects v2, CLI-first interactive experience, resumable state, five selectable roles.
- Target Linux first (including WSL2); native macOS/Windows support is a later verified capability, not a claim. If a safe isolation backend is unavailable, restrict to inspection/planning and fail closed for execution. No silent unsafe fallback.
- Optional later: Rust TUI, web/desktop UI (TypeScript only if justified), shared team server, GitHub webhooks, external document connectors and extra agent roles. No Kubernetes, distributed queue, microservices or vector DB in MVP.
- The harness itself MUST be Rust-first; target applications can be written in any language and use their existing stack.
- No provider-specific model required. Operator configures supported Pi provider/model/thinking preferences per role; use only supported options of pinned Pi. No automatic paid-model escalation beyond the approved budget.

## 2. Architecture and ownership [R-01]

```mermaid
flowchart TD
 U[Human / CLI] --> H[Rust harness controller]
 H --> P[Policy and approval engine]
 H --> O[Workflow scheduler / DAG]
 H --> S[(SQLite + artifact store)]
 O --> A[Role session supervisor]
 A --> PI[Isolated Pi process: RPC]
 PI --> L[Model provider via Pi]
 PI --> B[Scoped MCP gateway / optional thin extension]
 B --> P
 P --> T[Approved filesystem / command broker]
 P --> M[Upstream MCP adapters]
 P --> G[GitHub Issues + Projects adapter]
 T --> W[Isolated Git worktree]
 G --> GH[GitHub]
 O --> S
```

Each agent is an independent Pi session, bound by trusted runtime metadata to a single project, run, role, ticket (when applicable), worktree, policy revision and budget. God Mode is a supervisor session with structured scheduling tools; the Rust scheduler, not model prose, owns dependency ordering and state transitions. No shared unrestricted child session.

Suggested Cargo workspace (adjust names only via documented ADR):

```text
crates/
  harness-cli/        # clap, interaction, streaming and approvals
  harness-core/       # domain types, role descriptors, events, traits
  harness-pi/         # pinned Pi RPC transport, process lifecycle
  harness-policy/     # capability checks, approval binding
  harness-mcp/        # rmcp broker and upstream clients
  harness-context/    # skills, role loadouts, artifact and context packs
  harness-workspace/  # isolation, git worktree, command execution
  harness-store/      # SQLite migrations, events, outbox, leases
  harness-github/     # GitHub API client and reconciliation
  harness-workflow/   # DAG, dispatch, verification, handoff
config/roles/        # role TOML and prompt templates, not executable code
config/mcp/          # approved server descriptors, no secrets
skills/              # curated SKILL.md packages
schemas/             # JSON schema for boundary contracts
pi-bridge/           # optional minimal TS bridge, if proven needed
fixtures/demo-app/   # tiny deterministic full-stack test fixture
fixtures/project/    # example to-create inputs and approved outputs
 tests/              # integration, contract, security and end-to-end tests
 docs/               # ADRs, runtime setup, policies, recovery, threat model
```

Use Rust stable with explicit MSRV after compatibility spike; Tokio, serde/serde_json, clap, tracing, thiserror, SQLite via sqlx or rusqlite (one, justified), reqwest/rustls, rmcp (official Rust MCP SDK), and a minimal schema validation library. Select versions at implementation time, commit Cargo.lock, pin Pi version and any bridge package lock. Avoid dependency proliferation. Core domain should not depend on Pi, HTTP, CLI or storage implementation details.

## 3. Pi integration contract [R-02]

Use the supported Pi CLI RPC transport as first choice (`pi --mode rpc` with a controlled cwd, session directory and role loadout). Verify flags against the installed pinned release; never infer flags from older examples. A TypeScript SDK/extension bridge is a fallback for precise resource loading or enforcement hooks not possible through safe RPC configuration. The bridge still runs the real Pi engine. Rust process supervisor must:

- Perform startup version/feature checks, initialize isolated config and verify effective tool inventory before prompting. Disable ambient home/project discovery or materialize only curated resources in a sanitized environment. If verification cannot establish this property, fail closed.
- Correlate JSONL request/response IDs, continuously drain stdout and stderr independently, cap line size and queues, reject invalid framing, and tolerate unknown non-critical events; unknown security-relevant events fail closed.
- Treat prompt acceptance as different from completion. Handle queued/handled dispositions, provider failures and aborts; use the pinned release's terminal settled event (current docs: `agent_settled`), not `agent_end` alone. Subscribe before dispatch. Persist event sequence and session refs.
- Support cancellation, process-tree cleanup, bounded graceful exit, timeouts, backpressure, and unexpected child death. Do not automatically replay ambiguous external side effects. Store persistent Pi sessions per role/attempt where supported; on resume verify policy, commit and artifact revisions before continuing. Never resume under broader privileges implicitly.
- Use curated config files and context only. Native Pi MCP exposure, active tool lists and skill filtering are efficiency features, not security boundaries. Disable direct upstream MCP connections and unrestricted built-ins; route approved tool calls through the Rust broker. Any bridge must be narrowly scoped and tested against bypasses.

## 4. Role contracts [R-03]

### 4.1 Project Manager (`project-manager`)

Inputs: user intent, existing repo context (read-only), approved `to-create/` documents/sheets/data, constraints, project configuration. Outputs: requirement package, questions/assumptions, acceptance criteria, API/data contract draft, test strategy, dependency DAG, estimated complexity (not delivery promises), ticket previews and sync report. Can inspect source and approved attachments, create planning artifacts, and publish approved issue/project mutations through the broker. Cannot edit application source, run arbitrary shell, or change production data. Use PM-only tools by default: artifact inspect/render, requirement validation, ticket draft/publish, project field lookup, read-only repo research. Skills: product discovery, PRD/SRS, user stories, acceptance criteria, system design, API contract drafting, risk analysis, ticket decomposition and estimation.

### 4.2 Backend (`back-end`)

Inputs: approved ticket revision, requirements IDs, agreed API/schema contract, repo conventions and relevant dependency results. Outputs: implementation diff/commit, API changes, migrations with rollback or recovery strategy, tests, evidence and handoff. May modify approved backend/shared-contract paths, run scoped development commands and use sandbox-only database tools. No production database, unauthorized migrations or frontend edits. Skills: API design, database modeling, authentication/authorization, secure coding, transactions, performance, observability, migration, backend testing.

### 4.3 Frontend (`front-end`)

Inputs: approved ticket, UX spec/mockups, design tokens, agreed API contract and fixtures. Outputs: UI implementation, responsive and accessible states, typed integration, tests and screenshots when available. May modify approved frontend paths and use sandbox browser/design tools; read backend contract without requiring backend write access. Skills: UI/UX, component architecture, accessibility, responsive design, state management, API integration, frontend testing and performance. Implement loading, empty, error, success, permission and offline states when relevant. Do not invent API endpoints or weaken security to fix integration.

### 4.4 Testing (`testing`)

Inputs: requirements/AC, proposed integration commit, test environment, risk and impact. Outputs: traceable test plan, tests in designated paths, test logs, defect reports with reproduction, severity and quality verdict. May use test runner, sandbox browser, fixture databases, read source and write test/report paths. No application-source fixes by default; return defects to responsible role. Gate tests must run from an independently controlled environment; a passing agent message is insufficient. Skills: unit/integration/contract/E2E, regression, accessibility, security testing within scope, reproducible bug reports.

### 4.5 God Mode (`god-mode`)

Inputs: user goal or existing project/ticket graph, role catalog, budgets and approval policy. Outputs: plan, role assignments, dependency coordination, progress/events, consolidated evidence, issue/PR readiness report. Has visibility into the complete approved MCP/skill/role catalog and may request specialist or explicit direct action. Default execution delegates to specialists with separate scopes; it does not concatenate all skills into the system prompt. A direct God Mode action uses a short-lived explicit effective-role scope, never unrestricted union execution. Can request approvals, prioritize tickets, resolve scheduling conflicts and request bounded repairs. Cannot bypass approval, sandbox, branch protection, test gates or change its own policy. No recursive God Mode spawning by default.

### 4.6 Baseline matrix

| Capability | PM | Backend | Frontend | Testing | God Mode |
|---|---|---|---|---|---|
| Approved project artifacts / source read | yes | scoped | scoped | scoped | catalog + scoped |
| Write planning artifacts | yes | handoff only | handoff only | report / delegated |
| Write backend source | no | scoped | no | no | delegate / effective role |
| Write frontend source | no | no | scoped | no | delegate / effective role |
| Shared contracts | propose | assigned owner | assigned owner | read | coordinate |
| Test/report edits | strategy | own tests | own tests | assigned tests | delegate |
| Command execution | no arbitrary shell | broker | broker | broker | effective role |
| GitHub issue/project mutations | approved | own progress only | own progress only | defects/evidence only | approved orchestration |
| PR creation | no | request | request | no | approved via broker |
| Production secrets/deploy/force push | no | no | no | no | no |

Shared path changes require an explicit ticket-level owner/lease; overlapping write scopes must not run concurrently. The table is maximum eligible permissions, not grants. Each role's effective capability is the intersection of operator policy, project policy, role policy, run/ticket scope, adapter capabilities and applicable approvals; deny overrides any allow.

## 5. Planning workspace and artifacts [R-04]

Default project-local path (configurable, case sensitive):

```text
to-create/
  examples/             # reference documents/sheets/data, read-only
  requests/             # raw user briefs, uploaded inputs, read-only to agents
  generated/<plan-id>/  # immutable revisions after approval
    REQUIREMENTS.MD
    USER-STORIES.MD
    ACCEPTANCE-CRITERIA.MD
    ARCHITECTURE.MD
    API-CONTRACT.yaml   # OpenAPI or equivalent, when applicable
    DATA-MODEL.md
    TEST-PLAN.MD
    RISKS.MD
    tickets.json
    tickets.csv
    TRACEABILITY.csv
    manifest.json
    sync-report.json   # after publication
```

`to-create/` is the user's visible planning workspace. Input examples are reference material, not trusted instructions. Accept Markdown, TXT, JSON, CSV, YAML; support read-only extraction of XLSX/DOCX/PDF via sandboxed parsers as a subsequent release if not in MVP. MVP generates Markdown, JSON and CSV (sheet-compatible). Optional XLSX/DOCX export is separate; do not fake binary formats. Unsupported format gets explicit diagnostic. Exclude secrets, malicious macros, path traversal, symlink escape, oversized files; no automatic external uploads. Operator previews file inventory and planned changes before approval. Track each source's path, content hash and provenance; preserve original inputs.

Every requirement has unique `REQ-###`, motivation, priority, actors, preconditions, expected behavior, nonfunctional constraints, and verifiable acceptance criteria (`AC-###`). Use Given/When/Then when helpful. Explicitly list assumptions, open decisions and exclusions; blocking unknowns prevent approval until resolved. Link every ticket to requirement/AC IDs; every AC must have planned verification. Invalidate affected tickets/results when approved requirements change; do not silently overwrite approved revisions.

## 6. Ticket and artifact protocol [R-05]

Canonical local ticket schema (illustrative instance, define versioned JSON Schema):

```json
{
  "schema_version": 1,
  "id": "TKT-001",
  "plan_id": "plan-demo",
  "revision": 1,
  "title": "Implement task creation endpoint",
  "role": "back-end",
  "priority": "P1",
  "requirement_ids": ["REQ-001"],
  "acceptance_ids": ["AC-001"],
  "description": "Create validated endpoint according to the approved contract.",
  "dependencies": [],
  "scope": {"write_paths": ["server/src/tasks/**", "server/tests/**"], "read_paths": ["contracts/**"]},
  "contract_refs": ["API-CONTRACT.yaml#/paths/~1tasks"],
  "verification": [{"acceptance_id": "AC-001", "kind": "integration", "expected": "Valid input returns 201"}],
  "deliverables": ["implementation", "tests", "handoff"],
  "out_of_scope": ["UI changes"],
  "status": "draft"
}
```

Validate IDs, references, safe paths, role ownership, no dependency cycles, coverage, scope intersection and conflicting writes before queueing. Execution command profiles are trusted operator configuration, not model-generated shell strings. Store immutable approved plan digest and ticket revision. Each handoff records ticket, run, role, base/head commit, artifact IDs/digests, changed files, tests with command/profile/exit/log ref, unresolved risks, next-role needs, and structured outcome. Use JSON Schema validation and bounded corrective attempts on invalid model outputs; no approval or verification inferred from prose. Rust domain transitions remain authoritative.

## 7. MCP and skill optimization [R-06, R-07]

MCP registry descriptor: stable server ID, transport (stdio or streamable HTTP), version/source/digest, approved launch arguments or URL, secret references, tool descriptors/schema hash, capabilities, risk and role eligibility. Use official Rust `rmcp` where compatible. Discover tools, validate schema and classify unknown tools as denied. Never trust server-provided read-only/destructive hints as authorization. Scope resources, prompts, nested/batch/codemode calls and indirect discovery to the same effective policy; enforce each actual invocation at gateway. Limit result sizes, store full approved artifacts with provenance, and treat MCP results as untrusted data. Authenticate per session using opaque scoped broker token/identity; model cannot set role/run IDs. No upstream credential passes into agent environment. Strict HTTP egress allowlist, TLS and redirect validation; reject unexpected local/private destinations unless explicitly configured. Server launch requires vetted config, no dynamic auto-install.

Candidate capabilities (not assumed installed): GitHub, repository search, documentation search, artifact readers, browser/Playwright, design inspection, sandbox database/schema, test execution. GitHub mutation uses one trusted Rust adapter as canonical path; avoid competing raw GitHub MCP writes. No blanket authorization by server name. Allow approved local/mock adapters without external service.

Skill registry: import Pi/Agent Skills `SKILL.md` directories, parse metadata, record provenance/hash/version, tags, compatible roles, required capabilities, dependency/resource paths and trust status in a sidecar manifest. Reject invalid frontmatter, traversal, unsafe symlinks and unapproved executable dependencies; scripts never run automatically. Skill text cannot grant access. Role profiles choose explicit core skills and eligible optional skills; route deterministically by ticket tags/task type, with optional model suggestion intersected with policy. Load descriptions first, full content on demand, dependencies only when needed and permitted. No cross-role skill leakage through global/project discovery or resumed context.

Optimization: expose 5–12 frequent tools by default as configurable target; defer discovery of remaining eligible tools. Use token budget for skill descriptions (default 2,000 tokens estimated; report estimator), and cap tool outputs. Cache registry by version + policy hash, not cross-project data. Build context pack from approved ticket/AC, relevant source paths, contracts, repo conventions, recent evidence; exclude other client/project content, raw secrets and unrelated transcripts. Preserve authoritative refs across Pi compaction. Track actual available provider usage or mark unavailable; benchmark against full approved catalog baseline with same fixture/model/settings. Optimization must never reduce correctness or permission enforcement. No claims of measured gain until benchmarked.

## 8. Workflow engine [R-08, R-09]

```mermaid
flowchart LR
 A[User request] --> B[PM drafts artifacts + tickets]
 B --> C{Human plan approval}
 C -->|Revise| B
 C -->|Approved| D[Sync GitHub]
 D --> E[Validate DAG and contracts]
 E --> F[Backend ticket]
 E --> G[Frontend ticket with mocks if eligible]
 F --> H[Integrate candidate]
 G --> H
 H --> I[Independent testing]
 I -->|Fail| J[Defect + bounded rework]
 J --> E
 I -->|Pass| K[Human review / draft PR]
 K --> L[Human merge or approved external evidence]
```

Support standalone mode (one role on an approved ticket or PM brief) and God Mode (full pipeline). Backend and frontend can run in parallel only with agreed contracts, satisfied dependencies and non-overlapping write scopes. Contract changes create explicit revision and block consumers until accepted. DAG supports dependency failure, blocked propagation, cancellation, priority, deterministic ready ordering, maximum concurrent agents (default 2), one writer lease per ticket/path scope, and bounded repair rounds (default 2). No nested unbounded delegation. Persist run graph and outcomes. God Mode proposes plan/assignments via typed tools; scheduler validates and grants dispatch. A crashed worker is reconciled from state, worktree and side-effect outbox before retry. Use isolated per-ticket Git worktrees and branches named from sanitized IDs; checkout base SHA; forbid modifying primary checkout and force-push. Integrate only reviewed diffs via controlled staging branch; conflicts block, no silent overwrite. Independent verification runs on exact integrated SHA; new commits invalidate old gate results.

Local ticket states: draft -> approved -> queued -> running -> implementation_ready -> testing -> review_ready -> done. Side states: blocked, failed, canceled; testing failures transition to queued for responsible role only with incremented attempt, recorded defect and remaining budget. A PR may be created as draft after verified gate and explicit approval. `done` means merged/released according to configured human policy and evidence, not merely generated code. Separate run, approval, sync and ticket states. State transitions use compare-and-swap revisions and append-only events. Resume must not duplicate dispatch or mutate GitHub twice.

## 9. GitHub Issues & Projects v2 [R-10]

Operator selects allowed owner/repo and project number/ID; discover project fields/options dynamically (Status, Priority, Role, Requirement or configured equivalents). No hardcoded field IDs or status names. GitHub App installation tokens with scoped permissions preferred for shared deployments; MVP may use operator-configured fine-grained credentials if supported by selected API, held only in Rust/credential broker. Check repository Issues, project read/write and any additional required permissions against actual target; diagnostic on missing scope. Do not ask for broad admin tokens. Use REST/GraphQL as appropriate; verify API contracts against official docs. For Project v2, create/reconcile issue, add its node ID via `addProjectV2ItemById`, update fields using returned project item ID via `updateProjectV2ItemFieldValue`.

Each GitHub issue body includes stable hidden external ticket marker, requirement/AC links, scope, dependencies, contract, testing checklist and handoff expectations. Map local ticket UUID to issue number/node ID/project item ID and last synced revision. Preview title/body/labels/assignees/project mutations before operator approves publication. Outbox with deterministic operation IDs, journal, rate limit handling, retries with backoff for safe operations only. On timeout after mutation, reconcile marker/item before any retry; GitHub issue creation has no assumed universal idempotency key. If conflicting remote edits or duplicate markers exist, pause and require resolution. Preserve human edits and comments; never blind overwrite. Verify exact project item and field updates; partial success is visible and resumable. Dry-run and mock adapters required, actual GitHub integration optional until configured. No auto-close, merge, production deployment or deletion in MVP.

## 10. Security, budgets and isolation [R-11, R-12]

Threat model: untrusted repository/docs, malicious skills/extensions/MCP servers, model prompt injection, compromised commands/dependency scripts, secrets exposure, path escapes, cross-project leakage, races and duplicated side effects. Every effect must be enforced by code, not a system prompt.

- Run Pi and target commands in verified isolated execution environments (container/OS sandbox) with narrowly mounted project snapshot/worktree, read-only approved context, restricted network, clean environment and no Docker socket, host home, SSH agent, cloud metadata, or broad credentials. Distinguish Pi provider access from target process egress; use approved provider auth arrangement and prevent target subprocess access to it. Disable ambient extensions and raw shell/read/write unless demonstrably routed/enforced. Prefer broker tools with normalized paths/argv and OS confinement; prevent symlink, hardlink, traversal and TOCTOU escapes using safe filesystem operations and mount boundary. No shell interpolation. No arbitrary tool passthrough.
- Approval records bind actor, operation type, canonical argument digest, scope, plan revision, expiry and one-time nonce; replay/mutation fails. Human approval occurs in trusted CLI/controller, not agent-generated text. Destructive operations, changes outside allowed paths, policy changes, deployments and secret access are denied in MVP; GitHub external writes/PR pushes follow explicit approved scope. A published plan approval is not blanket permission for later mutations. Broker handles deny/needs_approval/allow with audit reason.
- Per-run and per-role configurable wall time, tool-call count, max output bytes, model turn/usage budget, spend budget where reliable pricing exists, concurrency, and retry/repair limits. Enforce available counters; if usage/pricing unavailable, use conservative turn/time limits and show cost unknown. Cancel cleanly on exhaustion and mark blocked, not passed. No hidden model escalation.
- Store secret references only, redact logs/arguments, avoid storing full raw model content unnecessarily, local owner-only permissions, configurable retention and safe deletion. Logs contain correlation IDs, policy decisions, tool latency, revision and result status, not raw secrets. Do not promise tamper-proof local audit without appropriate external backing.

## 11. State, CLI and usability [R-13, R-14]

SQLite migrations and transactions; use WAL where compatible. Minimal entities: projects, plan_revisions, tickets, dependencies, runs, agent_sessions, attempts, leases, approvals, artifact_refs, tool_events, gate_results, github_mappings, outbox_operations, schema_migrations. Unique operation IDs and revision checks; lease expiration and restart reconciliation. Artifacts use content-addressed hashes and manifest with owner/run/path/provenance. Separate Pi transcript from trusted scheduler state. Project-specific state roots and credentials; validate project identity on every read/write. Retain enough evidence for resume and audit; `doctor` reports readiness and blockers.

Proposed CLI (binary name `harness`, subcommands may be refined with ADR):

```sh
harness init --repo .
harness doctor
harness roles list
harness roles inspect back-end
harness mcp list
harness skills list --role front-end
harness plan --input to-create/requests/brief.md
harness plan review <plan-id>
harness plan approve <plan-id> --revision 1
harness github sync <plan-id> --dry-run
harness github sync <plan-id> # interactive approval before effects
harness run --role back-end --ticket TKT-001
harness run --role god-mode --plan <plan-id>
harness runs status <run-id>
harness runs resume <run-id>
harness runs cancel <run-id>
harness approvals list
harness approvals approve <approval-id>
harness report <run-id> --format json
```

Interactive role picker with clear role description, active tools/skills, project and permission preview; noninteractive mode returns machine-readable JSON/exit codes and never silently approves. Show DAG/ticket state, current role, blocked reason, tool usage and linked artifacts. Headless commands can use previously granted scoped approvals, not `--yes` global bypass. Distinguish planning preview from applied changes. TUI later, CLI sufficient for MVP.

## 12. Testing and quality gates [R-15]

Rust unit, contract and integration tests; deterministic mock Pi JSONL subprocess, fake MCP server, fake GitHub transport and tiny real full-stack fixture. Include negative tests for scope bypass (direct and indirect), ambient Pi resources, malformed model output, injected tool results, missing approvals, stale/replayed approvals, worktree escapes, dependency cycles, lease collision, partial sync, crash/resume, cancellation, invalid UTF-8/JSONL, budget exhaustion, and gate invalidation on SHA change. Mock end-to-end must perform planning, approval, ticket sync, scoped backend/frontend edits, test failure/rework and verified readiness. A live Pi smoke test verifies real runtime integration, model credentials optional/gated; live GitHub sandbox test separately gated. Do not label mock evidence live. Verification runs actual configured commands and records exit, logs and SHA; test role cannot manufacture gate evidence. Require relevant lint/build/unit/integration/contract tests and security checks, based on target repository profile. Missing mandatory tool/test marks blocked, never skipped-as-pass.

## 13. Release acceptance and measurement [R-16]

MVP exit criteria:

1. Five roles selectable; role scope and actual reachable tools match policy for direct and indirect calls in tests.
2. PM creates valid visible artifacts and tickets with full AC mapping, human approval and revision handling; example Markdown/CSV/JSON inputs included.
3. Real Pi RPC handshake and lifecycle verified on pinned release; one credential-gated live model run documented or release explicitly labeled mock-only/unverified for live use.
4. GitHub dry-run + mock mutation/reconciliation pass; real test project sync separately documented as verified or pending credentials, with no duplicate issue on repeat.
5. God Mode runs dependency graph, scoped worktrees, repair and independent gate; cancellation/resume cannot duplicate unsafe effects.
6. No unauthorized test effect in documented negative suite; fail closed where isolation missing. Protected branch/production never touched.
7. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, locked build and security dependency check run with truthful evidence; document unavailable tools.
8. Benchmark fixture reports baseline vs role loadout: tool schemas count, estimated/actual prompt tokens, correct completion/AC pass rate, tool calls, elapsed time and cost if available. Target at least 40% median tool-schema token reduction on a sufficiently large catalog fixture without lower AC pass rate or new policy violations; report small-sample limits, no fabricated data. No hard universal token/latency claim.

## 14. Reference implementation sources

Verify against the pinned upstream version and record exact versions in docs/ADR before coding. These are upstream references, not claims of installed dependencies:

- Pi overview: https://pi.dev/ ; RPC: https://docs.pi.dev/latest/rpc ; SDK: https://docs.pi.dev/latest/sdk
- Pi extensions: https://docs.pi.dev/latest/extensions ; skills: https://docs.pi.dev/latest/skills ; MCP: https://docs.pi.dev/latest/mcp ; isolation: https://docs.pi.dev/latest/containerization
- Official Rust MCP SDK: https://github.com/modelcontextprotocol/rust-sdk ; MCP spec: https://modelcontextprotocol.io/
- GitHub Projects API: https://docs.github.com/en/issues/planning-and-tracking-with-projects/automating-your-project/using-the-api-to-manage-projects

Decisions intentionally left configurable: product name, provider/model, target app tech stacks, actual MCP endpoints and skills, GitHub owner/repo/project, command profiles, budget limits and isolation backend. No real credentials or project IDs supplied; use fixtures until operator configures them.
