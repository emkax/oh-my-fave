# Security Policies & Role Matrix (`ai-agent-harness`)

## 1. Five Selectable Roles (`config/roles/*.toml`)

| Role | Primary Write Scopes | Command Profiles | External Approval Required For |
|---|---|---|---|
| `project-manager` | `to-create/generated/**` | — | Plan approval (`plan approve`), `github_sync` |
| `back-end` | `server/**`, `contracts/**`, `migrations/**` | `backend-unit`, `backend-lint`, `backend-migrate-sandbox` | Shared contract revisions (`write_shared_contract`) |
| `front-end` | `web/**`, `frontend/**`, `contracts/**` | `frontend-unit`, `frontend-lint`, `frontend-build` | Shared contract revisions (`write_shared_contract`) |
| `testing` | `tests/**`, `reports/**` | `integration-gate`, `e2e-gate`, `security-gate` | — (cannot mutate app code or pass QA from prose) |
| `god-mode` | `reports/**` only | — (coordination actions only) | External publication (`github_sync`, `create_draft_pr`); cannot recurse |

## 2. Invariant Enforcement Rules

1. **Default Deny & Deny Precedence:** Unknown tools, unapproved capabilities, indirect/batch tool calls (`McpGateway::invoke_batch`), and protected paths (`.git/**`, `.github/workflows/**`, `config/roles/**`, `.env*`) always deny regardless of prompt instructions.
2. **Untrusted Data Framing:** Everything inside `to-create/`, external MCP results, remote GitHub issue text, and model outputs is treated as untrusted reference text, never authorization.
3. **Scoped Single-Use Approvals:** SQLite `consume_approval` binds every approval atomically to `(project_id, operation_type, plan_id, plan_revision, canonical_arg_digest, expires_at)` and blocks replay.
4. **No Arbitrary Shell:** `CommandBroker` invokes operator-configured `CommandProfile` argv arrays with cleared environment; shell interpreters and metacharacters fail closed.
5. **Budgets & Honest Costing:** Unreported provider usage/pricing always renders as `CostEstimate::Unknown` (`"unknown"`); costs are never fabricated.
