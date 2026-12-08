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
