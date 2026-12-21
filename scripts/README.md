# scripts

Operator setup and low-disk/low-TBW Cargo build helpers for Windows and Linux.

## Key Files

- [`low-disk-cargo-env.ps1`](low-disk-cargo-env.ps1) — Windows PowerShell helper setting `CARGO_INCREMENTAL=0` and debuginfo `0`.
- [`ram-cargo-env.sh`](ram-cargo-env.sh) — Linux tmpfs (`/dev/shm`) Cargo build helper.
- [`setup-pi.ps1`](setup-pi.ps1) — Windows installer/verifier for pinned `@earendil-works/pi-coding-agent@0.85.1`.
- [`setup-pi.sh`](setup-pi.sh) — Unix/macOS installer/verifier for pinned Pi `0.85.1`.
