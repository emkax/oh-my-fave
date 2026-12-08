# Security Threat Model (`ai-agent-harness`)

## 1. Trust Boundaries & Untrusted Inputs

Every component below treats model outputs and external/repository inputs as **untrusted**:
- `to-create/` user briefs, examples, and attachments (prompt injection surface; strictly framed inside `<untrusted_input>` delimiters by `inspect_to_create`).
- Model-generated PM plans, specialist JSON handoffs, defect reports, and prose assertions ("all tests pass").
- External MCP tool schemas, responses, and GitHub webhook/issue bodies (human-edited issue text or malicious HTML comments).

Authoritative identity, capability enforcement, filesystem confinement, command execution, approval verification, and QA gate certification reside exclusively in the **Rust control plane**. Role prompts and filtered skill descriptions optimize context only and are **never** treated as security boundaries.

## 2. Enforced Security Controls

| Threat Vector | Mitigation & Enforcement Component | Verified Regression Test |
|---|---|---|
| Prompt injection escalates role or grants approval | Control plane ignores text claims; `PolicyRequest` identity minted by Rust; `plan approve` requires explicit `--confirm-operator` | `security_regressions.rs`, `cli_tests.rs` |
| Protected file tampering (`.git/`, `.github/workflows/`, `config/roles/`) | `DefaultPolicyEngine::is_protected_path` denies across all 5 roles even on write scopes | `policy_tests.rs`, `security_regressions.rs` |
| Cross-role writes (BE->`web/**`, FE->`server/**`, PM/Testing/GodMode->source) | `RoleProfile` TOML globs + `FsBroker` capability checks + `git diff` integration audit | `specialist_tests.rs`, `frontend_specialist_tests.rs`, `security_regressions.rs` |
| Path traversal, symlink/reparse escape, hardlinks | `resolve_confined_path` canonicalization + symlink/reparse-point/nlink checks (`FsBroker`) | `broker_tests.rs`, `worktree_isolation.rs`, `security_regressions.rs` |
| Arbitrary shell / command injection | `CommandBroker` executes `CommandProfile` via argv only with cleared env; rejects `sh`/`bash`/`powershell` and metacharacters | `broker_tests.rs`, `security_regressions.rs` |
| Unapproved MCP tool, schema drift, batch bypass, SSRF | `McpRegistry` SHA-pinned schemas, `validate_egress_url`, `McpGateway` session tokens & per-call `invoke_batch` checks | `gateway_tests.rs`, `security_regressions.rs` |
| Pi built-in tool bypass (`bash`/`edit`/`write`) | Pi started with `--mode rpc --no-builtin-tools --no-extensions --no-skills --no-approve --offline` + thin `harness-bridge.ts` verifying `active_tools` | `role_session_factory.rs`, `rpc_adapter.rs` |
| Approval forgery / replay / cross-plan reuse | Single-use SQLite CAS `consume_approval` bound to `(project_id, operation_type, plan_id, plan_revision, digest, expires_at)` | `policy_tests.rs`, `github_sync_tests.rs`, `security_regressions.rs` |
| Prose QA pass or stale-SHA certification | `TestingRunner::certify_ticket_on_sha` requires non-invalidated `VerificationResult` + SHA-256 verified log artifact | `verification_tests.rs`, `security_regressions.rs` |
| Recursive God Mode or runaway rework | `GodModeCoordinator` forbids `DelegateRole { target_role: GodMode }`; `RepairLoopTracker` caps rework at 2 | `scheduler_tests.rs`, `recovery_tests.rs` |
| Cross-project data leak & secret exposure | SQLite queries/artifacts check `project_id`; `Redactor` scrubs `ghp_`, `sk-`, `Bearer ` patterns on export & logs | `store_tests.rs`, `budget_audit_tests.rs`, `report_tests.rs` |
| Cross-tenant token theft / replay / ACL bypass | `TenantManager` stores SHA-256 hashed tokens only; `TenantScopedStore` enforces `project_tenants` ACL fail-closed & immediate revocation | `multitenant_tests.rs` |
| Forged GitHub webhooks & silent remote overwrites | Constant-time RFC 2104 HMAC-SHA256 `verify_github_signature`; SQLite replay deduplication; human edits transition outbox to `Conflict` | `webhook_tests.rs` |
| Custom role escalation / DevOps auto-deploy / unverified Windows fallback | Custom roles must narrow parent + pass allow/deny tests; `DeployProduction` globally denied; `WindowsNativeHardened` reports `verified=false` | `custom_roles_tests.rs`, `extra_roles_tests.rs`, `platform_isolation_tests.rs` |
| External doc write without approval or SSRF / macro-infected Office/PDF intake | `DocumentDesignConnector` enforces `validate_egress_url`, redaction & digest-bound approvals; `documents.rs` blocks VBA/macros/XXE/JS | `connector_tests.rs`, `documents_tests.rs` |

## 3. Residual Risks & Environment Limits

- **Container / OS Sandbox Availability:** When Docker Desktop / Linux `bubblewrap` is unavailable on the host, `IsolationProbe::require_verified_backend()` **fails closed** (`IsolationUnavailable`), blocking production execution. Offline tests run under explicit `ExecutionBoundary::TestFixtureOnly`.
- **Credential-Gated Live Services:** Live LLM prompting (Anthropic/OpenAI keys) and live GitHub API writes (`GITHUB_TOKEN`) have not been executed against live endpoints; client/outbox transports are verified against deterministic mocks and loopback HTTP servers.
- **Supply-Chain Audit Tooling:** `cargo-audit` is not pre-installed in this Windows MinGW environment; dependency audit in CI runs against pinned `Cargo.lock` when `cargo-audit` is present.
