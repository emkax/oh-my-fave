use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use harness_core::{
    ApprovalId, ApprovalRecord, ArtifactId, ArtifactRef, GitSha, HarnessError, LeaseId,
    OperationId, PlanId, PlanRevision, PlanStatus, ProjectId, Result, RunId, RunStatus,
    SafePathPattern, ScopeLease, SessionId, Sha256Digest, Ticket, TicketId, TicketStatus,
    VerificationResult,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::models::{
    AgentSessionRecord, GitHubMappingRecord, OutboxOperationRecord, OutboxStatus, ProjectRecord,
    RunRecord, ToolEventRecord,
};

const MIGRATION_0001: &str = include_str!("../migrations/0001_initial.sql");
const MIGRATION_0002: &str = include_str!("../migrations/0002_post_mvp.sql");

pub(crate) fn map_sql_err(err: rusqlite::Error) -> HarnessError {
    HarnessError::Io(format!("sqlite error: {err}"))
}

fn parse_dt(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| HarnessError::Validation(format!("invalid timestamp '{raw}': {e}")))
}

#[cfg(unix)]
fn restrict_permissions_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| HarnessError::Io(format!("chmod dir {}: {e}", path.display())))
}

#[cfg(not(unix))]
fn restrict_permissions_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn restrict_permissions_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| HarnessError::Io(format!("chmod file {}: {e}", path.display())))
}

#[cfg(not(unix))]
fn restrict_permissions_file(_path: &Path) -> Result<()> {
    Ok(())
}

/// SQLite-backed durable control-plane state store with project partitioning and CAS.
#[derive(Debug, Clone)]
pub struct SqliteStore {
    pub(crate) conn: Arc<Mutex<Connection>>,
    state_root: PathBuf,
}

impl SqliteStore {
    pub fn open(state_root: impl AsRef<Path>) -> Result<Self> {
        let root = state_root.as_ref().to_path_buf();
        std::fs::create_dir_all(&root)
            .map_err(|e| HarnessError::Io(format!("create state root {}: {e}", root.display())))?;
        restrict_permissions_dir(&root)?;

        let db_path = root.join("harness.db");
        let conn = Connection::open(&db_path).map_err(map_sql_err)?;
        if db_path.exists() {
            restrict_permissions_file(&db_path)?;
        }

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(map_sql_err)?;

        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            state_root: root,
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory(state_root: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(map_sql_err)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(map_sql_err)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            state_root: state_root.as_ref().to_path_buf(),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    fn migrate(&self) -> Result<()> {
        let mut conn = self.conn.lock().expect("sqlite lock");
        let tx = conn.transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL
            );",
        )
        .map_err(map_sql_err)?;

        let applied: Option<i64> = tx
            .query_row(
                "SELECT version FROM schema_migrations WHERE version = 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;

        if applied.is_none() {
            tx.execute_batch(MIGRATION_0001).map_err(map_sql_err)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![1_i64, Utc::now().to_rfc3339()],
            )
            .map_err(map_sql_err)?;
        }

        let applied_v2: Option<i64> = tx
            .query_row(
                "SELECT version FROM schema_migrations WHERE version = 2",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;

        if applied_v2.is_none() {
            tx.execute_batch(MIGRATION_0002).map_err(map_sql_err)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![2_i64, Utc::now().to_rfc3339()],
            )
            .map_err(map_sql_err)?;
        }
        tx.commit().map_err(map_sql_err)?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .map_err(map_sql_err)
    }

    pub fn create_or_get_project(&self, project: &ProjectRecord) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT OR IGNORE INTO projects (id, name, repo_path, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                project.id.as_str(),
                project.name,
                project.repo_path,
                project.created_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn get_project(&self, project_id: &ProjectId) -> Result<ProjectRecord> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.query_row(
            "SELECT id, name, repo_path, created_at FROM projects WHERE id = ?1",
            params![project_id.as_str()],
            |r| {
                let id_s: String = r.get(0)?;
                let name: String = r.get(1)?;
                let repo_path: String = r.get(2)?;
                let created_s: String = r.get(3)?;
                Ok((id_s, name, repo_path, created_s))
            },
        )
        .optional()
        .map_err(map_sql_err)?
        .ok_or_else(|| HarnessError::NotFound(format!("project not found: {project_id}")))
        .and_then(|(id_s, name, repo_path, created_s)| {
            Ok(ProjectRecord {
                id: ProjectId::new(id_s)?,
                name,
                repo_path,
                created_at: parse_dt(&created_s)?,
            })
        })
    }

