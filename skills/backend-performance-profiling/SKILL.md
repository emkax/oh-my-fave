---
name: backend-performance-profiling
description: Measure backend bottlenecks first (EXPLAIN, N+1 queries, allocations, I/O), optimize proven hotspots, and verify correctness before/after.
---

# Backend Performance & Profiling

Never optimize by intuition. Measure the real bottleneck, make one minimal targeted change, prove the improvement with numbers, and verify zero regressions.

## Measure-First Workflow
1. **Define the metric & baseline:** Latency (p50/p95/p99), throughput, DB query count, bytes transferred, memory peak, or startup time — record exact command and environment (debug vs release).
2. **Isolate the hotspot:**
   - **Database:** inspect `EXPLAIN` plans, eliminate N+1 query loops, select only needed columns (no blind `SELECT *` on wide tables), add missing composite indexes for hot filters/sorts.
   - **I/O & network:** batch sequential calls, stream large payloads instead of buffering entire files, read only needed prefixes (e.g. 2 KB header scan), reuse HTTP clients/connection pools.
   - **CPU & memory:** remove redundant cloning/JSON re-serialization in tight loops, pre-size collections when length is known, cache pure computations keyed by `(version, digest, scope)`.
3. **Cache safely:** Include policy hash / revision / tenant ID in every cache key so caches never leak cross-project data or serve stale approvals.
4. **Verify before vs after:** Re-run the exact same measurement AND full unit/negative test suite. Report real numbers honestly (label debug-build vs release-build and mock vs real latency).

## Anti-Patterns
- Adding complex caching or parallelism without a measured hotspot.
- Weakening validation, redaction, timeouts, or transaction safety for speed.
- Fabricating or extrapolating benchmark percentages without running the benchmark.
