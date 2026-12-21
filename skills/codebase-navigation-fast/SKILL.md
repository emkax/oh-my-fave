---
name: codebase-navigation-fast
description: Orient quickly with minimal tokens using Workspace Map, folder .md guides, parallel targeted search, and bounded reads before editing.
---

# Fast Codebase Navigation

Borrowing the highest-leverage exploration patterns from Claude Code, OpenAI Codex, and OhMyPi: spend minimal tool calls and tokens locating exact context before writing a single line.

## Orientation Sequence
1. **Read the map first:** Check `# Workspace Map` in the system prompt or run `/map [depth]` (zero LLM calls). Never blindly list deep recursive trees.
2. **Follow folder `.md` guides:** Before opening multiple files in an unfamiliar directory, read its `README.md` / `AGENTS.md` / `ARCHITECTURE.md` or call `ls { path, summaries: true }`.
3. **Locate symbols with search tools, not shell:** Use `grep` (symbol/pattern), `find` (filename glob), and `ls` for exploration. Never invoke `cat`, `head`, `tail`, `grep`, or `find` through `bash` when dedicated read tools exist.
4. **Batch independent reads in parallel:** Once target files are known, issue all independent `read`, `grep`, and `find` calls in one turn.
5. **Use bounded reads on large files:** Pass `offset` and `limit` to `read` after locating line numbers with `grep`. Read only the exact surrounding function, struct, or contract section.

## Stop-Searching Discipline
- Stop exploring as soon as you can state: (a) the exact files to edit, (b) the contracts/invariants they must uphold, and (c) the existing test command that verifies them.
- Avoid re-reading unchanged files already in context.
- Follow existing repository conventions (naming, error types, imports, helpers) instead of searching the web or inventing parallel utilities.

## Anti-Patterns
- Reading entire 1,000-line files when only 40 lines matter.
- Running serial 1-tool-per-turn discovery loops.
- Exploring `target/`, `node_modules/`, `dist/`, `.git/`, or lockfiles unless explicitly asked.
- Editing a file before reading its exact target lines.

## Done Check
- Before editing, verify you know every affected caller, test, and folder `.md` guide.
