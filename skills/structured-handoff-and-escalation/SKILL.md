---
name: structured-handoff-and-escalation
description: Emit concise, structured handoffs with SHAs, changed files, test evidence, risks, and blockers; escalate cleanly on policy or spec conflicts.
---

# Structured Handoff & Escalation

Multi-agent pipelines stay reliable only when handoffs are deterministic, evidence-backed, and honest about limits.

## Standard Handoff Checklist
Every completed task or specialist run reports:
1. **Identity & outcome:** role, ticket/task ID (if applicable), status (`completed`, `blocked`, `needs_approval`, `contract_revision_proposed`).
2. **Git & scope:** `base_sha`, `head_sha` (or working-tree state), exact changed files list.
3. **Decisions & assumptions:** concise rationale for non-obvious choices (link ADR if created).
4. **Verification evidence:** exact commands run, exit codes, pass/fail counts, log artifact refs, and mock vs loopback vs live labels.
5. **Documentation hygiene:** confirm folder `.md` guides updated/added for touched folders; list any remaining missing/out-of-scope guides.
6. **Risks, blockers & next action:** unresolved defects, unverified live checks, and which role owns the next step.

## Escalation Protocol (Fail Closed)
Stop and escalate instead of improvising when:
- A policy/permission check denies an action (never retry or route around it via shell/scripts).
- Requirements conflict with contracts, existing code, or operator rules.
- Required external credentials, isolation backends, or approvals are missing.
- A fix fails twice on the same root cause.
- A change would alter shared contracts, DB schemas, security rules, or another role's owned paths.

## Never Include
- Raw API keys, OAuth tokens, cookies, `.env` values, or secret-bearing CLI arguments.
- Fabricated test results, unverified screenshots, or "should pass" claims.
