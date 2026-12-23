# ADR-0008: FAVE Design System, Truthful Status Model, Skills View and 3D Agent Map

- **Status:** Accepted
- **Date:** 2026-12-23
- **Scope:** `gui/` only. Extends [ADR-0005](0005-desktop-gui.md). No Rust crate, CLI, schema or policy change.

## Context

The operator asked to refactor the desktop/web GUI:

1. Replace the neon look with the FAVE Solution brand (favesolution.com).
2. Fix symbols and indicators that did not represent the actual state.
3. Visualize skills and the agent structure, including a 3D view.
4. Keep every existing skill usable and compatible with the current runtimes.

Problems found in the previous GUI:

| Indicator | What it showed | Why it was wrong |
|---|---|---|
| `queued`, `implementation_ready` | Spinning "running" icon | Nothing was executing. |
| Ticket `approved`, `review_ready` | Green "done" check | Approved tickets have not started; review-ready tickets still wait on a reviewer. |
| `paused` | Same amber clock as approvals | A paused run needs a resume, not a decision. |
| `cancelled` vs `blocked` | Same circle-slash icon | Different outcomes, one icon. |
| Unused operator approval | "Waiting approval" badge | It was already granted and usable. |
| `inconclusive` verdict | Gray "off" | It needs a human look. |
| Unknown state strings | Silently gray | Looked like "not started". |
| Workflow timeline | Every dot the same accent | No link to the event's state. |
| Agent card stats | Unlabeled icon + number row | Hard to read the numbers as tools, capabilities, workflows or runs. |
| God Mode role color | Salmon red | Read as an error next to failed badges. |
| Launch buttons | "native Rust agent" or "guarded Pi" hard-coded | The server picks the backend from settings and binary presence. |

Two compatibility defects also surfaced:

- The sidebar "Show all" list and the command palette sent `/skill:<name>` to the selected role even when that role is not in the skill's `compatible_roles`. The native agent (`harness-agent/src/runtime.rs` `expand_input`) only expands skills that the session role can load, so the skill arrived as plain text.
- The built server (`dist/server/main.mjs`) could not open any terminal. esbuild's ESM output turns `require` into a shim that throws `Dynamic require of "node-pty" is not supported`, so every terminal, agent launch and `/skill:` run failed with "request failed". This was present on `origin/main` (`e90c572`) before this change.

## Decision

### Brand and design tokens

Taken from the live site CSS (`/_next/static/css/823e3def81a0d5c2.css`) and computed styles:

