use chrono::{DateTime, Utc};
use harness_core::{ApprovalRecord, HarnessError, ProjectId, Result, RunId, Sha256Digest, Ticket};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::RunRecord;
use crate::sqlite::{SqliteStore, map_sql_err};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantRecord {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticatedTenantMember {
    pub tenant_id: String,
    pub member_id: String,
    pub role_scope: String,
}

/// Manages tenant records, hashed-only bearer tokens, token revocation, and project ACLs.
#[derive(Debug, Clone)]
pub struct TenantManager<'a> {
    store: &'a SqliteStore,
}

impl<'a> TenantManager<'a> {
    pub fn new(store: &'a SqliteStore) -> Self {
        Self { store }
    }

    pub fn create_tenant(&self, tenant_id: &str, name: &str) -> Result<TenantRecord> {
        validate_slug(tenant_id, "tenant_id")?;
        if name.trim().is_empty() {
            return Err(HarnessError::Validation(
                "tenant name must not be empty".into(),
            ));
        }
        let created_at = Utc::now();
        let conn = self.store.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO tenants (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![tenant_id, name.trim(), created_at.to_rfc3339()],
        )
        .map_err(map_sql_err)?;
        Ok(TenantRecord {
            id: tenant_id.to_string(),
            name: name.trim().to_string(),
            created_at,
        })
    }

    /// Mints a high-entropy bearer token and stores ONLY its SHA-256 hash in SQLite.
    pub fn issue_member_token(
        &self,
        tenant_id: &str,
        member_id: &str,
        role_scope: &str,
    ) -> Result<String> {
        validate_slug(tenant_id, "tenant_id")?;
        validate_slug(member_id, "member_id")?;
        if role_scope.trim().is_empty() {
            return Err(HarnessError::Validation(
                "role_scope must not be empty".into(),
            ));
        }

        let token = format!(
            "omf_tok_{}_{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let token_hash = Sha256Digest::from_bytes(token.as_bytes());
        let conn = self.store.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO tenant_memberships (token_hash, tenant_id, member_id, role_scope, revoked_at, created_at)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![
                token_hash.as_str(),
                tenant_id,
                member_id,
                role_scope.trim(),
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(token)
    }

    pub fn revoke_member_tokens(&self, tenant_id: &str, member_id: &str) -> Result<usize> {
        let conn = self.store.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE tenant_memberships SET revoked_at = ?1
                 WHERE tenant_id = ?2 AND member_id = ?3 AND revoked_at IS NULL",
                params![Utc::now().to_rfc3339(), tenant_id, member_id],
            )
            .map_err(map_sql_err)?;
        Ok(changed)
    }

    pub fn authenticate_token(&self, bearer_token: &str) -> Result<AuthenticatedTenantMember> {
        if bearer_token.trim().is_empty() {
            return Err(HarnessError::PolicyDenied(
                "missing tenant bearer token".into(),
            ));
        }
        let token_hash = Sha256Digest::from_bytes(bearer_token.as_bytes());
        let conn = self.store.conn.lock().expect("sqlite lock");
        let row = conn
            .query_row(
                "SELECT tenant_id, member_id, role_scope, revoked_at
                 FROM tenant_memberships WHERE token_hash = ?1",
                params![token_hash.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;

        match row {
            Some((tenant_id, member_id, role_scope, None)) => Ok(AuthenticatedTenantMember {
                tenant_id,
                member_id,
                role_scope,
            }),
            Some((_, member_id, _, Some(_))) => Err(HarnessError::PolicyDenied(format!(
                "tenant token for member '{member_id}' has been revoked"
            ))),
            None => Err(HarnessError::PolicyDenied(
                "invalid tenant bearer token".into(),
            )),
        }
    }

    pub fn bind_project_to_tenant(&self, project_id: &ProjectId, tenant_id: &str) -> Result<()> {
        validate_slug(tenant_id, "tenant_id")?;
        let conn = self.store.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO project_tenants (project_id, tenant_id, bound_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET tenant_id = excluded.tenant_id, bound_at = excluded.bound_at",
            params![project_id.as_str(), tenant_id, Utc::now().to_rfc3339()],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn authorize_project_access(
        &self,
        member: &AuthenticatedTenantMember,
        project_id: &ProjectId,
    ) -> Result<()> {
        let conn = self.store.conn.lock().expect("sqlite lock");
        let owner_tenant: Option<String> = conn
            .query_row(
                "SELECT tenant_id FROM project_tenants WHERE project_id = ?1",
                params![project_id.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;

        match owner_tenant {
            Some(owner) if owner == member.tenant_id => Ok(()),
            Some(owner) => Err(HarnessError::PolicyDenied(format!(
                "cross-tenant access denied: member '{}' (tenant '{}') cannot access project '{}' (tenant '{}')",
                member.member_id, member.tenant_id, project_id, owner
            ))),
            None => Err(HarnessError::PolicyDenied(format!(
                "project '{}' is not bound to any tenant (fail-closed ACL)",
                project_id
            ))),
        }
    }
}

/// Fail-closed tenant-scoped wrapper around `SqliteStore`.
pub struct TenantScopedStore<'a> {
    store: &'a SqliteStore,
    member: &'a AuthenticatedTenantMember,
}

impl<'a> TenantScopedStore<'a> {
    pub fn new(store: &'a SqliteStore, member: &'a AuthenticatedTenantMember) -> Self {
        Self { store, member }
    }

    fn check_acl(&self, project_id: &ProjectId) -> Result<()> {
        TenantManager::new(self.store).authorize_project_access(self.member, project_id)
    }

    pub fn get_run(&self, project_id: &ProjectId, run_id: &RunId) -> Result<RunRecord> {
        self.check_acl(project_id)?;
        let run = self.store.get_run(project_id, run_id)?;
        if run.project_id != *project_id {
            return Err(HarnessError::PolicyDenied(
                "run project mismatch rejected by tenant boundary".into(),
            ));
        }
        Ok(run)
    }

    pub fn list_runs(&self, project_id: &ProjectId) -> Result<Vec<RunRecord>> {
        self.check_acl(project_id)?;
        self.store.list_runs(project_id)
    }

    pub fn list_tickets(&self, project_id: &ProjectId) -> Result<Vec<Ticket>> {
        self.check_acl(project_id)?;
        self.store.list_tickets(project_id)
    }

    pub fn list_approvals(&self, project_id: &ProjectId) -> Result<Vec<ApprovalRecord>> {
        self.check_acl(project_id)?;
        self.store.list_approvals(project_id)
    }
}

fn validate_slug(val: &str, field: &str) -> Result<()> {
    if !(2..=64).contains(&val.len())
        || !val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(HarnessError::Validation(format!(
            "invalid {field}: '{val}'"
        )));
    }
    Ok(())
}
