use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ohmyfave-struct-cli-{}", Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ohmyfave_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ohmyfave")
}

#[test]
fn structure_map_audit_strict_and_scaffold_lifecycle() {
    let tmp = TempDir::new();
    let root = &tmp.0;
    let root_s = root.to_string_lossy().into_owned();

    fs::create_dir_all(root.join("server")).unwrap();
    fs::create_dir_all(root.join("web")).unwrap();
    fs::write(root.join("README.md"), "# Demo\nSample project.\n").unwrap();
    fs::write(root.join("server/app.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("web/index.ts"), "export {};\n").unwrap();

    // 1. Strict audit fails while server/ and web/ lack .md guides (exit 2).
    let fail_out = Command::new(ohmyfave_bin())
        .args(["--json", "structure", "audit", "--dir", &root_s, "--strict"])
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(2));

    // 2. Dry-run scaffold previews 2 files without touching disk.
    let dry_out = Command::new(ohmyfave_bin())
        .args(["--json", "structure", "scaffold", "--dir", &root_s])
        .output()
        .unwrap();
    assert!(dry_out.status.success());
    let dry_json: Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["planned_files"].as_array().unwrap().len(), 2);
    assert!(!root.join("server/README.md").exists());

    // 3. Apply scaffold writes both README.md files without overwriting root README.md.
    let apply_out = Command::new(ohmyfave_bin())
        .args([
            "--json",
            "structure",
            "scaffold",
            "--dir",
            &root_s,
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(apply_out.status.success());
    assert!(root.join("server/README.md").is_file());
    assert!(root.join("web/README.md").is_file());
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "# Demo\nSample project.\n"
    );

    // 4. Strict audit now passes with 100% coverage!
    let pass_out = Command::new(ohmyfave_bin())
        .args(["--json", "structure", "audit", "--dir", &root_s, "--strict"])
        .output()
        .unwrap();
    assert!(
        pass_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&pass_out.stderr)
    );
    let pass_json: Value = serde_json::from_slice(&pass_out.stdout).unwrap();
    assert_eq!(pass_json["passed"], true);
    assert_eq!(pass_json["coverage_pct"], 100.0);

    // 5. Map outputs compact tree with token metrics.
    let map_out = Command::new(ohmyfave_bin())
        .args(["--json", "structure", "map", "--dir", &root_s])
        .output()
        .unwrap();
    assert!(map_out.status.success());
    let map_json: Value = serde_json::from_slice(&map_out.stdout).unwrap();
    assert!(
        map_json["map"]
            .as_str()
            .unwrap()
            .contains("server/ [README.md]")
    );
}
