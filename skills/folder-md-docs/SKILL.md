---
name: folder-md-docs
description: Keep concise .md guides (<12 KB, valid relative links) in every non-empty project folder when creating, moving, or auditing directories.
---

# Folder Markdown Docs

Every non-empty source-controlled folder acts as a lightweight navigation node so agents can orient fast without reading full source trees.

## Rules
- Keep a folder's existing `.md` guide (`README.md`, `INDEX.md`, `AGENTS.md`, `ARCHITECTURE.md`) when present; otherwise add a concise `README.md`.
- **Never** write guides inside `.git/`, `target/`, `node_modules/`, `dist/`, `build/`, `.harness-state/`, `.ohmyfave/`, `.next/`, `vendor/`, `__pycache__/`, `.venv/`, `out/`, or `coverage/`; skip empty folders.
- Update the folder's guide in the same change that adds, removes, renames, or redirects its files.
- Preserve unrelated existing prose; extend instead of overwriting. Never invent behavior not verified in code or config.
- Stay strictly within your role's `allowed_write_globs`; report out-of-scope missing folders so the owning role or `god-mode` can delegate them.

## Concise Guide Template (< 12 KB)
1. `# <folder-name>` — title.
2. **Purpose (1–2 sentences):** what this folder owns and why it exists (keep the first prose line crisp — scanners extract the first 2 KB for `# Workspace Map`).
3. **`## Key Files`:** bulleted relative links to primary entry points (e.g. `lib.rs`, `index.ts`, `Cargo.toml`, `schema.json`).
4. **`## Child Folders`:** bulleted relative links to child folders and their `.md` guides (e.g. `[routes/](routes/README.md)`).

## Quality Bar & Verification
- Target `< 12 KB` per folder guide; move deep tutorials/ADRs into `docs/` and link to them.
- Zero broken relative links (`[text](relative/path)` must resolve inside the repo root).
- Zero empty/stub guides.
- Verify with `ohmyfave structure audit --dir <root> [--role <role>] [--strict]` or `ohmyfave structure scaffold` (dry-run first, then `--apply`).
- In `ohmyfave-agent`, run `/map [depth]` to confirm updated summaries appear cleanly.
- Report any remaining out-of-scope missing guides in your handoff.
