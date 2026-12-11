use std::fs;
use std::path::Path;
use std::process::Command;

use harness_cli::tui::{TuiState, TuiTab, render_snapshot_lines};
use harness_cli::workflow_bridge::WorkspaceFsBackend;
use harness_core::{HarnessError, ProjectId, Role, RunId, SessionId};
use harness_mcp::McpBackend;
use harness_workspace::SessionIdentity;
use serde_json::{Value, json};
use uuid::Uuid;

fn init_git_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("server")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"ux-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(dir.join("server/app.rs"), "pub fn ping() -> u8 { 1 }\n").unwrap();

    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.email", "test@example.invalid"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name", "UX Fixture"])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "."])
        .status()
        .unwrap();
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["commit", "-q", "-m", "init"])
        .status()
        .unwrap();
}

#[test]
fn cli_workflows_parity_and_disabled_mode_rollback() {
    let base = std::env::temp_dir().join(format!("ohmyfave-wf-cli-{}", Uuid::new_v4().simple()));
    let ws = base.join("ws");
    let state = base.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);
    let bin = env!("CARGO_BIN_EXE_ohmyfave");

    // 1. `ohmyfave --json workflows list` returns all 15 bundled workflows.
    let list = Command::new(bin)
        .args(["--json", "workflows", "list"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let list_json: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(list_json["count"], 15);
    assert_eq!(list_json["workflows_mode"], "enabled");

    // 2. `ohmyfave --json workflows inspect ship` resolves alias -> release.
    let inspect = Command::new(bin)
        .args(["--json", "workflows", "inspect", "ship"])
        .output()
        .unwrap();
    assert!(inspect.status.success());
    let insp_json: Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(insp_json["definition"]["id"], "release");

    // 3. `ohmyfave workflows run /plan ...` pauses WaitingApproval, then `approve` succeeds.
    let run_out = Command::new(bin)
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .arg("--project")
        .arg("proj-ux")
        .args([
            "workflows",
            "run",
            "/plan",
            "--role",
            "project-manager",
            "--dir",
        ])
        .arg(&ws)
        .args(["--", "Add operator health page"])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let run_json: Value = serde_json::from_slice(&run_out.stdout).unwrap();
    assert_eq!(run_json["state"], "waiting_approval");
    let wf_run_id = run_json["run_id"].as_str().unwrap().to_string();

    let status_out = Command::new(bin)
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .arg("--project")
        .arg("proj-ux")
        .args(["workflows", "status", &wf_run_id, "--dir"])
        .arg(&ws)
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json["run"]["run_id"], wf_run_id);

    let approve_out = Command::new(bin)
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .arg("--project")
        .arg("proj-ux")
        .args([
            "workflows",
            "approve",
            &wf_run_id,
            "--role",
            "project-manager",
            "--dir",
        ])
        .arg(&ws)
        .output()
        .unwrap();
    assert!(approve_out.status.success());
    let approved_json: Value = serde_json::from_slice(&approve_out.stdout).unwrap();
    assert_eq!(approved_json["state"], "succeeded");

    // 4. `/review` + cancel lifecycle on a waiting run via /plan
    let run2 = Command::new(bin)
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .arg("--project")
        .arg("proj-ux")
        .args(["workflows", "run", "plan", "--dir"])
        .arg(&ws)
        .args(["--", "Second plan to cancel"])
        .output()
        .unwrap();
    assert!(run2.status.success());
    let run2_json: Value = serde_json::from_slice(&run2.stdout).unwrap();
    let run2_id = run2_json["run_id"].as_str().unwrap();

    let cancel_out = Command::new(bin)
        .arg("--json")
        .arg("--state-dir")
        .arg(&state)
        .arg("--project")
        .arg("proj-ux")
        .args(["workflows", "cancel", run2_id, "--dir"])
        .arg(&ws)
        .output()
        .unwrap();
    assert!(cancel_out.status.success());
    let cancel_json: Value = serde_json::from_slice(&cancel_out.stdout).unwrap();
    assert_eq!(cancel_json["state"], "cancelled");

    // 5. `--workflows-mode disabled` opts out cleanly while keeping doctor working.
    let doc_dis = Command::new(bin)
        .args(["--json", "--workflows-mode", "disabled", "doctor"])
        .output()
        .unwrap();
    assert!(doc_dis.status.success());
    let doc_json: Value = serde_json::from_slice(&doc_dis.stdout).unwrap();
    assert_eq!(doc_json["workflows_mode"], "disabled");
    assert_eq!(doc_json["workflow_count"], 0);

    let list_dis = Command::new(bin)
        .args(["--workflows-mode", "disabled", "workflows", "list"])
        .output()
        .unwrap();
    assert!(!list_dis.status.success());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn tui_renders_workflow_catalog_timeline_palette_and_enforces_workspace_fs_backend() {
    let base = std::env::temp_dir().join(format!("ohmyfave-wf-tui-{}", Uuid::new_v4().simple()));
    let ws = base.join("ws");
    let state_dir = base.join("state");
    fs::create_dir_all(&ws).unwrap();
    init_git_fixture(&ws);

    // 1. Test WorkspaceFsBackend confinement & RBAC
    let testing_backend = WorkspaceFsBackend::new(
        &ws,
        SessionIdentity {
            project_id: ProjectId::new("proj-fs").unwrap(),
            run_id: RunId::new("run-fs-1").unwrap(),
            session_id: SessionId::new("sess-fs-1").unwrap(),
            role: Role::Testing,
            ticket_id: None,
            policy_revision: 0,
        },
    )
    .unwrap();

    let read_ok = testing_backend
        .call_tool(
            "local-workspace",
            "read_file",
            &json!({ "path": "Cargo.toml" }),
        )
        .unwrap();
    assert!(read_ok["content"].as_str().unwrap().contains("ux-fixture"));

    let traversal = testing_backend.call_tool(
        "local-workspace",
        "read_file",
        &json!({ "path": "../outside.txt" }),
    );
    assert!(traversal.is_err());

    let testing_write = testing_backend.call_tool(
        "local-workspace",
        "write_file",
        &json!({ "path": "server/app.rs", "content": "hacked" }),
    );
    assert!(matches!(testing_write, Err(HarnessError::PolicyDenied(_))));

    let unknown_tool =
        testing_backend.call_tool("local-workspace", "exec_shell", &json!({ "cmd": "whoami" }));
    assert!(matches!(unknown_tool, Err(HarnessError::PolicyDenied(_))));

    // 2. Test TUI Launcher workflow catalog, slash dispatch, timeline & responsive sizes
    let mut state =
        TuiState::load_with_options("proj-tui-wf", &ws, &state_dir, Some(Role::GodMode), true)
            .unwrap();

    let wide_launcher = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(wide_launcher.contains("Engineering Workflows"));
    assert!(wide_launcher.contains("/plan"));
    assert!(wide_launcher.contains("/onboard"));

    // Filter & dispatch /onboard via slash palette
    state.read_model.slash_palette_open = true;
    state.read_model.slash_filter = "onboard".into();
    let pal = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(pal.contains("/onboard"));
    state.read_model.slash_palette_open = false;
    state.read_model.slash_filter.clear();
    assert!(!state.execute_slash_input("/onboard").unwrap());
    assert!(!state.workflow_runs.is_empty());

    // Live workflow timeline shows up in DagTickets
    state.active_tab = TuiTab::DagTickets;
    let dag_view = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(dag_view.contains("Native Workflow Runs (1)"));
    assert!(dag_view.contains("/onboard"));

    // Disabled rollback mode renders cleanly without advertising workflows as active
    let disabled_state =
        TuiState::load_with_options("proj-tui-wf", &ws, &state_dir, Some(Role::GodMode), false)
            .unwrap();
    let dis_view = render_snapshot_lines(&disabled_state, 120, 35)
        .unwrap()
        .join("\n");
    assert!(dis_view.contains("workflows disabled"));

    for (w, h) in [(120, 35), (80, 24), (60, 20)] {
        for tab in TuiTab::ALL {
            state.active_tab = tab;
            let lines = render_snapshot_lines(&state, w, h).unwrap();
            assert_eq!(lines.len(), h as usize);
            assert!(lines.iter().any(|l| l.contains("OhMyFAVE")));
        }
    }

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn docs_workflows_catalog_matches_generated_reference() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let doc = fs::read_to_string(root.join("docs").join("workflows").join("catalog.md"))
        .unwrap()
        .replace("\r\n", "\n");
    let expected = harness_workflow::WorkflowCatalog::load_embedded_defaults()
        .unwrap()
        .render_markdown_reference();
    assert_eq!(doc.trim_end(), expected.trim_end());
}