    pub fn save_plan_revision(&self, plan: &PlanRevision) -> Result<()> {
        let mut conn = self.conn.lock().expect("sqlite lock");
        let tx = conn.transaction().map_err(map_sql_err)?;
        let payload = serde_json::to_string(plan)
            .map_err(|e| HarnessError::Validation(format!("serialize plan: {e}")))?;
        let status_str = serde_json::to_value(plan.status)
            .map_err(|e| HarnessError::Validation(format!("serialize plan status: {e}")))?;
        let status_text = status_str.as_str().unwrap_or("draft");

        tx.execute(
            "INSERT INTO plan_revisions (project_id, plan_id, revision, digest, status, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                plan.project_id.as_str(),
                plan.plan_id.as_str(),
                plan.revision,
                plan.digest.as_str(),
                status_text,
                payload,
                plan.created_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;

        for ticket in &plan.tickets {
            let t_json = serde_json::to_string(ticket)
                .map_err(|e| HarnessError::Validation(format!("serialize ticket: {e}")))?;
            let t_status = serde_json::to_value(ticket.status)
                .map_err(|e| HarnessError::Validation(format!("serialize ticket status: {e}")))?;
            let t_status_s = t_status.as_str().unwrap_or("draft");

            tx.execute(
                "INSERT OR REPLACE INTO tickets (project_id, id, plan_id, plan_revision, revision, role, status, payload_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    plan.project_id.as_str(),
                    ticket.id.as_str(),
                    plan.plan_id.as_str(),
                    plan.revision,
                    ticket.revision,
                    ticket.role.as_str(),
                    t_status_s,
                    t_json,
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(map_sql_err)?;

            tx.execute(
                "DELETE FROM ticket_dependencies WHERE project_id = ?1 AND ticket_id = ?2",
                params![plan.project_id.as_str(), ticket.id.as_str()],
            )
            .map_err(map_sql_err)?;

            for dep in &ticket.dependencies {
                tx.execute(
                    "INSERT INTO ticket_dependencies (project_id, ticket_id, depends_on_id) VALUES (?1, ?2, ?3)",
                    params![plan.project_id.as_str(), ticket.id.as_str(), dep.as_str()],
                )
                .map_err(map_sql_err)?;
            }
        }

        tx.commit().map_err(map_sql_err)?;
        Ok(())
    }

    pub fn get_plan_revision(
        &self,
        project_id: &ProjectId,
        plan_id: &PlanId,
        revision: u32,
    ) -> Result<PlanRevision> {
        let conn = self.conn.lock().expect("sqlite lock");
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM plan_revisions WHERE project_id = ?1 AND plan_id = ?2 AND revision = ?3",
                params![project_id.as_str(), plan_id.as_str(), revision],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some(raw) = payload else {
            let exists_elsewhere: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM plan_revisions WHERE plan_id = ?1 AND revision = ?2 LIMIT 1",
                    params![plan_id.as_str(), revision],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            if exists_elsewhere.is_some() {
                return Err(HarnessError::PolicyDenied(format!(
                    "cross-project plan read denied for {plan_id} rev {revision}"
                )));
            }
            return Err(HarnessError::NotFound(format!(
                "plan revision not found: {plan_id} rev {revision}"
            )));
        };

        serde_json::from_str(&raw)
            .map_err(|e| HarnessError::Validation(format!("corrupt plan json: {e}")))
    }

    pub fn approve_plan_revision_cas(
        &self,
        project_id: &ProjectId,
        plan_id: &PlanId,
        revision: u32,
    ) -> Result<PlanRevision> {
        let mut plan = self.get_plan_revision(project_id, plan_id, revision)?;
        if plan.status == PlanStatus::Approved {
            return Err(HarnessError::StateConflict(format!(
                "plan {plan_id} rev {revision} is already approved"
            )));
        }
        plan.status = PlanStatus::Approved;
        for t in &mut plan.tickets {
            if t.status == TicketStatus::Draft {
                t.status = TicketStatus::Approved;
            }
        }
        let payload = serde_json::to_string(&plan)
            .map_err(|e| HarnessError::Validation(format!("serialize plan: {e}")))?;

        let mut conn = self.conn.lock().expect("sqlite lock");
        let tx = conn.transaction().map_err(map_sql_err)?;
        let changed = tx
            .execute(
                "UPDATE plan_revisions SET status = 'approved', payload_json = ?1
                 WHERE project_id = ?2 AND plan_id = ?3 AND revision = ?4 AND status = 'draft'",
                params![payload, project_id.as_str(), plan_id.as_str(), revision],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(HarnessError::StateConflict(format!(
                "CAS failed approving plan {plan_id} rev {revision}"
            )));
        }
        for t in &plan.tickets {
            let t_json = serde_json::to_string(t)
                .map_err(|e| HarnessError::Validation(format!("serialize ticket: {e}")))?;
            tx.execute(
                "UPDATE tickets SET status = 'approved', payload_json = ?1, updated_at = ?2
                 WHERE project_id = ?3 AND id = ?4 AND status = 'draft'",
                params![
                    t_json,
                    Utc::now().to_rfc3339(),
                    project_id.as_str(),
                    t.id.as_str()
                ],
            )
            .map_err(map_sql_err)?;
        }
        tx.commit().map_err(map_sql_err)?;
        Ok(plan)
    }

    pub fn get_ticket(&self, project_id: &ProjectId, ticket_id: &TicketId) -> Result<Ticket> {
        let conn = self.conn.lock().expect("sqlite lock");
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM tickets WHERE project_id = ?1 AND id = ?2",
                params![project_id.as_str(), ticket_id.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some(raw) = payload else {
            return Err(HarnessError::NotFound(format!(
                "ticket {ticket_id} not found in project {project_id}"
            )));
        };
        serde_json::from_str(&raw)
            .map_err(|e| HarnessError::Validation(format!("corrupt ticket json: {e}")))
    }

    pub fn list_tickets(&self, project_id: &ProjectId) -> Result<Vec<Ticket>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare("SELECT payload_json FROM tickets WHERE project_id = ?1 ORDER BY id ASC")
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str()], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row.map_err(map_sql_err)?;
            let ticket: Ticket = serde_json::from_str(&raw)
                .map_err(|e| HarnessError::Validation(format!("corrupt ticket json: {e}")))?;
            out.push(ticket);
        }
        Ok(out)
    }

