---
name: devops-preview
description: Validate CI/CD workflows and IaC plans in dry-run preview mode inside infra/** with approval gating and zero auto-production deploy.
---

# DevOps & Infrastructure Preview

Keep infrastructure and delivery pipelines safe, auditable, and strictly preview-only until explicit human release approval exists.

## Safe Preview Rules
- Scope edits and validations strictly to `infra/**` (report out-of-scope CI/script files such as `.github/workflows/**` or `scripts/**` for explicit escalation or scoped approval).
- **`deploy_production` is unconditionally forbidden** — never trigger live deployments, force pushes, DNS/IAM mutations, or destructive state changes.
- Require explicit operator approval (`preview_infra`) before running preview plans touching external accounts or state.
- Never embed secrets, private keys, or broad admin tokens in manifests, templates, or logs; reference secret names only.

## Preview Checklist
1. Validate syntax, schema, and lint checks of CI/IaC configs offline/dry-run.
2. Summarize **exact planned diff**, affected resources, **blast radius**, and **rollback procedure**.
3. Check health probes, resource limits, timeouts, graceful shutdown (`SIGTERM`), and structured logging/redaction readiness.
4. Keep `infra/README.md` (and child folder guides) updated with topology, inputs, and safe run instructions.

## Evidence
- Emit structured preview validation summaries with exact command, exit code, and explicit `preview-only (no live rollout)` label.
