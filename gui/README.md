# gui

Local web and sandboxed Electron desktop GUI wrapping the `ohmyfave` CLI over loopback Bearer auth with strict CSP. Styled after the FAVE Solution brand ([ADR-0008](../docs/adr/0008-gui-fave-design-status-and-agent-map.md)).

## Key Files

- [`package.json`](package.json): scripts (`check`, `e2e`, `start`, `desktop`).
- [`build.mjs`](build.mjs): esbuild bundle script.
- [`tsconfig.json`](tsconfig.json): strict TypeScript config.

## Child Folders

- `desktop/`: sandboxed Electron shell (`main.ts`, `preload.ts`).
- `server/`: loopback HTTP/WS server and CLI routes (`routes/`).
- `web/`: Preact UI, Monaco editor, xterm terminal and views (`views/`).
  - `roles.ts`, `status.ts`, `catalog.ts`, `viz/scene.ts`: pure modules (no DOM) for role identity, the state-to-indicator mapping, skill compatibility and the 3D scene math. `tests/design.test.ts` covers them.
  - `structure.ts`: one read model of roles, skills, workflows, MCP tools, runs and sessions, shared by Agents, Agent Map and Skills.
- `tests/`: server, route, store and design unit and integration tests.
- `e2e/`: smoke check (`smoke.mjs`: auth, CSP, WebSocket, real PTY) and the Electron screenshot runner (`shoot.cjs`).

## Agent Manager views

| View | What it shows |
|---|---|
| Inbox | Decisions waiting on you; the left border is severity (amber decide, red blocked/failed, blue in progress). |
| Agents | The 8 roles: one activity badge (Needs you, Working, Session open, Queued, Last run blocked/failed, Idle) and labeled counts. |
| Agent Map | 3D view: God Mode at the center, specialists on a ring, skills orbiting the roles that can load them; optional workflow and MCP server layers. Drag to orbit, scroll or `+`/`-` to zoom, `0` to reset, `Esc` to clear. |
| Skills | Role × skill matrix for every `skills/*/SKILL.md`, coverage per role, and Run in a compatible role. |
| Permissions & Tools | Role profile (capabilities, write scope, approvals) and MCP tools. |

## Design rules

- **Brand** amber/orange is for identity and primary actions only. **Status** colors are for state only. **Role** colors identify who. The three never share a hue (enforced by a test).
- Every status shows an icon and a label. Spinners appear only while work executes. Unknown states show as unknown.
- Skills run only in a role listed in their `compatible_roles`. `runSkill()` in `web/commands.ts` is the single dispatch path.
- The Agent Map respects `prefers-reduced-motion` and has a keyboard and list alternative.

## Verify

```sh
npm run check        # typecheck + unit tests + build
npm run e2e          # build + loopback smoke (401 without token, CSP, WS auth, PTY spawn)
```
