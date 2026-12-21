# config/roles

Built-in deny-by-default capability, write-glob, tool, and command-profile policies for all 8 OhMyFAVE roles.

## Key Files

- [`project-manager.toml`](project-manager.toml) — Intake, planning artifacts (`to-create/generated/**`), and approved GitHub sync.
- [`back-end.toml`](back-end.toml) — Backend, contracts, and migrations (`server/**`, `contracts/**`, `migrations/**`).
- [`front-end.toml`](front-end.toml) — UI, states, and contract integration (`web/**`, `frontend/**`, `contracts/**`).
- [`testing.toml`](testing.toml) — Test plans, verification, and defect reporting (`tests/**`, `reports/**`).
- [`god-mode.toml`](god-mode.toml) — Bounded supervisor coordinating specialists (no direct source writes).
- [`reviewer.toml`](reviewer.toml) — Read-only diff review (`reports/reviews/**`).
- [`security.toml`](security.toml) — Security audits and SAST checks (`reports/security/**`).
- [`devops.toml`](devops.toml) — Infra previews with no production deploy (`infra/**`).
