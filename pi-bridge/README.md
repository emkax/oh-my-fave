# pi-bridge

Thin TypeScript extension bridge connecting pinned Pi `0.85.1` to the OhMyFAVE localhost Rust MCP/policy gateway and TUI branding.

## Key Files

- [`package.json`](package.json) — Bridge package manifest and test scripts.
- [`tsconfig.json`](tsconfig.json) — Strict TypeScript compiler configuration.

## Child Folders

- `src/` — `harness-bridge.ts` extension (no duplicated orchestration or policy logic).
- `tests/` — Branding and bridge protocol unit tests.
