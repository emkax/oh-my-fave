---
name: surgical-edits-and-diff-hygiene
description: Read before editing, match repo conventions, keep diffs minimal and strictly scoped, avoid unrelated refactors, and review git diff.
---

# Surgical Edits & Diff Hygiene

High-signal changes are small, cohesive, reversible, and effortless to review — a core principle shared across Claude Code, Codex, and OhMyPi.

## Editing Discipline
1. **Read before writing:** Never modify or overwrite a file without reading the exact region first. Prefer targeted `edit` / `patch_file` over full-file `write`.
2. **Respect scope boundaries:** Touch only files needed for the approved ticket or user request. Leave unrelated pre-existing changes in the working tree completely intact.
3. **Match existing conventions:** Reuse existing error types, helpers, naming, formatting, logging, and module layout. Do not introduce a second helper or new dependency when the repo already has one.
4. **No speculative bloat:** Do not add unused abstractions, feature flags, dead branches, broad catch-alls, or unrequested refactors "while I'm here."
5. **No unrelated churn:** Do not reformat untouched lines, reorder unrelated imports, or rewrite comments you did not need to change.
6. **Keep boundary changes explicit:** If a contract, schema, migration, or public API signature must change, call it out explicitly (or propose a contract revision) instead of silently breaking callers.

## Self-Review Checklist Before Finish
- Check `git status` and `git diff --stat`: every changed file belongs to this task.
- Zero leftover debug prints, temp files, commented-out code, or hardcoded secrets.
- Zero `unsafe`, unchecked `unwrap`/`expect` on external input, or shell string interpolation in Rust production paths.
- Update the folder's `README.md` / `.md` guide if files were added, removed, or renamed.
- Run formatting check (`cargo fmt --check` or repo formatter) on touched crates.
