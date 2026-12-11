# OhMyFAVE Native Workflows — Benchmark Report

Generated from deterministic offline trials recorded in [`benchmarks/pi-workflows/results-latest.json`](../../benchmarks/pi-workflows/results-latest.json) via `cargo test -p harness-cli --test workflow_benchmarks --locked`.

## 1. Environment & Honest Credential Boundaries

| Property | Observed Value |
|---|---|
| Host OS / Arch | `windows` / `x86_64` |
| Pinned Pi Runtime | `@earendil-works/pi-coding-agent@0.85.1` |
| `GITHUB_TOKEN` Present | `false` (`live_github_credentials: false`) |
| LLM Provider API Key Present | `false` (`live_llm_credentials: false`) |
| Live LLM Model Quality Trials | `skipped_no_credentials` (requires provider API key & budget) |

> **Methodology:** Deterministic harness overhead (catalog load, command resolution, workflow dispatch, stage checkpointing, plan-reuse token savings, and `ratatui` frame rendering) was measured directly over local fixtures. Live remote LLM inference latency and multi-turn model quality comparisons are intentionally separated and unverified until operator credentials are supplied.

## 2. Measured Deterministic Metrics

| Metric | Measured Result | Notes / Target |
|---|---|---|
| Catalog/Help LLM Calls | `0` (`zero_llm_catalog_llm_calls: 0`) | Target: `0` inference calls for catalog, completion, or deterministic scheduling |
| Catalog Load + Resolve (`plan`, `ship`) + Markdown Ref (`p50` / `p95` across 50 runs) | `13.88 ms` / `21.00 ms` | Offline deterministic TOML validation & lookup |
| `/onboard` Cold Execution Latency | `164.45 ms` | Full repository inventory + SQLite/filesystem context persistence |
| `/onboard` Warm Cache Latency (`p50`, 10 runs) | `160.54 ms` | Skips duplicate workspace re-analysis via SHA + dirty-tree cache key |
| `/review` Read-Only Scan Latency (`p50` / `p95`, 10 runs) | `172.09 ms` / `183.81 ms` | Zero workspace source mutations |
| `/feature` Cold Plan vs Approved-Plan Reuse Prompt Tokens (`estimate_tokens`) | `1244` -> `10` (`99.20%` reduction) | Target: fewer repeated planning/context tokens per verified feature (`>= 50%` gate passed) |
| TUI Render Latency (`120x35`, `80x24`, `60x20` across all 6 tabs, `p50` / `p95`) | `2.89 ms` / `7.65 ms` | Target: `< 50 ms` frame latency (`Engineering Workflows` catalog + timeline enabled) |

## 3. Verification Summary

- All benchmark assertions in `crates/harness-cli/tests/workflow_benchmarks.rs` passed locally with `cargo test -p harness-cli --test workflow_benchmarks --locked`.
- Real pinned Pi `0.85.1` RPC command registration & workflow dispatch (`/onboard`, `/plan`, `/review`) plus plain-chat coexistence passed in `crates/harness-cli/tests/workflow_security_parity_tests.rs`.
- Live LLM model comparison benchmarks (`B0` unguided prompt vs `B1` native workflow with real API calls) remain **unverified / skipped** on this host due to `live_llm_credentials: false`.
