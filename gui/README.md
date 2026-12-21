# gui

Local web and sandboxed Electron desktop GUI wrapping the `ohmyfave` CLI over loopback Bearer auth with strict CSP.

## Key Files

- [`package.json`](package.json) — Scripts (`check`, `e2e`, `start`, `electron`).
- [`build.mjs`](build.mjs) — Frontend bundle script.
- [`tsconfig.json`](tsconfig.json) — TypeScript config.

## Child Folders

- `desktop/` — Sandboxed Electron shell (`main.ts`, `preload.ts`).
- `server/` — Loopback HTTP/WS server and CLI routes (`routes/`).
- `web/` — Preact UI components, Monaco editor, xterm terminal, and views (`views/`).
- `tests/` — Server/route/store unit and integration tests.
- `e2e/` — Smoke and screenshot verification scripts.