    pub fn transition_ticket_cas(
        &self,
        project_id: &ProjectId,
        ticket_id: &TicketId,
        expected_revision: u32,
        next_status: TicketStatus,
    ) -> Result<Ticket> {
        let mut ticket = self.get_ticket(project_id, ticket_id)?;
        if ticket.revision != expected_revision {
            return Err(HarnessError::StateConflict(format!(
                "ticket {ticket_id} revision conflict: expected {expected_revision}, got {}",
                ticket.revision
            )));
        }
        ticket.status = ticket.status.transition_to(next_status)?;
        ticket.revision += 1;
        let t_json = serde_json::to_string(&ticket)
            .map_err(|e| HarnessError::Validation(format!("serialize ticket: {e}")))?;
        let status_val = serde_json::to_value(ticket.status)
            .map_err(|e| HarnessError::Validation(format!("serialize status: {e}")))?;
        let status_s = status_val.as_str().unwrap_or("draft");

        let conn = self.conn.lock().expect("sqlite lock");
        let updated = conn
            .execute(
                "UPDATE tickets SET revision = ?1, status = ?2, payload_json = ?3, updated_at = ?4
                 WHERE project_id = ?5 AND id = ?6 AND revision = ?7",
                params![
                    ticket.revision,
                    status_s,
                    t_json,
                    Utc::now().to_rfc3339(),
                    project_id.as_str(),
                    ticket_id.as_str(),
                    expected_revision
                ],
            )
            .map_err(map_sql_err)?;
        if updated == 0 {
            return Err(HarnessError::StateConflict(format!(
                "concurrent CAS conflict updating ticket {ticket_id}"
            )));
        }
        Ok(ticket)
    }

