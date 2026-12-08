use std::fs;
use std::path::PathBuf;

use harness_core::{HarnessError, PlanId, ProjectId, Role, RunId, SafePathPattern, TicketId};
use harness_store::{ProjectRecord, RunRecord, SqliteStore};
use harness_workspace::{
    AcquireWorktreeRequest, DockerIsolationBackend, FixtureSandboxBackend, IsolationKind,
    IsolationProbe, NetworkPolicy, SandboxSpec, TempGitFixture, WorktreeManager,
    resolve_confined_path,
};
use uuid::Uuid;

fn demo_app_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("demo-app")
}

#[test]
fn disjoint_worktrees_lease_conflicts_and_primary_checkout_untouched() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let state_dir = std::env::temp_dir().join(format!("harness-wt-state-{}", Uuid::new_v4()));
    let store = SqliteStore::open_in_memory(&state_dir).unwrap();

    let proj = ProjectId::new("proj-wt").unwrap();
    let run = RunId::new("run-wt-1").unwrap();
    store
        .create_or_get_project(&ProjectRecord {
            id: proj.clone(),
            name: "WT".into(),
            repo_path: fixture.path().to_string_lossy().into_owned(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store
        .create_run(&RunRecord {
            id: run.clone(),
            project_id: proj.clone(),
            plan_id: Some(PlanId::new("plan-1").unwrap()),
            role: Role::GodMode,
            status: harness_core::RunStatus::Running,
            revision: 1,
            policy_revision: 1,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();

    let mgr = WorktreeManager::new(fixture.path(), &state_dir, store).unwrap();
    let base_sha = mgr.head_sha().unwrap();
    assert_eq!(&base_sha, fixture.initial_sha());

    // Disjoint BE (server/**) and FE (web/**) worktrees succeed concurrently.
    let be_wt = mgr
        .acquire_worktree(AcquireWorktreeRequest {
            project_id: &proj,
            run_id: &run,
            ticket_id: &TicketId::new("TKT-001").unwrap(),
            role: Role::BackEnd,
            attempt_no: 1,
            base_sha: &base_sha,
            write_paths: vec![SafePathPattern::new("server/**").unwrap()],
        })
        .unwrap();
    let fe_wt = mgr
        .acquire_worktree(AcquireWorktreeRequest {
            project_id: &proj,
            run_id: &run,
            ticket_id: &TicketId::new("TKT-002").unwrap(),
            role: Role::FrontEnd,
            attempt_no: 1,
            base_sha: &base_sha,
            write_paths: vec![SafePathPattern::new("web/**").unwrap()],
        })
        .unwrap();

    assert!(be_wt.worktree_path.exists());
    assert!(fe_wt.worktree_path.exists());

    // Overlapping write scope on server/tasks.mjs is rejected while TKT-001 holds server/**.
    let overlap = mgr.acquire_worktree(AcquireWorktreeRequest {
        project_id: &proj,
        run_id: &run,
        ticket_id: &TicketId::new("TKT-003").unwrap(),
        role: Role::BackEnd,
        attempt_no: 1,
        base_sha: &base_sha,
        write_paths: vec![SafePathPattern::new("server/tasks.mjs").unwrap()],
    });
    assert!(matches!(overlap, Err(HarnessError::StateConflict(_))));

    // Writing inside BE worktree does NOT mutate primary checkout.
    let wt_file = resolve_confined_path(&be_wt.worktree_path, "server/new_file.mjs").unwrap();
    fs::write(&wt_file, b"// isolated edit\n").unwrap();
    assert!(!fixture.path().join("server/new_file.mjs").exists());
    assert_eq!(mgr.head_sha().unwrap(), base_sha);

    // Path traversal & absolute escapes blocked.
    assert!(matches!(
        resolve_confined_path(&be_wt.worktree_path, "../escape.txt"),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        resolve_confined_path(&be_wt.worktree_path, "/etc/passwd"),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Symlink escape check (if OS allows creating symlinks without elevation).
    let link_path = be_wt.worktree_path.join("server").join("escape_link");
    let outside_dir = std::env::temp_dir();
    #[cfg(unix)]
    let link_res = std::os::unix::fs::symlink(&outside_dir, &link_path);
    #[cfg(windows)]
    let link_res = std::os::windows::fs::symlink_dir(&outside_dir, &link_path);
    if link_res.is_ok() {
        let escaped = resolve_confined_path(&be_wt.worktree_path, "server/escape_link/foo");
        assert!(matches!(escaped, Err(HarnessError::PolicyDenied(_))));
    }

    mgr.release_worktree(&be_wt).unwrap();
    mgr.release_worktree(&fe_wt).unwrap();
    let _ = fs::remove_dir_all(&state_dir);
}

#[test]
fn isolation_hardens_docker_args_and_fails_closed_when_unavailable() {
    let tmp = std::env::temp_dir().join("harness-iso-dummy");
    let spec = SandboxSpec {
        worktree_path: tmp.clone(),
        image: "node:24-bookworm-slim".into(),
        program: "node".into(),
        args: vec!["--test".into()],
        network: NetworkPolicy::None,
    };
    let argv = DockerIsolationBackend::build_command_args(&spec).unwrap();
    DockerIsolationBackend::verify_mount_boundary(&argv).unwrap();
    assert!(argv.contains(&"--network=none".to_string()));
    assert!(argv.contains(&"--cap-drop=ALL".to_string()));
    assert!(argv.contains(&"--security-opt=no-new-privileges".to_string()));
    assert!(!argv.iter().any(|a| a.contains("docker.sock")));

    // Fixture sandbox never claims production readiness.
    let fixture_sbx = FixtureSandboxBackend::new_for_tests_only(&tmp);
    assert!(!fixture_sbx.status().is_production_ready());
    assert_eq!(fixture_sbx.status().kind, IsolationKind::TestFixtureOnly);

    // Production probe must either find live Docker/bwrap OR fail closed with IsolationUnavailable.
    let status = IsolationProbe::probe();
    let req_res = IsolationProbe::require_verified_backend();
    if status.is_production_ready() {
        assert!(req_res.is_ok());
    } else {
        assert!(matches!(
            req_res,
            Err(HarnessError::IsolationUnavailable(_))
        ));
    }
}
