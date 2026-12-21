# ADR-0007: Folder Structure & Agent Navigation Architecture

- **Status:** Accepted
- **Date:** 2026-12-21
- **Requirements:** R-04, R-05, R-07, R-11, R-14, R-15

## Context

Agents working inside large repositories waste significant prompt tokens and tool calls repeatedly listing directories and reading entire documentation files just to orient themselves. Conversely, undocumented folders cause specialists to miss entry points, cross write-scope boundaries, or invent duplicate files.

The repository already introduced `skills/folder-md-docs/SKILL.md` ("every source-controlled folder must contain a Markdown guide"), but there was no fast Rust scanner, token-budgeted navigation map, automated audit gate, generated-plan folder blueprint, or role-scoped scaffolder enforcing it.

## Decision

Implement a fast, deterministic, token-efficient **Folder Structure & Navigation Layer** spanning four crates:

1. **`harness-context::structure`** (`crates/harness-context/src/structure.rs`):
   - Single-pass, symlink-safe scanner skipping VCS/dependency/build/cache directories (`IGNORED_DIR_NAMES`) and empty folders.
   - Reads **at most 2,048 bytes** from the head of each folder's primary `.md` guide (`README.md` > `README.MD` > `INDEX.md` > `AGENTS.md` > `AGENTS.MD` > `ARCHITECTURE.md` > `ARCHITECTURE.MD` > first `*.md`) to extract a 1-line summary (skipping YAML frontmatter, headings, comments, badges, and tables).
   - Flags `MissingGuide`, `EmptyGuide`, `OversizedGuide` (>12 KB), and `BrokenLink` (relative Markdown links to missing targets or paths escaping root).
   - Renders a dense, token-budgeted compact tree map (`render_compact_map(max_tokens, role_filter)`) prioritizing depth 0–1 and the active role's owned directories.
   - Provides non-overwriting, policy-scoped scaffolding (`scaffold_missing_folder_guides`): defaults to `dry_run = true` and strictly enforces `RoleProfile::allowed_write_globs` when `role_filter` is set (out-of-scope folders are reported, never written).
   - Adds `ContextLayerKind::FolderNavigation` as a **stable-prefix, optional** layer in `TaskContextManifest` (prompt-cache friendly, safely droppable under tight budgets) and populates `ContextPack.folder_map` (depth 4, max 400 tokens).

2. **`harness-agent::nav`** (`crates/harness-agent/src/nav.rs`):
   - Self-contained (zero workspace crate deps per ADR-0006) gitignore-aware 2 KB prefix scanner injecting `# Workspace Map` into the system prompt (depth 3, max 500 tokens).
   - Adds `/map [depth]` slash command (zero LLM calls) and optional `summaries: true` flag on `LsTool`.

3. **`harness-workflow`**:
   - `init_to_create_workspace` idempotently creates concise `README.md` guides in `to-create/`, `requests/`, `examples/`, and `generated/`.
   - `pm.rs` emits `README.md` (reading order hub) and `FOLDER-STRUCTURE.md` (target folder ownership blueprint derived from ticket `write_paths`) inside `to-create/generated/<plan-id>/`, both policy-checked and SHA-256 hashed in `manifest.json` while keeping `planned_pm_output_filenames()` at 12 core artifacts.
   - `verify_folder_structure_gate` exposes deterministic QA auditing on any worktree/integrated SHA.

4. **`harness-cli` (`ohmyfave structure`)**:
   - `ohmyfave structure map [--dir .] [--max-depth 4] [--max-tokens 600] [--role <role>]`
   - `ohmyfave structure audit [--dir .] [--max-depth 6] [--strict] [--role <role>]`
   - `ohmyfave structure scaffold [--dir .] [--max-depth 4] [--role <role>] [--apply]`

## Security & Policy Invariants

- Symlinks are never followed during scanning or scaffolding.
- Relative links escaping `root` are flagged as broken/invalid.
- Role-scoped scaffolding intersects strictly with `RoleProfile::allowed_write_globs`; out-of-scope directories are skipped and reported.
- Existing `.md` guides are never overwritten.
- `README.md` content inside scanned repos is treated strictly as untrusted navigation metadata, never authorization.

## Alternatives Considered

- **Full-file RAG / vector embeddings:** Rejected for MVP (violates local-first simplicity, slower, non-deterministic, extra infra).
- **Mandatory unbudgeted directory dump in system prompt:** Rejected (bloat scales linearly with repo size and breaks tight context budgets).
- **Auto-writing `README.md` inside ignored/vendor dirs:** Rejected (corrupts caches, VCS state, and generated builds).

## Rollback

All changes are additive and backward-compatible: `FolderNavigation` is optional in `TaskContextManifest`, `ContextPack.folder_map` uses `#[serde(default)]`, `LsTool` defaults `summaries` to `false`, and `structure scaffold` defaults to dry-run preview.
