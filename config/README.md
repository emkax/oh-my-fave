# config

Declarative runtime configuration for roles, approved MCP servers, workflow templates, and the pinned Pi runtime.

## Key Files

- [`pi-runtime.json`](pi-runtime.json) — Pinned upstream Pi runtime metadata.

## Child Folders

- [`roles/`](roles/README.md) — Built-in role capability profiles (TOML).
- [`mcp/`](mcp/README.md) — Vetted MCP server descriptors (no secrets).
- `templates/` — Versioned workflow DAG templates (`feature`, `bugfix`, `refactor`).