    pub fn create_run(&self, run: &RunRecord) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        let status_val = serde_json::to_value(run.status)
            .map_err(|e| HarnessError::Validation(format!("serialize run status: {e}")))?;
        conn.execute(
            "INSERT INTO runs (id, project_id, plan_id, role, status, revision, policy_revision, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                run.id.as_str(),
                run.project_id.as_str(),
                run.plan_id.as_ref().map(|p| p.as_str()),
                run.role.as_str(),
                status_val.as_str().unwrap_or("pending"),
                run.revision,
                run.policy_revision,
                run.created_at.to_rfc3339(),
                run.updated_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn get_run(&self, project_id: &ProjectId, run_id: &RunId) -> Result<RunRecord> {
        let conn = self.conn.lock().expect("sqlite lock");
        let row = conn
            .query_row(
                "SELECT id, project_id, plan_id, role, status, revision, policy_revision, created_at, updated_at
                 FROM runs WHERE id = ?1",
                params![run_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, u32>(5)?,
                        r.get::<_, u32>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((id_s, proj_s, plan_s, role_s, status_s, revision, policy_revision, c_at, u_at)) =
            row
        else {
            return Err(HarnessError::NotFound(format!("run not found: {run_id}")));
        };
        if proj_s != project_id.as_str() {
            return Err(HarnessError::PolicyDenied(format!(
                "cross-project run read denied: {run_id}"
            )));
        }
        let status: RunStatus = serde_json::from_value(serde_json::Value::String(status_s))
            .map_err(|e| HarnessError::Validation(format!("invalid run status: {e}")))?;

        Ok(RunRecord {
            id: RunId::new(id_s)?,
            project_id: ProjectId::new(proj_s)?,
            plan_id: plan_s.map(PlanId::new).transpose()?,
            role: role_s.parse()?,
            status,
            revision,
            policy_revision,
            created_at: parse_dt(&c_at)?,
            updated_at: parse_dt(&u_at)?,
        })
    }

    pub fn update_run_status_cas(
        &self,
        project_id: &ProjectId,
        run_id: &RunId,
        expected_revision: u32,
        next_status: RunStatus,
    ) -> Result<RunRecord> {
        let _existing = self.get_run(project_id, run_id)?;
        let status_val = serde_json::to_value(next_status)
            .map_err(|e| HarnessError::Validation(format!("serialize run status: {e}")))?;
        let conn = self.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE runs SET status = ?1, revision = revision + 1, updated_at = ?2
                 WHERE id = ?3 AND project_id = ?4 AND revision = ?5",
                params![
                    status_val.as_str().unwrap_or("pending"),
                    Utc::now().to_rfc3339(),
                    run_id.as_str(),
                    project_id.as_str(),
                    expected_revision
                ],
            )
            .map_err(map_sql_err)?;
        drop(conn);
        if changed == 0 {
            return Err(HarnessError::StateConflict(format!(
                "CAS failed updating run {run_id} from rev {expected_revision}"
            )));
        }
        self.get_run(project_id, run_id)
    }

    pub fn upsert_agent_session(&self, sess: &AgentSessionRecord) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT OR REPLACE INTO agent_sessions
             (id, project_id, run_id, role, ticket_id, pi_session_id, pi_session_file, policy_revision, base_sha, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                sess.id.as_str(),
                sess.project_id.as_str(),
                sess.run_id.as_str(),
                sess.role.as_str(),
                sess.ticket_id.as_ref().map(|t| t.as_str()),
                sess.pi_session_id,
                sess.pi_session_file,
                sess.policy_revision,
                sess.base_sha.as_ref().map(|g| g.as_str()),
                sess.status,
                sess.updated_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn list_active_leases(&self, project_id: &ProjectId) -> Result<Vec<ScopeLease>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, run_id, ticket_id, role, write_paths_json, acquired_at, expires_at, released_at
                 FROM leases WHERE project_id = ?1 AND released_at IS NULL",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (id_s, proj_s, run_s, tkt_s, role_s, paths_s, acq_s, exp_s, rel_s) =
                row.map_err(map_sql_err)?;
            let write_paths: Vec<SafePathPattern> = serde_json::from_str(&paths_s)
                .map_err(|e| HarnessError::Validation(format!("corrupt lease paths: {e}")))?;
            out.push(ScopeLease {
                id: LeaseId::new(id_s)?,
                project_id: ProjectId::new(proj_s)?,
                run_id: RunId::new(run_s)?,
                ticket_id: TicketId::new(tkt_s)?,
                role: role_s.parse()?,
                write_paths,
                acquired_at: parse_dt(&acq_s)?,
                expires_at: parse_dt(&exp_s)?,
                released_at: rel_s.as_deref().map(parse_dt).transpose()?,
            });
        }
        Ok(out)
    }

    pub fn insert_lease(&self, lease: &ScopeLease) -> Result<()> {
        let paths_json = serde_json::to_string(&lease.write_paths)
            .map_err(|e| HarnessError::Validation(format!("serialize lease paths: {e}")))?;
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO leases (id, project_id, run_id, ticket_id, role, write_paths_json, acquired_at, expires_at, released_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                lease.id.as_str(),
                lease.project_id.as_str(),
                lease.run_id.as_str(),
                lease.ticket_id.as_str(),
                lease.role.as_str(),
                paths_json,
                lease.acquired_at.to_rfc3339(),
                lease.expires_at.to_rfc3339(),
                lease.released_at.map(|d| d.to_rfc3339())
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn release_lease(&self, project_id: &ProjectId, lease_id: &LeaseId) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE leases SET released_at = ?1 WHERE id = ?2 AND project_id = ?3 AND released_at IS NULL",
                params![Utc::now().to_rfc3339(), lease_id.as_str(), project_id.as_str()],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(HarnessError::NotFound(format!(
                "active lease {lease_id} not found for project {project_id}"
            )));
        }
        Ok(())
    }

    pub fn save_approval(&self, approval: &ApprovalRecord) -> Result<()> {
        let payload = serde_json::to_string(approval)
            .map_err(|e| HarnessError::Validation(format!("serialize approval: {e}")))?;
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO approvals
             (id, project_id, actor, operation_type, canonical_arg_digest, scope, plan_id, plan_revision, created_at, expires_at, nonce, consumed_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                approval.id.as_str(),
                approval.project_id.as_str(),
                approval.actor,
                approval.operation_type,
                approval.canonical_arg_digest.as_str(),
                approval.scope,
                approval.plan_id.as_ref().map(|p| p.as_str()),
                approval.plan_revision,
                approval.created_at.to_rfc3339(),
                approval.expires_at.to_rfc3339(),
                approval.nonce,
                approval.consumed_at.map(|c| c.to_rfc3339()),
                payload
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn get_approval(
        &self,
        project_id: &ProjectId,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRecord> {
        let conn = self.conn.lock().expect("sqlite lock");
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT project_id, payload_json FROM approvals WHERE id = ?1",
                params![approval_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?;
        let Some((proj_s, raw)) = row else {
            return Err(HarnessError::NotFound(format!(
                "approval not found: {approval_id}"
            )));
        };
        if proj_s != project_id.as_str() {
            return Err(HarnessError::PolicyDenied(format!(
                "cross-project approval read denied: {approval_id}"
            )));
        }
        serde_json::from_str(&raw)
            .map_err(|e| HarnessError::Validation(format!("corrupt approval json: {e}")))
    }

    pub fn consume_approval(
        &self,
        project_id: &ProjectId,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRecord> {
        let mut rec = self.get_approval(project_id, approval_id)?;
        let now = Utc::now();
        if rec.consumed_at.is_some() {
            return Err(HarnessError::PolicyDenied(format!(
                "approval {approval_id} already consumed"
            )));
        }
        if rec.expires_at < now {
            return Err(HarnessError::PolicyDenied(format!(
                "approval {approval_id} expired"
            )));
        }
        rec.consumed_at = Some(now);
        let payload = serde_json::to_string(&rec)
            .map_err(|e| HarnessError::Validation(format!("serialize approval: {e}")))?;

        let conn = self.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE approvals SET consumed_at = ?1, payload_json = ?2
                 WHERE id = ?3 AND project_id = ?4 AND consumed_at IS NULL",
                params![
                    now.to_rfc3339(),
                    payload,
                    approval_id.as_str(),
                    project_id.as_str()
                ],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(HarnessError::PolicyDenied(format!(
                "approval {approval_id} replay blocked by atomic consume"
            )));
        }
        Ok(rec)
    }

    pub fn save_artifact_ref(&self, art: &ArtifactRef) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO artifact_refs
             (id, project_id, owner_role, run_id, relative_path, media_type, sha256, size_bytes, provenance, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                art.id.as_str(),
                art.project_id.as_str(),
                art.owner_role.as_str(),
                art.run_id.as_str(),
                art.relative_path.as_str(),
                art.media_type,
                art.sha256.as_str(),
                art.size_bytes as i64,
                art.provenance,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn get_artifact_ref(
        &self,
        project_id: &ProjectId,
        artifact_id: &ArtifactId,
    ) -> Result<ArtifactRef> {
        let conn = self.conn.lock().expect("sqlite lock");
        let row = conn
            .query_row(
                "SELECT id, project_id, owner_role, run_id, relative_path, media_type, sha256, size_bytes, provenance
                 FROM artifact_refs WHERE id = ?1",
                params![artifact_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((id_s, proj_s, role_s, run_s, path_s, media_type, sha_s, size_bytes, provenance)) =
            row
        else {
            return Err(HarnessError::NotFound(format!(
                "artifact not found: {artifact_id}"
            )));
        };
        if proj_s != project_id.as_str() {
            return Err(HarnessError::PolicyDenied(format!(
                "cross-project artifact read denied: {artifact_id}"
            )));
        }

        Ok(ArtifactRef {
            schema_version: 1,
            id: ArtifactId::new(id_s)?,
            project_id: ProjectId::new(proj_s)?,
            owner_role: role_s.parse()?,
            run_id: RunId::new(run_s)?,
            relative_path: SafePathPattern::new(path_s)?,
            media_type,
            sha256: Sha256Digest::new(sha_s)?,
            size_bytes: u64::try_from(size_bytes)
                .map_err(|_| HarnessError::Validation("negative artifact size".into()))?,
            provenance,
        })
    }

    pub fn record_tool_event(&self, ev: &ToolEventRecord) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO tool_events
             (project_id, run_id, session_id, ticket_id, role, correlation_id, tool_name, decision, reason_code, latency_ms, policy_revision, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                ev.project_id.as_str(),
                ev.run_id.as_str(),
                ev.session_id.as_ref().map(|s| s.as_str()),
                ev.ticket_id.as_ref().map(|t| t.as_str()),
                ev.role.as_str(),
                ev.correlation_id,
                ev.tool_name,
                ev.decision,
                ev.reason_code,
                ev.latency_ms,
                ev.policy_revision,
                ev.created_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn list_tool_events(
        &self,
        project_id: &ProjectId,
        run_id: &RunId,
    ) -> Result<Vec<ToolEventRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT project_id, run_id, session_id, ticket_id, role, correlation_id, tool_name, decision, reason_code, latency_ms, policy_revision, created_at
                 FROM tool_events WHERE project_id = ?1 AND run_id = ?2 ORDER BY seq ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str(), run_id.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, u32>(10)?,
                    r.get::<_, String>(11)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (
                proj_s,
                run_s,
                sess_s,
                tkt_s,
                role_s,
                corr,
                tool_name,
                decision,
                reason_code,
                latency_ms,
                policy_revision,
                c_at,
            ) = row.map_err(map_sql_err)?;
            out.push(ToolEventRecord {
                project_id: ProjectId::new(proj_s)?,
                run_id: RunId::new(run_s)?,
                session_id: sess_s.map(SessionId::new).transpose()?,
                ticket_id: tkt_s.map(TicketId::new).transpose()?,
                role: role_s.parse()?,
                correlation_id: corr,
                tool_name,
                decision,
                reason_code,
                latency_ms,
                policy_revision,
                created_at: parse_dt(&c_at)?,
            });
        }
        Ok(out)
    }

    pub fn save_gate_result(
        &self,
        gate_id: &str,
        project_id: &ProjectId,
        gate: &VerificationResult,
    ) -> Result<()> {
        let payload = serde_json::to_string(gate)
            .map_err(|e| HarnessError::Validation(format!("serialize gate: {e}")))?;
        let ev_kind = serde_json::to_value(gate.evidence_kind)
            .map_err(|e| HarnessError::Validation(format!("serialize evidence kind: {e}")))?;
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT INTO gate_results
             (id, project_id, run_id, ticket_id, git_sha, profile, exit_code, log_artifact_id, passed, evidence_kind, invalidated_by_sha, payload_json, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                gate_id,
                project_id.as_str(),
                gate.run_id.as_str(),
                gate.ticket_id.as_str(),
                gate.git_sha.as_str(),
                gate.profile,
                gate.exit_code,
                gate.log_artifact_id.as_str(),
                i64::from(gate.passed),
                ev_kind.as_str().unwrap_or("local"),
                gate.invalidated_by_sha.as_ref().map(|g| g.as_str()),
                payload,
                gate.recorded_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn invalidate_gates_for_sha_change(
        &self,
        project_id: &ProjectId,
        ticket_id: &TicketId,
        new_sha: &GitSha,
    ) -> Result<usize> {
        let conn = self.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE gate_results SET invalidated_by_sha = ?1
                 WHERE project_id = ?2 AND ticket_id = ?3 AND git_sha != ?1 AND invalidated_by_sha IS NULL",
                params![new_sha.as_str(), project_id.as_str(), ticket_id.as_str()],
            )
            .map_err(map_sql_err)?;
        Ok(changed)
    }

    pub fn upsert_github_mapping(&self, m: &GitHubMappingRecord) -> Result<()> {
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT OR REPLACE INTO github_mappings
             (project_id, ticket_id, issue_number, issue_node_id, project_item_id, last_synced_revision, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                m.project_id.as_str(),
                m.ticket_id.as_str(),
                m.issue_number as i64,
                m.issue_node_id,
                m.project_item_id,
                m.last_synced_revision,
                m.updated_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn insert_outbox_op(&self, op: &OutboxOperationRecord) -> Result<()> {
        let payload_s = serde_json::to_string(&op.payload)
            .map_err(|e| HarnessError::Validation(format!("serialize outbox payload: {e}")))?;
        let conn = self.conn.lock().expect("sqlite lock");
        conn.execute(
            "INSERT OR IGNORE INTO outbox_operations
             (id, project_id, plan_id, ticket_id, kind, status, revision, attempts, last_error, payload_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                op.id.as_str(),
                op.project_id.as_str(),
                op.plan_id.as_str(),
                op.ticket_id.as_str(),
                op.kind,
                op.status.as_str(),
                op.revision,
                op.attempts,
                op.last_error,
                payload_s,
                op.updated_at.to_rfc3339()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn update_outbox_status_cas(
        &self,
        project_id: &ProjectId,
        op_id: &harness_core::OperationId,
        expected_revision: u32,
        next_status: OutboxStatus,
        last_error: Option<&str>,
    ) -> Result<u32> {
        let conn = self.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE outbox_operations
                 SET status = ?1, revision = revision + 1, attempts = attempts + 1, last_error = ?2, updated_at = ?3
                 WHERE id = ?4 AND project_id = ?5 AND revision = ?6",
                params![
                    next_status.as_str(),
                    last_error,
                    Utc::now().to_rfc3339(),
                    op_id.as_str(),
                    project_id.as_str(),
                    expected_revision
                ],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(HarnessError::StateConflict(format!(
                "CAS failed updating outbox operation {op_id} at rev {expected_revision}"
            )));
        }
        Ok(expected_revision + 1)
    }

    pub fn list_gate_results(
        &self,
        project_id: &ProjectId,
        ticket_id: &TicketId,
    ) -> Result<Vec<(VerificationResult, Option<GitSha>)>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT payload_json, invalidated_by_sha FROM gate_results WHERE project_id = ?1 AND ticket_id = ?2 ORDER BY recorded_at ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str(), ticket_id.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (raw, inv) = row.map_err(map_sql_err)?;
            let vr: VerificationResult = serde_json::from_str(&raw)
                .map_err(|e| HarnessError::Validation(format!("corrupt gate json: {e}")))?;
            let inv_sha = inv.map(GitSha::new).transpose()?;
            out.push((vr, inv_sha));
        }
        Ok(out)
    }

    pub fn get_github_mapping(
        &self,
        project_id: &ProjectId,
        ticket_id: &TicketId,
    ) -> Result<Option<GitHubMappingRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let row = conn
            .query_row(
                "SELECT project_id, ticket_id, issue_number, issue_node_id, project_item_id, last_synced_revision, updated_at
                 FROM github_mappings WHERE project_id = ?1 AND ticket_id = ?2",
                params![project_id.as_str(), ticket_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, u32>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;
        row.map(
            |(proj_s, tkt_s, num, node_id, item_id, rev, u_at)| -> Result<GitHubMappingRecord> {
                Ok(GitHubMappingRecord {
                    project_id: ProjectId::new(proj_s)?,
                    ticket_id: TicketId::new(tkt_s)?,
                    issue_number: u64::try_from(num)
                        .map_err(|_| HarnessError::Validation("negative issue number".into()))?,
                    issue_node_id: node_id,
                    project_item_id: item_id,
                    last_synced_revision: rev,
                    updated_at: parse_dt(&u_at)?,
                })
            },
        )
        .transpose()
    }

    pub fn list_github_mappings(&self, project_id: &ProjectId) -> Result<Vec<GitHubMappingRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT project_id, ticket_id, issue_number, issue_node_id, project_item_id, last_synced_revision, updated_at
                 FROM github_mappings WHERE project_id = ?1 ORDER BY ticket_id ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, u32>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (proj_s, tkt_s, num, node_id, item_id, rev, u_at) = row.map_err(map_sql_err)?;
            out.push(GitHubMappingRecord {
                project_id: ProjectId::new(proj_s)?,
                ticket_id: TicketId::new(tkt_s)?,
                issue_number: u64::try_from(num)
                    .map_err(|_| HarnessError::Validation("negative issue number".into()))?,
                issue_node_id: node_id,
                project_item_id: item_id,
                last_synced_revision: rev,
                updated_at: parse_dt(&u_at)?,
            });
        }
        Ok(out)
    }

    pub fn get_outbox_op(
        &self,
        project_id: &ProjectId,
        op_id: &OperationId,
    ) -> Result<Option<OutboxOperationRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let row = conn
            .query_row(
                "SELECT id, project_id, plan_id, ticket_id, kind, status, revision, attempts, last_error, payload_json, updated_at
                 FROM outbox_operations WHERE project_id = ?1 AND id = ?2",
                params![project_id.as_str(), op_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, u32>(6)?,
                        r.get::<_, u32>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, String>(9)?,
                        r.get::<_, String>(10)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;
        row.map(parse_outbox_row).transpose()
    }

    pub fn list_outbox_ops(
        &self,
        project_id: &ProjectId,
        plan_id: &PlanId,
    ) -> Result<Vec<OutboxOperationRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, plan_id, ticket_id, kind, status, revision, attempts, last_error, payload_json, updated_at
                 FROM outbox_operations WHERE project_id = ?1 AND plan_id = ?2 ORDER BY id ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str(), plan_id.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, u32>(6)?,
                    r.get::<_, u32>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(parse_outbox_row(row.map_err(map_sql_err)?)?);
        }
        Ok(out)
    }

    pub fn update_outbox_cas(
        &self,
        project_id: &ProjectId,
        op_id: &OperationId,
        expected_revision: u32,
        next_status: OutboxStatus,
        last_error: Option<&str>,
        payload: &serde_json::Value,
    ) -> Result<u32> {
        let payload_s = serde_json::to_string(payload)
            .map_err(|e| HarnessError::Validation(format!("serialize outbox payload: {e}")))?;
        let conn = self.conn.lock().expect("sqlite lock");
        let changed = conn
            .execute(
                "UPDATE outbox_operations
                 SET status = ?1, revision = revision + 1, attempts = attempts + 1, last_error = ?2, payload_json = ?3, updated_at = ?4
                 WHERE id = ?5 AND project_id = ?6 AND revision = ?7",
                params![
                    next_status.as_str(),
                    last_error,
                    payload_s,
                    Utc::now().to_rfc3339(),
                    op_id.as_str(),
                    project_id.as_str(),
                    expected_revision
                ],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(HarnessError::StateConflict(format!(
                "CAS failed updating outbox operation {op_id} at rev {expected_revision}"
            )));
        }
        Ok(expected_revision + 1)
    }

    pub fn list_approvals(&self, project_id: &ProjectId) -> Result<Vec<ApprovalRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT payload_json FROM approvals WHERE project_id = ?1 ORDER BY created_at ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str()], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row.map_err(map_sql_err)?;
            out.push(
                serde_json::from_str(&raw)
                    .map_err(|e| HarnessError::Validation(format!("corrupt approval json: {e}")))?,
            );
        }
        Ok(out)
    }

    pub fn list_runs(&self, project_id: &ProjectId) -> Result<Vec<RunRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, plan_id, role, status, revision, policy_revision, created_at, updated_at
                 FROM runs WHERE project_id = ?1 ORDER BY created_at ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, u32>(5)?,
                    r.get::<_, u32>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (id_s, proj_s, plan_s, role_s, status_s, revision, policy_revision, c_at, u_at) =
                row.map_err(map_sql_err)?;
            let status: RunStatus = serde_json::from_value(serde_json::Value::String(status_s))
                .map_err(|e| HarnessError::Validation(format!("invalid run status: {e}")))?;
            out.push(RunRecord {
                id: RunId::new(id_s)?,
                project_id: ProjectId::new(proj_s)?,
                plan_id: plan_s.map(PlanId::new).transpose()?,
                role: role_s.parse()?,
                status,
                revision,
                policy_revision,
                created_at: parse_dt(&c_at)?,
                updated_at: parse_dt(&u_at)?,
            });
        }
        Ok(out)
    }

    /// Atomically records a GitHub webhook delivery ID once. Returns `true` if newly inserted,
    /// or `false` if this delivery ID was already seen (replay protection).
    pub fn record_webhook_delivery_once(
        &self,
        delivery_id: &str,
        event_type: &str,
        payload_digest: &str,
    ) -> Result<bool> {
        if delivery_id.trim().is_empty() || delivery_id.len() > 128 {
            return Err(HarnessError::Validation(
                "webhook delivery_id must be 1..=128 characters".into(),
            ));
        }
        let conn = self.conn.lock().expect("sqlite lock");
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO webhook_deliveries (delivery_id, event_type, payload_digest, received_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![delivery_id, event_type, payload_digest, Utc::now().to_rfc3339()],
            )
            .map_err(map_sql_err)?;
        Ok(inserted == 1)
    }

    pub fn list_outbox_ops_for_ticket(
        &self,
        project_id: &ProjectId,
        ticket_id: &TicketId,
    ) -> Result<Vec<OutboxOperationRecord>> {
        let conn = self.conn.lock().expect("sqlite lock");
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, plan_id, ticket_id, kind, status, revision, attempts, last_error, payload_json, updated_at
                 FROM outbox_operations WHERE project_id = ?1 AND ticket_id = ?2 ORDER BY id ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![project_id.as_str(), ticket_id.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, u32>(6)?,
                    r.get::<_, u32>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(parse_outbox_row(row.map_err(map_sql_err)?)?);
        }
        Ok(out)
    }
}

#[allow(clippy::type_complexity)]
fn parse_outbox_row(
    row: (
        String,
        String,
        String,
        String,
        String,
        String,
        u32,
        u32,
        Option<String>,
        String,
        String,
    ),
) -> Result<OutboxOperationRecord> {
    let (id_s, proj_s, plan_s, tkt_s, kind, status_s, rev, attempts, last_error, payload_s, u_at) =
        row;
    let status = OutboxStatus::parse(&status_s)
        .ok_or_else(|| HarnessError::Validation(format!("invalid outbox status '{status_s}'")))?;
    let payload: serde_json::Value = serde_json::from_str(&payload_s)
        .map_err(|e| HarnessError::Validation(format!("corrupt outbox payload json: {e}")))?;
    Ok(OutboxOperationRecord {
        id: OperationId::new(id_s)?,
        project_id: ProjectId::new(proj_s)?,
        plan_id: PlanId::new(plan_s)?,
        ticket_id: TicketId::new(tkt_s)?,
        kind,
        status,
        revision: rev,
        attempts,
        last_error,
        payload,
        updated_at: parse_dt(&u_at)?,
    })
}
