use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use harness_core::{HarnessError, ProjectId, Role, RunId, RunStatus};
use harness_store::{ProjectRecord, RunRecord, SqliteStore, TenantManager, TenantScopedStore};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ohmyfave-mt-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn multi_tenant_tokens_are_hashed_only_revoked_and_block_cross_tenant_reads() {
    let tmp = TempDir::new();
    let store = Arc::new(SqliteStore::open(&tmp.0).unwrap());
    let tm = TenantManager::new(&store);

    tm.create_tenant("tenant-alpha", "Alpha Corp").unwrap();
    tm.create_tenant("tenant-beta", "Beta Corp").unwrap();

    let proj_a = ProjectId::new("proj-alpha").unwrap();
    let proj_b = ProjectId::new("proj-beta").unwrap();
    let proj_unbound = ProjectId::new("proj-unbound").unwrap();

    for p in [&proj_a, &proj_b, &proj_unbound] {
        store
            .create_or_get_project(&ProjectRecord {
                id: p.clone(),
                name: p.as_str().into(),
                repo_path: "repo".into(),
                created_at: Utc::now(),
            })
            .unwrap();
    }

    tm.bind_project_to_tenant(&proj_a, "tenant-alpha").unwrap();
    tm.bind_project_to_tenant(&proj_b, "tenant-beta").unwrap();

    let run_a = RunId::new("run-alpha-1").unwrap();
    store
        .create_run(&RunRecord {
            id: run_a.clone(),
            project_id: proj_a.clone(),
            plan_id: None,
            role: Role::BackEnd,
            status: RunStatus::Running,
            revision: 1,
            policy_revision: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();

    let tok_a = tm
        .issue_member_token("tenant-alpha", "alice", "operator")
        .unwrap();
    let tok_b = tm
        .issue_member_token("tenant-beta", "bob", "operator")
        .unwrap();

    // Ensure raw bearer token NEVER appears anywhere inside harness.db on disk!
    let db_bytes = fs::read(tmp.0.join("harness.db")).unwrap();
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    assert!(
        !db_lossy.contains(&tok_a) && !db_lossy.contains(&tok_b),
        "plaintext bearer tokens must never be persisted in SQLite"
    );

    let alice = tm.authenticate_token(&tok_a).unwrap();
    let bob = tm.authenticate_token(&tok_b).unwrap();

    let alice_store = TenantScopedStore::new(&store, &alice);
    let bob_store = TenantScopedStore::new(&store, &bob);

    // Same-tenant access succeeds
    assert_eq!(alice_store.list_runs(&proj_a).unwrap().len(), 1);
    assert!(alice_store.get_run(&proj_a, &run_a).is_ok());

    // Cross-tenant and unbound-project access fails closed
    assert!(matches!(
        bob_store.list_runs(&proj_a),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        bob_store.get_run(&proj_a, &run_a),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        alice_store.list_runs(&proj_unbound),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Concurrent reads across threads on WAL store remain isolated and error-free
    let store_c1 = Arc::clone(&store);
    let store_c2 = Arc::clone(&store);
    let pa = proj_a.clone();
    let pa2 = proj_a.clone();
    let pb = proj_b.clone();
    let ta = tok_a.clone();
    let tb = tok_b.clone();
    let h1 = std::thread::spawn(move || {
        let tm = TenantManager::new(&store_c1);
        let m = tm.authenticate_token(&ta).unwrap();
        assert_eq!(
            TenantScopedStore::new(&store_c1, &m)
                .list_runs(&pa)
                .unwrap()
                .len(),
            1
        );
    });
    let h2 = std::thread::spawn(move || {
        let tm = TenantManager::new(&store_c2);
        let m = tm.authenticate_token(&tb).unwrap();
        assert!(
            TenantScopedStore::new(&store_c2, &m)
                .list_runs(&pa2)
                .is_err()
        );
        assert_eq!(
            TenantScopedStore::new(&store_c2, &m)
                .list_runs(&pb)
                .unwrap()
                .len(),
            0
        );
    });
    h1.join().unwrap();
    h2.join().unwrap();

    // Revocation invalidates bearer token immediately
    assert_eq!(tm.revoke_member_tokens("tenant-alpha", "alice").unwrap(), 1);
    assert!(matches!(
        tm.authenticate_token(&tok_a),
        Err(HarnessError::PolicyDenied(_))
    ));
}
