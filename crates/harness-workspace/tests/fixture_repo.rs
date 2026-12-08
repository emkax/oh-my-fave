use std::path::PathBuf;
use std::process::Command;

use harness_workspace::TempGitFixture;

#[test]
fn demo_app_git_fixture_initializes_and_runs_offline_node_tests() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_src = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("demo-app");

    let fixture = TempGitFixture::from_dir(&fixture_src).expect("init git fixture");
    assert_eq!(fixture.initial_sha().as_str().len(), 40);

    // Passing offline Node test suite.
    let pass_out = Command::new("node")
        .args([
            "--test",
            "server/server.test.mjs",
            "web/app.test.mjs",
            "tests/e2e.test.mjs",
        ])
        .current_dir(fixture.path())
        .output()
        .expect("run node --test");
    assert!(
        pass_out.status.success(),
        "demo-app node --test failed:\n{}\n{}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr)
    );

    // Injectable defect mode must fail deterministically for QA gate tests.
    let fail_out = Command::new("node")
        .args(["--test", "tests/e2e.test.mjs"])
        .env("DEMO_INJECT_DEFECT", "1")
        .current_dir(fixture.path())
        .output()
        .expect("run node --test with defect");
    assert!(
        !fail_out.status.success(),
        "expected injected defect to fail e2e test"
    );
}
