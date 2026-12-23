# native-agent

Offline measurements of the native Rust agent (`crates/harness-agent`). Each file is written by a test with `OHMYFAVE_WRITE_BENCH=1`; the tests also assert minimum thresholds, so a regression fails CI.

- `localization.json` (`tests/localization.rs`): `repo::locate` against a keyword-count baseline on 13 tasks across two fixture repositories (`tests/fixtures/localize/{authapp,shop}`) and this repository. Metrics: recall@5 of the known relevant source files, mean reciprocal rank of the first relevant file, recall of the relevant tests, and tokens to read.
- `tool-schemas.json` (`tests/tool_engine.rs`): tokens sent per request for tool schemas plus the system prompt, with every tool's schema versus dynamic loading (core set plus a one-line index of deferred tools). Estimator: bytes / 4.
