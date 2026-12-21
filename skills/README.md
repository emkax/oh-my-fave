# skills

Curated, SHA-256-pinned `SKILL.md` packages with sidecar `skill-manifest.toml` provenance and role eligibility (**29 skills total**: 7 universal + 22 role-specific; `1,173 / 2,000` est. description tokens for `god-mode`).

All skills use **progressive loading**: concise frontmatter descriptions are indexed first, and full `SKILL.md` bodies are loaded on demand only when eligible under `RoleProfile`.

## Universal Harness Skills (all 8 roles)

| Skill | Focus |
|---|---|
| [`folder-md-docs/`](folder-md-docs/SKILL.md) | Concise `<12 KB` `.md` guide per non-empty folder & valid relative links |
| [`codebase-navigation-fast/`](codebase-navigation-fast/SKILL.md) | Workspace Map first, parallel read/grep/find, bounded reads |
| [`systematic-debugging/`](systematic-debugging/SKILL.md) | Reproduce first, falsifiable hypotheses, root-cause fix + regression test |
| [`surgical-edits-and-diff-hygiene/`](surgical-edits-and-diff-hygiene/SKILL.md) | Minimal scoped diffs, read before editing, match repo style |
| [`verification-and-evidence-gate/`](verification-and-evidence-gate/SKILL.md) | Real fmt/lint/test proof; separate mock vs loopback vs live evidence |
| [`context-compaction-and-budgeting/`](context-compaction-and-budgeting/SKILL.md) | Preserve `REQ`/`AC`/`TKT`/SHA anchors and cut token waste |
| [`structured-handoff-and-escalation/`](structured-handoff-and-escalation/SKILL.md) | Evidence-backed handoffs and fail-closed escalation |

## Role-Specific Specialist Skills (each also visible to `god-mode`)

| Role | Skills |
|---|---|
| `project-manager` (3) | [`pm-requirements/`](pm-requirements/SKILL.md), [`pm-ticket-decomposition/`](pm-ticket-decomposition/SKILL.md), [`pm-architecture-and-contracts/`](pm-architecture-and-contracts/SKILL.md) |
| `back-end` (4) | [`backend-api-design/`](backend-api-design/SKILL.md), [`backend-migrations-testing/`](backend-migrations-testing/SKILL.md), [`backend-concurrency-and-resilience/`](backend-concurrency-and-resilience/SKILL.md), [`backend-performance-profiling/`](backend-performance-profiling/SKILL.md) |
| `front-end` (4) | [`frontend-ui-states/`](frontend-ui-states/SKILL.md), [`frontend-contract-integration/`](frontend-contract-integration/SKILL.md), [`frontend-design-and-a11y-craft/`](frontend-design-and-a11y-craft/SKILL.md), [`frontend-performance-and-state/`](frontend-performance-and-state/SKILL.md) |
| `testing` (3) | [`testing-risk-verification/`](testing-risk-verification/SKILL.md), [`testing-adversarial-and-regression/`](testing-adversarial-and-regression/SKILL.md), [`testing-e2e-and-contract-verification/`](testing-e2e-and-contract-verification/SKILL.md) |
| `reviewer` (2) | [`code-review/`](code-review/SKILL.md), [`reviewer-architecture-and-maintainability/`](reviewer-architecture-and-maintainability/SKILL.md) |
| `security` (2) | [`security-audit/`](security-audit/SKILL.md), [`security-supply-chain-and-isolation/`](security-supply-chain-and-isolation/SKILL.md) |
| `devops` (2) | [`devops-preview/`](devops-preview/SKILL.md), [`devops-ci-reproducibility-and-release/`](devops-ci-reproducibility-and-release/SKILL.md) |
| `god-mode` (2) | [`god-mode-orchestration/`](god-mode-orchestration/SKILL.md), [`god-mode-conflict-and-recovery/`](god-mode-conflict-and-recovery/SKILL.md) |
