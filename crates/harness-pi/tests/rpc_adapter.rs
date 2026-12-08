use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use harness_pi::{PINNED_PI_VERSION, PiLaunchConfig, PiRpcClient, PiStreamEvent};
use serde_json::json;
use uuid::Uuid;

fn fake_pi_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fake_pi")
}

fn temp_dirs(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("harness-rpc-{label}-{}", Uuid::new_v4()));
    let agent_dir = root.join("agent");
    let session_dir = root.join("sessions");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();
    (root, agent_dir, session_dir)
}

fn fake_config(
    label: &str,
    scenario: &str,
    root: &Path,
    agent: &Path,
    sess: &Path,
) -> PiLaunchConfig {
    let _ = label;
    PiLaunchConfig {
        program: fake_pi_bin().to_string(),
        base_args: vec![],
        cwd: root.to_path_buf(),
        agent_dir: agent.to_path_buf(),
        session_dir: sess.to_path_buf(),
        extra_env: vec![("FAKE_PI_SCENARIO".into(), scenario.into())],
        expected_version: None,
        version_check_program: None,
        request_timeout: Duration::from_secs(5),
        max_line_bytes: 1024 * 1024,
    }
}

#[tokio::test]
async fn rpc_client_handles_out_of_order_retry_unicode_malformed_crash_and_timeout() {
    // 1. Out-of-order correlation
    let (root, agent, sess) = temp_dirs("ooo");
    let client = PiRpcClient::spawn(&fake_config("ooo", "out_of_order", &root, &agent, &sess))
        .await
        .unwrap();
    let (s_res, c_res) = tokio::join!(client.get_state(), client.get_commands());
    assert!(s_res.is_ok());
    assert!(c_res.is_ok());
    client.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);

    // 2. Retry then agent_settled (willRetry: true must NOT complete early)
    let (root, agent, sess) = temp_dirs("retry");
    let client = PiRpcClient::spawn(&fake_config(
        "retry",
        "retry_then_settle",
        &root,
        &agent,
        &sess,
    ))
    .await
    .unwrap();
    let out = client
        .prompt_and_settle("Run retry", Duration::from_secs(5))
        .await
        .unwrap();
    assert!(out.retried);
    assert_eq!(
        out.assistant_text.as_deref(),
        Some("Completed mock prompt: Run retry")
    );
    client.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);

    // 3. Unicode U+2028 / U+2029 inside JSON string stays intact
    let (root, agent, sess) = temp_dirs("unicode");
    let client = PiRpcClient::spawn(&fake_config(
        "unicode",
        "unicode_separators",
        &root,
        &agent,
        &sess,
    ))
    .await
    .unwrap();
    let out = client
        .prompt_and_settle("sep", Duration::from_secs(5))
        .await
        .unwrap();
    let text = out.assistant_text.unwrap();
    assert!(text.contains('\u{2028}'));
    assert!(text.contains('\u{2029}'));
    client.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);

    // 4. Malformed line & invalid UTF-8 tolerated without dropping valid stream
    let (root, agent, sess) = temp_dirs("malformed");
    let client = PiRpcClient::spawn(&fake_config(
        "malformed",
        "malformed_line",
        &root,
        &agent,
        &sess,
    ))
    .await
    .unwrap();
    let mut rx = client.subscribe();
    let out = client
        .prompt_and_settle("recover", Duration::from_secs(5))
        .await
        .unwrap();
    assert!(out.assistant_text.is_some());
    let mut saw_malformed = 0;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, PiStreamEvent::MalformedLine { .. }) {
            saw_malformed += 1;
        }
    }
    assert!(saw_malformed >= 2);
    client.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);

    // 5. Crash before agent_settled surfaces explicit error
    let (root, agent, sess) = temp_dirs("crash");
    let client = PiRpcClient::spawn(&fake_config("crash", "crash", &root, &agent, &sess))
        .await
        .unwrap();
    let err = client
        .prompt_and_settle("boom", Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exited before agent_settled"));
    client.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);

    // 6. Timeout aborts and shuts down cleanly without leaking child
    let (root, agent, sess) = temp_dirs("timeout");
    let client = PiRpcClient::spawn(&fake_config("timeout", "delayed", &root, &agent, &sess))
        .await
        .unwrap();
    let err = client
        .prompt_and_settle("slow", Duration::from_millis(80))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    client.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn real_pi_0_85_1_handshake_and_clean_shutdown() {
    // Resolve installed real Pi binary cleanly across Windows (`pi.cmd` / `node cli.js`) and POSIX (`pi`).
    let cli_js_windows = std::env::var_os("APPDATA").map(|app| {
        PathBuf::from(app)
            .join("npm")
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-coding-agent")
            .join("dist")
            .join("bundle")
            .join("cli.js")
    });

    let (program, pre_args, version_prog) = if let Some(cli_js) =
        cli_js_windows.filter(|p| p.exists())
    {
        (
            "node".to_string(),
            vec![cli_js.to_string_lossy().into_owned()],
            Some("pi.cmd".to_string()),
        )
    } else if Command::new("pi").arg("--version").output().is_ok() {
        ("pi".to_string(), vec![], Some("pi".to_string()))
    } else {
        // Gracefully skip ONLY when Pi is absent in CI; locally Pi 0.85.1 is installed and tested.
        eprintln!("SKIPPING real_pi_0_85_1_handshake_and_clean_shutdown: pi binary not installed");
        return;
    };

    let (root, agent, sess) = temp_dirs("real-pi");
    let mut cfg = PiLaunchConfig::isolated_real_pi(program, pre_args, root.clone(), agent, sess);
    cfg.expected_version = Some(PINNED_PI_VERSION.to_string());
    cfg.version_check_program = version_prog;

    let client = PiRpcClient::spawn(&cfg)
        .await
        .expect("spawn real Pi 0.85.1");
    let state = client.get_state().await.expect("get_state on real Pi");
    assert!(state.get("sessionId").is_some());
    assert_eq!(state.get("isStreaming"), Some(&json!(false)));

    let cmds = client
        .get_commands()
        .await
        .expect("get_commands on real Pi");
    assert!(cmds.get("commands").and_then(|v| v.as_array()).is_some());

    let code = client.shutdown().await.expect("clean shutdown");
    assert_eq!(code, Some(0));
    let _ = std::fs::remove_dir_all(&root);
}
