---
name: context-compaction-and-budgeting
description: Preserve authoritative IDs, SHAs, and contracts across compaction while batching calls and avoiding redundant reads to save tokens.
---

# Context Compaction & Token Budgeting

Long-running agent sessions degrade when noise crowds out invariants. Apply OhMyPi and Claude Code context-hygiene practices to stay fast, accurate, and cheap.

## Token-Efficiency Rules
- **Batch independent work:** Emit parallel `read`, `grep`, `find` calls in one turn instead of round-tripping one file per turn.
- **Read narrowly:** Prefer `grep` + bounded `read(offset, limit)` over loading whole multi-hundred-line files repeatedly.
- **Cap noisy output:** Use focused test filters while iterating (e.g. `cargo test -p <crate> <filter>`), summarize long logs to the first failing lines + counts, and avoid dumping large JSON/lockfiles into context.
- **Reuse compact maps:** Rely on `# Workspace Map` and folder `.md` summaries instead of recursively listing directories.
- **Never copy-paste raw tool dumps** into final responses — cite file paths, line ranges, and concise verdicts.

## Compaction-Safe Anchors (Always Preserve)
Before summarizing or handing off, explicitly retain:
1. Active goal, role, and ticket/plan IDs (`REQ-###`, `AC-###`, `TKT-###`, `plan-id`, revision).
2. Exact Git anchors (`base_sha`, `head_sha`, branch/worktree path).
3. Agreed contract references & digests (`contracts/...`, `API-CONTRACT.yaml`, `schema_version`).
4. Files already read/modified and verified decisions already made (do not re-derive them).
5. Executed verification commands, exit codes, failures, and remaining unverified blockers.

## Anti-Patterns
- Re-reading the same file unchanged after every edit.
- Running `--workspace` builds when iterating on one crate.
- Letting ephemeral model prose replace authoritative IDs, SHAs, or schema references.