- Surfaces `#0c0c0c` (body) and `#111111`–`#262626` (cards), hairlines as white at 6–18% alpha.
- Inter (variable), bundled from `@fontsource-variable/inter@5.3.2` (OFL-1.1, no install scripts, no dependencies) so CSP `font-src 'self'` holds and no network font is fetched.
- Slate secondary text `#9ba8c6`, white headings with a white-to-slate gradient.
- Brand gradient `#fab80c → #ed8747 → #d55801` for primary pill buttons (the site's "Contact Us"), focus, the selected nav item and the logo.
- Pill-shaped controls and segmented toggles like the site navigation.
- A new vector favicon based on the FAVE bar mark (amber bars, slate pills).

Color has three separate jobs, and the hues never overlap:

- **Brand** (amber/orange): identity and primary actions.
- **Status** (green `#4ade80`, blue `#60a5fa`, light blue `#93c5fd`, amber `#fbbf24`, slate `#cbd5e1`, red `#f87171`, gray): state only.
- **Role** (`web/roles.ts`): who. A unit test requires every role color to be more than 60 RGB units from every status color.

### Status model (`web/status.ts`)

One pure mapping from every serde value of `WorkflowRunState`, `StageStatus`, `WorkflowOutcomeVerdict`, `GateVerdict`, `TicketStatus`, `PlanStatus`, `RunStatus` and `OutboxStatus` (plus policy decisions, approvals and PTY sessions) to a tone, an icon, a label and a one-sentence hint. The rules:

- A spinner appears only while work executes (`running`, `verifying`, `testing`, `in_flight`).
- Context changes meaning: an approved ticket is "queued"; an approved plan is "done".
- Blocked and failed use different icons; cancelled and skipped differ from both.
- Unknown values render as unknown, with the raw value and a question-mark icon.
- Every badge has an icon and text. In SVG and canvas, the status glyph's shape carries the state (check, dot, dashed ring, ring with dot, bars, slashed ring, x, square), so it still reads in grayscale.

`agentActivity()` gives each role one headline status in priority order: waiting on the operator, executing, interactive session open, queued, last run blocked or failed, paused, idle. The counts stay visible next to it.

### Skills view and compatibility (`web/catalog.ts`, `web/views/skills.tsx`)

- Lists all skills from `GET /api/skills` (`ohmyfave skills list --skills-dir=./skills`) as a role × skill matrix grouped by scope (universal, per specialist, shared, God Mode only), with coverage per role and the index token estimate. The label says "index size" because `estimated_tokens` covers the name and description only, not the full `SKILL.md`.
- `resolveSkillRole()` keeps the selected role when it can load the skill. Otherwise it picks the skill's own specialist, then God Mode, and tells the operator. `runSkill()` is now the only skill dispatch path (Skills view, Agent Map, sidebar, agent panel, palette). It also validates the name against harness-context's `validate_skill_name` rule before typing into a PTY.

### Agent Map (`web/viz/scene.ts`, `web/views/map.tsx`)

- **3D layout:** God Mode at the center, seven specialists on a ring, skills orbiting the roles that can load them (universal skills above the hub). Optional layers add the 15 workflows (linked to eligible roles) and the MCP servers (linked to the roles the registry lists).
- **Rendering:** Canvas 2D over a pure perspective projection with painter's-order depth sorting, picking, depth fog and focus dimming. No WebGL or 3D library was added (no new runtime dependency, no CSP change, nothing to vet beyond about 300 lines of tested math).
- **Status rings:** status ring and glyph from `agentActivity()`. A ring animates only while a run executes. Auto-rotation is off when `prefers-reduced-motion` is set, and the operator can toggle it.
- **Accessibility:** keyboard orbit and zoom on the stage; a side list holds the same nodes as buttons; the inspector shows profile limits (write scope, tools, capabilities, delegation) and offers Launch, Permissions, and a compatible Run.

### Runtime fix

`server/terminals.ts` loads node-pty with `createRequire(__filename | import.meta.url)` and never references `require` directly. `e2e/smoke.mjs` now opens a real PTY through the built server. That check fails on the previous build and passes with the fix.

## Alternatives considered

| Option | Verdict |
|---|---|
| three.js / WebGL for the map | Rejected: new dependency and GPU-dependent rendering in a sandboxed Electron with hardware acceleration often off; the structure is about 60 nodes, which Canvas 2D handles easily. |
| CSS 3D transforms | Rejected: no depth sorting or picking for many nodes, and hard to test. |
| Google Fonts for Inter | Rejected: violates `font-src 'self'` and works offline only with a local copy. |
| Keep per-call-site skill dispatch | Rejected: it caused the incompatible-role bug. |
| Restyle the Rust TUIs to match | Deferred: needs Rust rebuilds (ADR-0005 low-disk constraint) and a separate decision. The TUIs keep their palette inside terminals. |

## Security implications

- No change to the trust boundary, the token, CSP, Host or Origin checks, or the CLI argv construction.
- Skill names are validated before they are typed into a PTY. Role routing only narrows to roles the manifest allows. Skills still grant no permissions, and the Rust policy engine remains the enforcement point.
- The new font package ships only CSS and woff2 files and is pinned exactly in `package.json` and `package-lock.json`.

## Verification

See the TASK.MD ledger entry `H-046`: `npm run typecheck`, `npm test` (93 tests, 19 new), `npm run build`, `npm run e2e` (including the PTY regression), and 20 Electron UI assertions with 0 console errors. A real `ohmyfave-agent` cross-check confirmed that all 29 skills × 8 selected roles route to a role that registers the skill (232/232), and that `/skill:backend-api-design` run from the GUI with Testing selected was expanded by a Back-end native agent session.

## Rollback

Revert the `gui/` changes. No stored state, settings schema or Rust behavior depends on them. `localStorage` keys added (`ohmyfave.ui.mapLayers`, `ohmyfave.ui.mapAutoRotate`) are ignored by older builds.
