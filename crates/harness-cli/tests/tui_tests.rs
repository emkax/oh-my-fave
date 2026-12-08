use std::fs;
use std::path::PathBuf;
use std::process::Command;

use harness_cli::tui::{TuiState, TuiTab, render_snapshot_lines};
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ohmyfave-tui-test-{}", Uuid::new_v4()));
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
fn ohmyfave_version_and_smoke_render_work() {
    let tmp = TempDir::new();
    let bin = env!("CARGO_BIN_EXE_ohmyfave");

    let ver = Command::new(bin)
        .arg("--json")
        .arg("version")
        .output()
        .expect("run ohmyfave version");
    assert!(ver.status.success());
    let ver_json: serde_json::Value = serde_json::from_slice(&ver.stdout).unwrap();
    assert_eq!(ver_json["name"], "OhMyFAVE");
    assert_eq!(ver_json["pinned_pi_version"], "0.85.1");

    let smoke = Command::new(bin)
        .arg("--state-dir")
        .arg(tmp.0.join("state"))
        .arg("tui")
        .arg("--smoke-render")
        .arg("--role")
        .arg("back-end")
        .arg("--dir")
        .arg(&tmp.0)
        .output()
        .expect("run ohmyfave tui --smoke-render");
    assert!(
        smoke.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&smoke.stderr)
    );
    let out = String::from_utf8_lossy(&smoke.stdout);
    assert!(out.contains("OhMyFAVE"));
    assert!(out.contains("1 Agent Launcher"));
    assert!(out.contains("2 Live DAG & Tickets"));
    assert!(out.contains("3 Approvals & QA"));
    assert!(out.contains("4 Doctor & Audit"));
    assert!(out.contains("Doctor & Fail-Closed Audit"));
}

#[test]
fn ohmyfave_non_tty_tui_without_smoke_fails_gracefully() {
    let tmp = TempDir::new();
    let bin = env!("CARGO_BIN_EXE_ohmyfave");

    let out = Command::new(bin)
        .arg("--state-dir")
        .arg(tmp.0.join("state"))
        .arg("tui")
        .output()
        .expect("run ohmyfave tui non-tty");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("requires a TTY"));
}

#[test]
fn test_backend_smoke_snapshots_cover_all_tabs() {
    let tmp = TempDir::new();
    let mut state = TuiState::load("proj-tui", &tmp.0, &tmp.0.join("state"), None).unwrap();
    for tab in TuiTab::ALL {
        state.active_tab = tab;
        let lines = render_snapshot_lines(&state, 100, 24).unwrap();
        assert!(lines.iter().any(|l| l.contains("OhMyFAVE")));
    }
}

#[test]
fn ohmyfave_roles_validate_and_skills_scaffold_work() {
    let tmp = TempDir::new();
    let bin = env!("CARGO_BIN_EXE_ohmyfave");

    let role_file = tmp.0.join("custom-be.toml");
    fs::write(
        &role_file,
        r#"
schema_version = 1
name = "be-narrow"
inherits_from = "back-end"
description = "Narrow BE role"
allowed_capabilities = ["read_project_source", "write_backend_source"]
allowed_tools = ["read_file", "write_file"]
allowed_write_globs = ["server/routes/**"]

[[policy_tests]]
name = "allow-be"
required_capability = "write_backend_source"
write_path = "server/routes/v1.rs"
expected_allow = true

[[policy_tests]]
name = "deny-fe"
required_capability = "write_frontend_source"
write_path = "frontend/a.tsx"
expected_allow = false
"#,
    )
    .unwrap();

    let val_out = Command::new(bin)
        .args(["--json", "roles", "validate", &role_file.to_string_lossy()])
        .output()
        .unwrap();
    assert!(
        val_out.status.success(),
        "roles validate failed: {}",
        String::from_utf8_lossy(&val_out.stderr)
    );

    let skills_out_dir = tmp.0.join("skills");
    let sk_out = Command::new(bin)
        .args([
            "--json",
            "skills",
            "scaffold",
            "custom-api-check",
            "--role",
            "back-end",
            "--out",
            &skills_out_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(
        sk_out.status.success(),
        "skills scaffold failed: {}",
        String::from_utf8_lossy(&sk_out.stderr)
    );
    assert!(skills_out_dir.join("custom-api-check/SKILL.md").is_file());
    assert!(
        skills_out_dir
            .join("custom-api-check/skill-manifest.toml")
            .is_file()
    );

    let tpl_list = Command::new(bin)
        .args(["--json", "templates", "list"])
        .output()
        .unwrap();
    assert!(tpl_list.status.success());
    let tpl_arr: serde_json::Value = serde_json::from_slice(&tpl_list.stdout).unwrap();
    assert_eq!(tpl_arr.as_array().unwrap().len(), 3);

    let tpl_inst = Command::new(bin)
        .args([
            "--json",
            "--state-dir",
            &tmp.0.join("state").to_string_lossy(),
            "templates",
            "instantiate",
            "feature",
            "--title",
            "Auth Refresh",
            "--plan-id",
            "plan-tpl-cli",
            "--dir",
            &tmp.0.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(
        tpl_inst.status.success(),
        "templates instantiate failed: {}",
        String::from_utf8_lossy(&tpl_inst.stderr)
    );
}
