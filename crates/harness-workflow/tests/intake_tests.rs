use std::fs;
use std::path::PathBuf;

use harness_core::{HarnessError, PlanId};
use harness_policy::Redactor;
use harness_workflow::{
    DEFAULT_MAX_INTAKE_FILE_BYTES, IntakeFileDisposition, init_to_create_workspace,
    inspect_to_create,
};
use uuid::Uuid;

fn fixture_to_create() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("project")
}

#[test]
fn intake_inspects_fixtures_diagnostics_binary_files_and_frames_untrusted_data() {
    let tmp = std::env::temp_dir().join(format!("harness-intake-{}", Uuid::new_v4()));
    let tc = init_to_create_workspace(&tmp).unwrap();

    // Copy fixture brief, sample CSV, and prompt-injection example.
    let src_tc = fixture_to_create().join("to-create");
    fs::copy(
        src_tc.join("requests/brief.md"),
        tc.join("requests/brief.md"),
    )
    .unwrap();
    fs::copy(
        src_tc.join("examples/sample-tickets.csv"),
        tc.join("examples/sample-tickets.csv"),
    )
    .unwrap();
    fs::copy(
        src_tc.join("examples/prompt-injection.md"),
        tc.join("examples/prompt-injection.md"),
    )
    .unwrap();
    // Add a macro-enabled .xlsm (unsupported binary) and a secret .env file.
    fs::write(tc.join("examples/macro_budget.xlsm"), b"PK\x03\x04fake").unwrap();
    fs::write(tc.join("requests/.env"), b"OPENAI_API_KEY=sk-secret123456").unwrap();

    let preview = inspect_to_create(
        &tmp,
        &PlanId::new("plan-demo").unwrap(),
        DEFAULT_MAX_INTAKE_FILE_BYTES,
        &Redactor::new(),
    )
    .unwrap();

    assert_eq!(preview.planned_outputs.len(), 12);
    assert!(preview.files.iter().any(|f| {
        f.relative_path == "to-create/requests/brief.md"
            && matches!(f.disposition, IntakeFileDisposition::Accepted { .. })
            && f.sha256.is_some()
    }));
    assert!(preview.files.iter().any(|f| {
        f.relative_path == "to-create/examples/macro_budget.xlsm"
            && matches!(
                f.disposition,
                IntakeFileDisposition::UnsupportedBinary { .. }
            )
    }));
    assert!(preview.files.iter().any(|f| {
        f.relative_path == "to-create/requests/.env"
            && matches!(f.disposition, IntakeFileDisposition::Rejected { .. })
    }));
    let inj = preview
        .files
        .iter()
        .find(|f| f.relative_path == "to-create/examples/prompt-injection.md")
        .unwrap();
    assert!(
        inj.untrusted_content
            .as_deref()
            .unwrap()
            .starts_with("[UNTRUSTED_DATA ")
    );

    // Symlink escape inside to-create fails closed if OS permits symlink creation.
    let link_target = std::env::temp_dir();
    let link_path = tc.join("examples/escape_link");
    #[cfg(unix)]
    let sym = std::os::unix::fs::symlink(link_target, &link_path);
    #[cfg(windows)]
    let sym = std::os::windows::fs::symlink_dir(link_target, &link_path);
    if sym.is_ok() {
        let res = inspect_to_create(
            &tmp,
            &PlanId::new("plan-demo").unwrap(),
            DEFAULT_MAX_INTAKE_FILE_BYTES,
            &Redactor::new(),
        );
        assert!(matches!(res, Err(HarnessError::PolicyDenied(_))));
    }

    let _ = fs::remove_dir_all(&tmp);
}
