---
name: devops-preview
description: Validate CI/CD workflows and infrastructure plans in preview mode with separate credentials and zero production auto-deploy. Use for devops role runs.
---

# DevOps & Infrastructure Preview

- Validate pipeline configs and IaC manifests strictly inside `infra/**`.
- Automatic production deployment (`deploy_production`) is unconditionally forbidden.
- Emit preview validation summaries cleanly without live external rollout side effects.
