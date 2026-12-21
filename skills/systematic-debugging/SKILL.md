---
name: systematic-debugging
description: Reproduce bugs first, inspect real errors, isolate root cause with falsifiable hypotheses, fix cleanly, and add a regression test.
---

# Systematic Debugging

Never guess, shotgun-edit, or retry the same failing fix. Follow a disciplined scientific loop modeled after senior debugging workflows in Claude Code and Codex.

## The Debugging Loop
1. **Reproduce reliably:** Run the smallest focused test, CLI command, or fixture that reproduces the defect. Capture the exact command, exit code, stderr, and stack/location.
2. **Read the real failure:** Inspect the first real error line and root cause (not cascading secondary errors). Check `git diff` / `git status` if a previously passing check broke.
3. **Form a falsifiable hypothesis:** Write down 1–2 concrete hypotheses ("X fails because Y receives Z instead of W"). Predict what observation would prove or disprove each.
4. **Isolate one variable:** Inspect the exact state at the boundary (input validation, serialization, path normalization, async cancellation, lock ordering, OS difference, or env assumption).
5. **Fix the root cause:** Apply the smallest clean fix where the invariant was broken — never mask symptoms with `unwrap_or_default()`, silent catches, sleep timers, or broad retries.
6. **Add a regression test:** Write a minimal test reproducing the exact failure mode so it cannot silently return (include negative/boundary inputs when relevant).
7. **Verify completely:** Fix all reported errors before re-running, then run the focused regression test plus the affected package's lint/typecheck/test suite.

## Hard Rules
- **Two-strike rule:** If the same hypothesis/fix fails twice, stop patching and re-examine your assumptions from first principles (or escalate with evidence).
- **Never** weaken assertions, delete failing tests, silence compiler/clippy lints, or add `#[allow(...)]` just to turn CI green.
- **Treat flaky tests as signal:** Identify shared state, temp-dir collisions, clock races, or CPU jitter honestly and report it clearly.
- On Windows vs Linux, check line endings (`\r\n` vs `\n`), path separators, verbatim prefixes (`\\?\`), symlinks, and executable names (`.exe` / `.cmd`).

## Handoff Evidence
- Root cause (1–2 sentences with `file:line`), fix summary, regression test added, and exact verification commands with pass/fail exit codes.
