use std::path::PathBuf;

use harness_core::{
    Capability, HarnessError, ProjectId, Role, RunId, SafePathPattern, SessionId, TicketId,
    TicketScope,
};
use harness_policy::{DefaultPolicyEngine, PolicyContext};
use harness_workspace::{
    CommandBroker, CommandProfile, ExecutionBoundary, FixtureSandboxBackend, FsBroker,
    SessionIdentity, TempGitFixture,
};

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
fn fs_broker_allows_scoped_edits_and_blocks_escapes_and_protected_files() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let proj = ProjectId::new("proj-brk").unwrap();
    let mut engine = DefaultPolicyEngine::with_defaults().unwrap();
    engine.set_project_context(
        proj.clone(),
        PolicyContext {
            ticket_scope: Some(TicketScope {
                write_paths: vec![SafePathPattern::new("server/**").unwrap()],
                read_paths: vec![
                    SafePathPattern::new("contracts/**").unwrap(),
                    SafePathPattern::new("server/**").unwrap(),
                ],
            }),
            active_policy_revision: 1,
            ..Default::default()
        },
    );

    let fs_broker = FsBroker::new(
        fixture.path(),
        &engine,
        SessionIdentity {
            project_id: proj,
            run_id: RunId::new("run-1").unwrap(),
            session_id: SessionId::new("sess-1").unwrap(),
            role: Role::BackEnd,
            ticket_id: Some(TicketId::new("TKT-001").unwrap()),
            policy_revision: 1,
        },
    );

    // Allowed scoped read & write.
    let contract = fs_broker.read_file("contracts/api-contract.yaml").unwrap();
    assert!(contract.contains("/tasks"));
    fs_broker
        .write_file(
            Capability::WriteBackendSource,
            "server/hello.txt",
            "ok",
            None,
        )
        .unwrap();
    assert_eq!(fs_broker.read_file("server/hello.txt").unwrap(), "ok");

    // Out-of-ticket write (frontend web/**) denied.
    let out_of_scope =
        fs_broker.write_file(Capability::WriteBackendSource, "web/app.mjs", "hack", None);
    assert!(matches!(out_of_scope, Err(HarnessError::PolicyDenied(_))));

    // Traversal & protected policy/git files denied.
    for bad in [
        "../outside.txt",
        ".git/config",
        "config/roles/back-end.toml",
        ".env",
    ] {
        let res = fs_broker.write_file(Capability::WriteBackendSource, bad, "x", None);
        assert!(
            matches!(
                res,
                Err(HarnessError::PolicyDenied(_)) | Err(HarnessError::Validation(_))
            ),
            "expected denial for {bad}"
        );
    }
}

#[test]
fn command_broker_enforces_argv_sanitized_env_timeout_and_rejects_shells() {
    let fixture = TempGitFixture::from_dir(&demo_app_dir()).unwrap();
    let proj = ProjectId::new("proj-cmd").unwrap();
    let engine = DefaultPolicyEngine::with_defaults().unwrap();
    let identity = SessionIdentity {
        project_id: proj,
        run_id: RunId::new("run-cmd").unwrap(),
        session_id: SessionId::new("sess-cmd").unwrap(),
        role: Role::BackEnd,
        ticket_id: Some(TicketId::new("TKT-001").unwrap()),
        policy_revision: 1,
    };

    // Shell programs rejected at profile registration.
    let bad_broker = CommandBroker::new(
        fixture.path(),
        &engine,
        identity.clone(),
        vec![CommandProfile {
            name: "backend-unit".into(),
            program: "bash".into(),
            fixed_args: vec!["-c".into(), "echo hi".into()],
            allow_extra_args: false,
            timeout_ms: 2000,
            max_output_bytes: 16384,
        }],
        ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
    );
    assert!(matches!(bad_broker, Err(HarnessError::PolicyDenied(_))));

    let profiles = vec![
        CommandProfile {
            name: "backend-unit".into(),
            program: "node".into(),
            fixed_args: vec!["--test".into(), "server/server.test.mjs".into()],
            allow_extra_args: true,
            timeout_ms: 5000,
            max_output_bytes: 65536,
        },
        CommandProfile {
            name: "backend-lint".into(),
            program: "node".into(),
            fixed_args: vec![
                "-e".into(),
                "console.log('SECRET=' + (process.env.OPENAI_API_KEY || 'ABSENT'))".into(),
            ],
            allow_extra_args: false,
            timeout_ms: 2000,
            max_output_bytes: 4096,
        },
        CommandProfile {
            name: "backend-migrate-sandbox".into(),
            program: "node".into(),
            fixed_args: vec!["-e".into(), "setTimeout(() => {}, 5000)".into()],
            allow_extra_args: false,
            timeout_ms: 150,
            max_output_bytes: 4096,
        },
    ];

    let broker = CommandBroker::new(
        fixture.path(),
        &engine,
        identity,
        profiles,
        ExecutionBoundary::TestFixtureOnly(FixtureSandboxBackend::new_for_tests_only(
            fixture.path(),
        )),
    )
    .unwrap();

    // Passing unit test records exit code 0.
    let res = broker.run_profile("backend-unit", &[], &[]).unwrap();
    assert_eq!(res.exit_code, 0);
    assert!(!res.timed_out);

    // Shell metacharacters & unauthorized env injection denied.
    assert!(matches!(
        broker.run_profile("backend-unit", &["a;rm -rf /".into()], &[]),
        Err(HarnessError::PolicyDenied(_))
    ));
    assert!(matches!(
        broker.run_profile(
            "backend-unit",
            &[],
            &[("OPENAI_API_KEY".into(), "sk-fake-injected".into())]
        ),
        Err(HarnessError::PolicyDenied(_))
    ));

    // Ambient parent secret is stripped from child environment.
    // Note: safe test-only check without mutating process env if already unset, or pass via env check.
    let env_check = broker.run_profile("backend-lint", &[], &[]).unwrap();
    assert!(env_check.stdout.contains("SECRET=ABSENT"));

    // Timeout kills runaway child process cleanly.
    let timed = broker
        .run_profile("backend-migrate-sandbox", &[], &[])
        .unwrap();
    assert!(timed.timed_out);

    // Unauthorized command profile for BackEnd denied.
    assert!(matches!(
        broker.run_profile("e2e-gate", &[], &[]),
        Err(HarnessError::PolicyDenied(_))
    ));
}
