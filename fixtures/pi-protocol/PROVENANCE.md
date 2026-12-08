# Pi Protocol Fixture Provenance

This directory separates **real captured outputs** from the pinned `@earendil-works/pi-coding-agent@0.85.1` binary from **synthetic mock fixtures** used by offline tests.

## Real Captures

- `real-capture-0.85.1.jsonl`:
  - **Source:** Live execution of `@earendil-works/pi-coding-agent@0.85.1` (`node dist/bundle/cli.js --mode rpc --no-builtin-tools --no-extensions --no-skills --no-prompt-templates --no-themes --no-context-files --no-approve --offline --session-dir <ISOLATED_SESSION_DIR>`) with `PI_OFFLINE=1`, `PI_SKIP_VERSION_CHECK=1`, `PI_TELEMETRY=0`.
  - **Inputs sent:** `{"id":"req-1","type":"get_state"}`, `{"id":"req-2","type":"get_commands"}`, `{not-valid-json`, followed by stdin EOF.
  - **Sanitization:** Ephemeral temp directory path in `sessionFile` replaced with `<ISOLATED_SESSION_DIR>`.
  - **Exit code observed:** `0` (`stderr` empty).

## Synthetic Mock Fixtures

- `synthetic-mock-0.85.1.jsonl`:
  - **Source:** Synthetic deterministic event stream modeled after `docs/rpc.md` and `dist/modes/rpc/rpc-types.d.ts` of `@earendil-works/pi-coding-agent@0.85.1`, emitted by `fake_pi` for offline tests.
  - **Important:** Do NOT label `synthetic-mock-0.85.1.jsonl` or `fake_pi` outputs as live LLM captures.
