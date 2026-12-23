# native-agent

Offline measurements of the native Rust agent (`crates/harness-agent`). Each file is written by a test with `OHMYFAVE_WRITE_BENCH=1`; the tests also assert minimum thresholds, so a regression fails CI.

- `localization.json` (`tests/localization.rs`): `repo::locate` against a keyword-count baseline on 13 tasks across two fixture repositories (`tests/fixtures/localize/{authapp,shop}`) and this repository. Metrics: recall@5 of the known relevant source files, mean reciprocal rank of the first relevant file, recall of the relevant tests, and tokens to read.
