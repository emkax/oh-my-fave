# OhMyFAVE Pi Runtime Benchmark Report (B0 vs B1)

Generated from [`benchmarks/pi-runtime/results-latest.json`](../../benchmarks/pi-runtime/results-latest.json) via `cargo test -p harness-cli --test phase2_benchmarks --locked`.

- **Pinned Pi Runtime:** `@earendil-works/pi-coding-agent@0.85.1`
- **Token Estimator:** `chars_div_4_estimate` (explicitly labeled as estimated tokens; never presented as live billing)
- **Live Provider Billing / API Latency:** `unavailable` (no live provider API key configured; offline deterministic fixtures and real Pi `0.85.1 --mode rpc` with `fixtures/pi-protocol/fake-provider-ext.ts` used)

## Summary Targets vs Measured Results

| Metric | B0 Baseline | B1 Specialized Runtime | Target | Measured Result |
|---|---:|---:|---|---|
| Initial tool schema tokens (64-tool catalog) | `7018` est. tok (`64` tools) | `652–659` est. tok (`6` direct tools/role) | `>= 30.0%` reduction | **`90.7%` median reduction** |
| Long-session compacted context (40-turn log + tail) | `9745` est. tok | `1097` est. tok (with AC/SHA/contract anchors) | `>= 20.0%` reduction | **`88.74%` reduction** |
| Role tool loadout lookup (`LoadoutCache`) | `1452 µs` (cold) | `97 µs` (warm avg) | Cached hit speedup | **~15x faster** |
| Task manifest lookup (`ManifestCache`) | `48 µs` (cold) | `< 1 µs` (warm avg) | Path-invalidated reuse | **Sub-microsecond hit** |
| Warm session pool lookup (`WarmSessionPool`) | Cold process spawn (~`1.8s` real Pi) | `10.4 µs` handle acquire | Exact 5-tuple isolation | **0 cross-role/SHA hits** |
| TUI 1,000-event delta burst + `120x35` draw | Unbounded / uncoalesced | `p50 = 6.72 ms`, `p95 = 8.66 ms` | `p95 <= 100.0 ms` | **`8.66 ms` p95** |

## Role-by-Role Tool Schema Breakdown (64-Tool Approved Catalog)

| Role | Baseline Tools | Direct Tools | Deferred Eligible | Direct Est. Tokens | Reduction |
|---|---:|---:|---:|---:|---:|
| `project-manager` | 64 | 6 | 14 | 655 | 90.67% |
| `back-end` | 64 | 6 | 16 | 653 | 90.70% |
| `front-end` | 64 | 6 | 19 | 659 | 90.61% |
| `testing` | 64 | 6 | 14 | 652 | 90.71% |
| `god-mode` | 64 | 6 | 9 | 654 | 90.68% |
| `reviewer` | 64 | 6 | 3 | 653 | 90.70% |
| `security` | 64 | 6 | 5 | 653 | 90.70% |
| `devops` | 64 | 6 | 4 | 653 | 90.70% |

## Architectural Takeaway & RT-024 Decision

Level A integration (`pi --mode rpc` + enriched `pi-bridge/src/harness-bridge.ts` + Rust control plane) exceeded every B1 target without forking `@earendil-works/pi-coding-agent`: `90.7%` tool schema reduction, `88.74%` compaction savings with preserved AC/SHA invariants, and `8.66 ms` TUI p95 under 1,000-event bursts. **RT-024** (custom upstream Pi fork / provider-native deferred protocol) is therefore **deferred** with zero release impact.
