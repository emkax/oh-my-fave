use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ohmyfave-login-cli-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ohmyfave_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ohmyfave")
}

#[test]
fn cli_multi_provider_login_add_test_doctor_and_logout_lifecycle() {
    let tmp = TempDir::new();
    let agent_dir = tmp.0.join("agent");
    let state_dir = tmp.0.join("state");
    let agent_s = agent_dir.to_string_lossy().into_owned();
    let state_s = state_dir.to_string_lossy().into_owned();

    // 1. providers list includes opencode, commandcode, google (gemini), openai, anthropic, github-copilot, openai-codex
    let list_out = Command::new(ohmyfave_bin())
        .args(["--json", "providers", "list", "--agent-dir", &agent_s])
        .output()
        .unwrap();
    assert!(
        list_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let providers: Vec<Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert!(
        providers.len() >= 25,
        "expected 25+ providers, got {}",
        providers.len()
    );
    let ids: Vec<&str> = providers
        .iter()
        .map(|p| p["provider"].as_str().unwrap())
        .collect();
    for want in [
        "anthropic",
        "openai",
        "openai-codex",
        "google",
        "opencode",
        "commandcode",
        "github-copilot",
        "openrouter",
        "groq",
        "deepseek",
        "mistral",
        "ollama",
    ] {
        assert!(ids.contains(&want), "missing provider {want}");
    }

    // 2. login opencode --public
    let oc_out = Command::new(ohmyfave_bin())
        .args([
            "--json",
            "login",
            "opencode",
            "--public",
            "--agent-dir",
            &agent_s,
        ])
        .output()
        .unwrap();
    assert!(
        oc_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&oc_out.stderr)
    );
    let oc_json: Value = serde_json::from_slice(&oc_out.stdout).unwrap();
    assert_eq!(oc_json["provider"], "opencode");
    assert_eq!(oc_json["method"], "public");

    // 3. login commandcode via alias `cmd` using --api-key-stdin (never echoes raw key)
    let raw_key = "cmd_super_secret_token_9988776655";
    let mut child = Command::new(ohmyfave_bin())
        .args([
            "--json",
            "login",
            "cmd",
            "--api-key-stdin",
            "--agent-dir",
            &agent_s,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(raw_key.as_bytes())
        .unwrap();
    let cmd_out = child.wait_with_output().unwrap();
    assert!(
        cmd_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&cmd_out.stderr)
    );
    let cmd_stdout = String::from_utf8_lossy(&cmd_out.stdout);
    assert!(
        !cmd_stdout.contains(raw_key),
        "raw secret must never appear in stdout"
    );
    let cmd_json: Value = serde_json::from_str(&cmd_stdout).unwrap();
    assert_eq!(cmd_json["provider"], "commandcode");

    // 4. doctor picks up connected providers via OHMYFAVE_AGENT_DIR without exposing secrets
    let doc_out = Command::new(ohmyfave_bin())
        .env("OHMYFAVE_AGENT_DIR", &agent_s)
        .args(["--json", "--state-dir", &state_s, "doctor"])
        .output()
        .unwrap();
    assert!(doc_out.status.success());
    let doc_stdout = String::from_utf8_lossy(&doc_out.stdout);
    assert!(!doc_stdout.contains(raw_key));
    let doc_json: Value = serde_json::from_str(&doc_stdout).unwrap();
    let connected: Vec<&str> = doc_json["providers_connected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(connected.contains(&"opencode"));
    assert!(connected.contains(&"commandcode"));
    assert_eq!(doc_json["credentials_present"]["llm_api_key"], true);

    // 5. providers add custom gateway + loopback /models test
    let rt = tokio::runtime::Runtime::new().unwrap();
    let base_url = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = json!({"data": [{"id": "gw-model-1"}]}).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/v1")
    });

    let add_out = Command::new(ohmyfave_bin())
        .args([
            "--json",
            "providers",
            "add",
            "local-gw",
            "--base-url",
            &base_url,
            "--model",
            "gw-model-1",
            "--agent-dir",
            &agent_s,
        ])
        .output()
        .unwrap();
    assert!(
        add_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    let test_out = Command::new(ohmyfave_bin())
        .args([
            "--json",
            "providers",
            "test",
            "local-gw",
            "--agent-dir",
            &agent_s,
        ])
        .output()
        .unwrap();
    assert!(
        test_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&test_out.stderr)
    );
    let test_json: Value = serde_json::from_slice(&test_out.stdout).unwrap();
    assert_eq!(test_json["results"][0]["ok"], true);
    assert_eq!(test_json["results"][0]["modelCount"], 1);

    // 6. logout commandcode
    let lo_out = Command::new(ohmyfave_bin())
        .args(["--json", "logout", "cmd", "--agent-dir", &agent_s])
        .output()
        .unwrap();
    assert!(lo_out.status.success());
    let lo_json: Value = serde_json::from_slice(&lo_out.stdout).unwrap();
    assert_eq!(lo_json["provider"], "commandcode");
    assert_eq!(lo_json["removed"], true);
}
