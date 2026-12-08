# Tool & Context Optimization Benchmark Report (H-030)

## 1. Methodology & Measurement Labels

- **Command:** `cargo test -p harness-workflow --test benchmark_loadout -- --nocapture`
- **Catalog:** Deterministic 64-tool approved catalog fixture (`harness_context::build_large_approved_catalog`), evaluated across all 5 embedded role profiles (`config/roles/*.toml`).
- **Token Estimator (`TokenUsageMetric::Estimated`):** `chars_div_4` over canonical serialized JSON (`name`, `description`, `parameters`) — **not** live LLM provider tokenization or billing.
- **Cost & Provider Latency:** `CostEstimate::Unknown` (no live LLM provider credentials configured; harness Rust orchestration overhead is measured independently and never conflated with model API latency).
- **Target:** `>= 40%` median tool-schema token reduction without policy bypass or degraded eligibility.

## 2. Measured Results (Unfiltered 64-Tool Catalog vs Role-Filtered + Deferred Loadout)

| Role | Baseline Tools | Direct Tools | Deferred Tools | Baseline Tokens (est.) | Loadout Tokens (est.) | Reduction % |
|---|---|---|---|---|---|---|
| `project-manager` | 64 | 8 | 12 | 7018 | 869 | 87.62% |
| `back-end` | 64 | 8 | 14 | 7018 | 867 | 87.65% |
| `front-end` | 64 | 8 | 17 | 7018 | 874 | 87.55% |
| `testing` | 64 | 7 | 13 | 7018 | 758 | 89.20% |
| `god-mode` | 64 | 8 | 7 | 7018 | 871 | 87.59% |

- **Median Schema Token Reduction:** `87.62%` (target: `>= 40.00%`)
- **Minimum Role Reduction:** `87.55%` (`front-end`)
- **AC & Policy Parity:** Denied cross-role tools remain hidden from both direct tools and deferred `discover` / `activate` calls (enforced in `optimization_tests.rs`).

## 3. Rust Orchestration Overhead (20 Iterations across All 5 Roles, Debug Build)

- **Uncached Loadout Construction (all 5 roles):** median `5717 µs` (~5.7 ms)
- **`LoadoutCache` Lookup (policy-hash keyed, all 5 roles):** median `453 µs` (~0.45 ms, ~12.6x speedup)
