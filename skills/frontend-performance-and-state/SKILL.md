---
name: frontend-performance-and-state
description: Eliminate client request waterfalls, control re-renders, keep bundles lean, and model complex UI flows with explicit state machines.
---

# Frontend Performance & State Architecture

Keep UIs fast and predictable by eliminating waterfalls, avoiding unnecessary client state, and replacing tangled boolean flags with explicit states.

## Performance Playbook
- **Eliminate request waterfalls:** Fetch independent data in parallel (`Promise.all`) instead of awaiting sequentially across nested effects or components.
- **Lean bundles:** Avoid importing heavy libraries for trivial helpers; use lazy loading/code splitting for rarely visited heavy views (editors, charts, modals).
- **Render discipline:** Keep state as close to its consumers as possible; derive computed values inline instead of duplicating them in state + sync effects; avoid recreating unstable props in hot lists.
- **Stable list keys:** Use immutable domain IDs (never array indices for reorderable/filterable lists).
- **Layout stability:** Reserve dimensions for async images/charts/toolbars so content never jumps during load.

## State Modeling
- **Explicit discriminated unions / state machines** instead of `{ isLoading, isError, isSuccess, data }` flag combinations that allow impossible states.
- **Single source of truth:** Keep server state separated from ephemeral UI state (dialog open, filter text, selection).
- **Cancellation & staleness:** Guard async responses against out-of-order arrival using `AbortController` or request sequence IDs.

## Verification
- Measure bundle size or render timing before and after when optimizing; never optimize blindly or trade accessibility/correctness for micro-benchmarks.
