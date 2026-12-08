-- Post-MVP schema extensions (H-034 webhooks, H-035 custom roles, H-036 multi-tenant auth)

CREATE TABLE IF NOT EXISTS webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    event_type TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    received_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tenants (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tenant_memberships (
    token_hash TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    member_id TEXT NOT NULL,
    role_scope TEXT NOT NULL,
    revoked_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tenant_memberships_tenant
    ON tenant_memberships(tenant_id, member_id);

CREATE TABLE IF NOT EXISTS project_tenants (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    bound_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS custom_roles (
    name TEXT PRIMARY KEY,
    inherits_from TEXT NOT NULL,
    spec_toml TEXT NOT NULL,
    spec_digest TEXT NOT NULL,
    tests_passed INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
