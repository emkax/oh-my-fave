# docs

Architecture Decision Records (ADRs), operational guides, security threat model, and benchmark reports.

## Key Files

- [`setup.md`](setup.md) — Host prerequisites, pinned Pi install, and build setup.
- [`policies.md`](policies.md) — Role permissions, approvals, and fail-closed rules.
- [`recovery.md`](recovery.md) — Crash reconciliation, lease recovery, and resume steps.
- [`threat-model.md`](threat-model.md) — Threat model and adversarial regression coverage.
- [`benchmark-report.md`](benchmark-report.md) — Tool-loadout token reduction measurements.
- [`release-evidence.md`](release-evidence.md) — Release verification manifest and live-service limits.

## Child Folders

- `adr/` — Numbered Architecture Decision Records (`0001`–`0007`).
- [`architecture/`](architecture/README.md) — Folder structure blueprint and 8-role audit.
- `runtime/` — Pi runtime specialization audit, benchmarks, and operator guide.
- `workflows/` — Bundled engineering workflow catalog, audit, and benchmarks.
