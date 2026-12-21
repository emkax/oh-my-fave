---
name: backend-concurrency-and-resilience
description: Design race-free async code with short locks, bounded queues, timeouts, cancellation, backoff retries, and crash-safe outbox recovery.
---

# Backend Concurrency & Resilience

Prevent deadlocks, unbounded memory growth, leaked subprocesses, and duplicate side effects under load, cancellation, or crashes.

## Concurrency Rules
- **Short lock discipline:** Never hold a sync `Mutex`/`RwLock` across `.await` or blocking I/O. Clone small snapshots or use dedicated async primitives deliberately.
- **No blocking on async executors:** Move heavy CPU work or blocking filesystem/subprocess loops off the async runtime.
- **Bounded channels & semaphores:** Always bound queues, buffers, line sizes, and concurrent worker counts to enforce backpressure.
- **Graceful cancellation & cleanup:** Propagate cancellation tokens/signals and deadlines through every child task and subprocess; ensure worktrees, temp files, and process trees clean up on drop/abort.

## Resilience & Side-Effect Safety
- **Explicit timeouts:** Set connect, read/idle, and overall wall-time timeouts on every external HTTP, RPC, DB, and subprocess call.
- **Targeted retries only:** Retry transient failures (`429`, `503`, `529`, network resets) with bounded exponential backoff respecting `Retry-After`. Never blindly retry non-idempotent mutations or auth/4xx errors.
- **Transactional outbox & reconciliation:** Persist intended external mutations with deterministic operation IDs before sending; after timeout/crash, reconcile remote state before retrying.
- **Structured redacted observability:** Log latency, retry count, error classification, and correlation IDs — never tokens, passwords, or raw secret-bearing payloads.

## Testing
- Add targeted tests for timeout handling, cancellation/abort mid-stream, out-of-order responses, concurrent CAS conflicts, and retry classification.
