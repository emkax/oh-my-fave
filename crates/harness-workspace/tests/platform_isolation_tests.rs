use std::path::Path;

use harness_core::HarnessError;
use harness_workspace::{IsolationKind, MacOsSeatbeltBackend, WindowsNativeHardenedBackend};

#[test]
fn macos_seatbelt_generates_default_deny_profile_and_blocks_sbpl_injection() {
    let wt = Path::new("/tmp/ohmyfave-wt-1");
    let profile = MacOsSeatbeltBackend::generate_seatbelt_profile(wt, false)
        .expect("valid worktree renders SBPL");
    assert!(profile.contains("(deny default)"));
    assert!(profile.contains("(deny network*)"));
    assert!(profile.contains(r"/\.ssh"));
    assert!(profile.contains(r"/\.aws"));
    assert!(profile.contains("(subpath \"/tmp/ohmyfave-wt-1\")"));

    for bad in [
        "/tmp/bad\") (allow default)",
        "/tmp/bad\n(allow network*)",
        "/tmp/bad(parens)",
    ] {
        let err = MacOsSeatbeltBackend::generate_seatbelt_profile(Path::new(bad), false)
            .expect_err("SBPL injection must fail closed");
        assert!(matches!(err, HarnessError::PolicyDenied(_)));
    }
}

#[test]
fn windows_hardened_backend_rejects_unc_home_secrets_and_never_claims_verified() {
    let wt = Path::new(r"C:\work\wt-1");
    let status = WindowsNativeHardenedBackend::status();
    assert_eq!(status.kind, IsolationKind::WindowsNativeHardened);
    assert!(!status.verified);
    assert!(
        !status.is_production_ready(),
        "WindowsNativeHardened must never silently pass require_verified_backend"
    );

    let ok = WindowsNativeHardenedBackend::prepare_command(
        wt,
        "cargo",
        &["test".into()],
        &[("RUST_BACKTRACE".into(), "1".into())],
    )
    .expect("clean cargo command allowed under unverified advisory wrapper");
    assert!(!ok.status.is_production_ready());

    // UNC / extended-length / secret path rejection
    for bad_arg in [
        r"\\server\share\loot",
        r"\\?\C:\Windows\System32",
        r"C:\Users\me\.ssh\id_rsa",
        r"..\outside",
    ] {
        let err = WindowsNativeHardenedBackend::prepare_command(wt, "git", &[bad_arg.into()], &[])
            .expect_err("unsafe path must be denied");
        assert!(matches!(err, HarnessError::PolicyDenied(_)));
    }

    // Secret env vars rejected
    for secret_key in ["GITHUB_TOKEN", "ANTHROPIC_API_KEY", "AWS_SECRET_ACCESS_KEY"] {
        let err = WindowsNativeHardenedBackend::prepare_command(
            wt,
            "cargo",
            &["test".into()],
            &[(secret_key.into(), "leak".into())],
        )
        .expect_err("secret env var must be stripped/rejected");
        assert!(matches!(err, HarnessError::PolicyDenied(_)));
    }
}
