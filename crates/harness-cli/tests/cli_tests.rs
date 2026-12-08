use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;
use uuid::Uuid;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn harness_bin() -> &'static str {
    env!("CARGO_BIN_EXE_harness")
}

#[test]
fn cli_exposes_doctor_roles_mcp_skills_and_plan_approval_lifecycle() {
    let root = repo_root();
    let skills_dir = root.join("skills");

    // 1. Doctor --json
    let doc_out = Command::new(harness_bin())
        .args([
            "--json",
            "doctor",
            "--skills-dir",
            &skills_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(
        doc_out.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_json: Value = serde_json::from_slice(&doc_out.stdout).unwrap();
    assert_eq!(doc_json["roles_loaded"], 8);
    assert_eq!(doc_json["skills_loaded"], 11);
    assert_eq!(doc_json["pi"]["pinned"], "0.85.1");

    // 2. Roles, MCP, Skills inspection
    let roles_out = Command::new(harness_bin())
        .args(["--json", "roles", "list"])
        .output()
        .unwrap();
    assert!(roles_out.status.success());
    let roles_json: Value = serde_json::from_slice(&roles_out.stdout).unwrap();
    assert_eq!(roles_json.as_array().unwrap().len(), 8);

    let mcp_out = Command::new(harness_bin())
        .args(["--json", "mcp", "list", "--role", "back-end"])
        .output()
        .unwrap();
    assert!(mcp_out.status.success());
    let mcp_json: Value = serde_json::from_slice(&mcp_out.stdout).unwrap();
    assert!(!mcp_json["tools"].as_array().unwrap().is_empty());

    let sk_out = Command::new(harness_bin())
        .args([
            "--json",
            "skills",
            "list",
            "--skills-dir",
            &skills_dir.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(sk_out.status.success());

    // 3. Temp workspace flow: init -> plan -> deny self-approve -> approve -> github dry-run -> run -> cancel -> report
    let tmp = std::env::temp_dir().join(format!("harness-cli-test-{}", Uuid::new_v4()));
    let state_dir = tmp.join(".harness-state");
    let ws_dir = tmp.join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let state_s = state_dir.to_string_lossy().into_owned();
    let ws_s = ws_dir.to_string_lossy().into_owned();

    let init_out = Command::new(harness_bin())
        .args(["--json", "--state-dir", &state_s, "init", "--dir", &ws_s])
        .output()
        .unwrap();
    assert!(init_out.status.success());

    let plan_out = Command::new(harness_bin())
        .args([
            "--json",
            "--state-dir",
            &state_s,
            "plan",
            "--dir",
            &ws_s,
            "--plan-id",
            "plan-cli",
            "--offline-mock",
        ])
        .output()
        .unwrap();
    assert!(
        plan_out.status.success(),
        "plan failed: {}",
        String::from_utf8_lossy(&plan_out.stderr)
    );
    let plan_json: Value = serde_json::from_slice(&plan_out.stdout).unwrap();
    let digest = plan_json["digest"].as_str().unwrap().to_string();
    assert_eq!(plan_json["status"], "draft");

    // Non-interactive approval WITHOUT --confirm-operator MUST fail with exit code 3.
    let unapproved_out = Command::new(harness_bin())
        .args([
            "--json",
            "--state-dir",
            &state_s,
            "plan",
            "approve",
            "plan-cli",
            "--revision",
            "1",
            "--digest",
            &digest,
        ])
        .output()
        .unwrap();
    assert_eq!(unapproved_out.status.code(), Some(3));

    // With explicit --confirm-operator it succeeds cleanly.
    let approved_out = Command::new(harness_bin())
        .args([
            "--json",
            "--state-dir",
            &state_s,
            "plan",
            "approve",
            "plan-cli",
            "--revision",
            "1",
            "--digest",
            &digest,
            "--confirm-operator",
        ])
        .output()
        .unwrap();
    assert!(approved_out.status.success());

    // Dry-run GitHub sync shows previews with 0 mutations.
    let gh_out = Command::new(harness_bin())
        .args([
            "--json",
            "--state-dir",
            &state_s,
            "github",
            "sync",
            "plan-cli",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(gh_out.status.success());
    let gh_json: Value = serde_json::from_slice(&gh_out.stdout).unwrap();
    assert_eq!(gh_json["dry_run"], true);

    // Non-TTY --interactive must fail with exit code 2 cleanly.
    let tty_err = Command::new(harness_bin())
        .args(["--json", "--state-dir", &state_s, "run", "--interactive"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(tty_err.status.code(), Some(2));

    // Standalone role run + cancel + report.
    let run_out = Command::new(harness_bin())
        .args([
            "--json",
            "--state-dir",
            &state_s,
            "run",
            "--role",
            "back-end",
            "--plan",
            "plan-cli",
            "--offline-demo",
            "--dir",
            &ws_s,
        ])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let run_json: Value = serde_json::from_slice(&run_out.stdout).unwrap();
    let run_id = run_json["run_id"].as_str().unwrap().to_string();

    let cancel_out = Command::new(harness_bin())
        .args(["--json", "--state-dir", &state_s, "runs", "cancel", &run_id])
        .output()
        .unwrap();
    assert!(cancel_out.status.success());
    let cancel_json: Value = serde_json::from_slice(&cancel_out.stdout).unwrap();
    assert_eq!(cancel_json["status"], "canceled");

    let rep_out = Command::new(harness_bin())
        .args(["--state-dir", &state_s, "report", &run_id, "--format", "md"])
        .output()
        .unwrap();
    assert!(rep_out.status.success());
    assert!(String::from_utf8_lossy(&rep_out.stdout).contains("unknown"));

    let _ = std::fs::remove_dir_all(&tmp);
}
