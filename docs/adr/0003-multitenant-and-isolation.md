# ADR 0003: Multi-Tenant Authorization & Cross-Platform Host Hardening

- **Status:** Accepted
- **Scope:** Post-MVP `H-036` (Multi-Tenant Store & Auth) and `H-037` (Cross-Platform Isolation)

## Decision

1. **Hashed Bearer Tokens & Fail-Closed Project ACLs (`H-036`):**
   - `TenantManager` generates high-entropy bearer tokens (`omf_tok_<uuid>_<uuid>`) and stores only their SHA-256 hex digest in `tenant_memberships.token_hash`. Raw tokens are never persisted in SQLite or logs.
   - Every tenant-scoped read/query goes through `TenantScopedStore`, which looks up `project_tenants` and denies cross-tenant or unbound project access (`HarnessError::PolicyDenied`).
   - Token revocation writes `revoked_at` and invalidates authentication immediately.
2. **Cross-Platform Sandbox Honesty (`H-037`):**
   - On macOS, `MacOsSeatbeltBackend` renders a default-deny SBPL profile rejecting network access, SSH/AWS/config paths, and S-expression metacharacters in workspace paths (`sandbox-exec -f`). Live execution is runnable only on macOS hosts.
   - On native Windows without Docker Desktop / Linux containers, `WindowsNativeHardenedBackend` scrubs secret environment variables and rejects UNC (`\\`), extended-length (`\\?\`), and user-home escape paths, while explicitly reporting `verified: false` so `IsolationProbe::require_verified_backend()` **never silently downgrades** to unverified host isolation.

## Security Consequences & Rollback

- Single-operator local workflows without multi-tenant auth remain unaffected (`SqliteStore` remains usable directly by local CLI commands).
- Multi-tenant deployments should wrap HTTP/IPC endpoints behind `TenantManager::authenticate_token` and `TenantScopedStore`.
- Rolling back schema v2 drops unused tenant/webhook tables safely without touching v1 tables.
