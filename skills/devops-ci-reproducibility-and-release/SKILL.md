---
name: devops-ci-reproducibility-and-release
description: Enforce pinned toolchains/lockfiles, offline-capable CI gates, reproducible artifacts, rollback notes, and release-evidence checklists.
---

# DevOps: CI Reproducibility & Release Readiness

Make builds and releases deterministic, fast, auditable, and honest about unverified live integrations.

## Reproducibility Standards
- **Pin everything:** toolchain version (`rust-toolchain.toml`), lockfiles (`Cargo.lock`, `package-lock.json`), external runtime versions, and CI action digests.
- **Hermetic offline gates:** default CI requires zero live secrets/credentials; use `--locked` / `--offline` where supported and mock external APIs clearly.
- **Fast low-overhead iteration:** reuse targeted crate checks and caching where safe without compromising clean-checkout reproducibility.
- **Strict quality gates:** keep format, lint/clippy (`-D warnings`), tests, locked build, security audit, and `ohmyfave structure audit` separate and explicit (never silently skip missing tools as pass).

## Release Readiness Checklist
- Complete `release-evidence` manifest listing every gate's actual command, exit code, environment, and date.
- Label **verified locally**, **loopback/mock only**, **live handshake verified**, and **unverified (credential/host gated)** distinctly.
- Confirm backup, crash-recovery, and rollback steps are documented and tested before recommending human release approval.
- Never self-approve production releases, auto-merge PRs, or push tags without explicit operator action.
