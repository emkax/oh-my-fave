//! Integration tests for multi-provider authentication, OAuth flows,
//! custom headers (Command Code, OpenCode Zen, GitHub Copilot, OpenAI Codex),
//! live `/models` connection testing, and runtime secret redaction.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use harness_agent::auth::{
    AuthEntry, AuthStore, DeviceFlowConfig, PkceChallenge, PkceFlowConfig, bind_callback_listener,
    build_pkce_authorize_url, exchange_github_copilot_token, exchange_pkce_code, poll_device_flow,
    refresh_oauth_token, start_device_flow, test_provider_connection, wait_for_pkce_callback,
};
use harness_agent::model::{Api, AuthHeaderStyle, CustomProviderSpec, ModelRegistry};
use harness_agent::provider::{ProviderRequest, create_provider_with_options, http_client};
use harness_agent::runtime::{CommandResult, Runtime, RuntimeOptions};
use harness_agent::{AbortSignal, Message, Mode, ThinkingLevel};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "ohmyfave-auth-it-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn mock_server(
    replies: Vec<(u16, &'static str, String)>,
) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        for (status, content_type, body) in replies {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let (head, req_body) = loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break (String::new(), String::new());
                }
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(i) = text.find("\r\n\r\n") {
                    let head = text[..i].to_string();
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    while buf.len() < i + 4 + len {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let req_body = String::from_utf8_lossy(&buf[i + 4..]).to_string();
                    break (head, req_body);
                }
            };
            seen2.lock().unwrap().push((head, req_body));
            let reason = if status == 200 { "OK" } else { "ERR" };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn commandcode_anthropic_sends_both_auth_headers() {
    let sse = [
        json!({"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"cmd-ok"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
    .collect::<String>();

    let (base, seen) = mock_server(vec![(200, "text/event-stream", sse)]).await;
    let reg = ModelRegistry::default();
    let mut model = reg.find("commandcode/claude-sonnet-4-5").unwrap();
    model.base_url = format!("{base}/provider");
    let p_info = reg.provider("commandcode").unwrap();
    assert_eq!(p_info.auth_header, AuthHeaderStyle::Both);

    let provider = create_provider_with_options(
        &model,
        Some("cmd_test_secret_12345".into()),
        None,
        p_info.auth_header,
        false,
        p_info.extra_headers.clone(),
    )
    .unwrap();
    let msgs = vec![Message::user("ping")];
    let msg = provider
        .stream(
            ProviderRequest {
                model: &model,
                system: "",
                messages: &msgs,
                tools: &[],
                thinking: ThinkingLevel::Off,
                max_tokens: None,
            },
            &mut |_| {},
            &AbortSignal::new(),
        )
        .await
        .unwrap();
    assert_eq!(msg.text(), "cmd-ok");
    let head = seen.lock().unwrap()[0].0.to_ascii_lowercase();
    assert!(head.starts_with("post /provider/v1/messages"));
    assert!(head.contains("x-api-key: cmd_test_secret_12345"));
    assert!(head.contains("authorization: bearer cmd_test_secret_12345"));
}

#[tokio::test]
async fn opencode_and_github_copilot_send_expected_headers() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"zen-ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string();
    let (base, seen) = mock_server(vec![
        (200, "text/event-stream", sse.clone()),
        (200, "text/event-stream", sse),
    ])
    .await;
    let reg = ModelRegistry::default();

    // OpenCode Zen public free tier
    let mut zen = reg.find("opencode/big-pickle").unwrap();
    zen.base_url = format!("{base}/zen/v1");
    let p_zen = create_provider_with_options(
        &zen,
        Some("public".into()),
        None,
        AuthHeaderStyle::Bearer,
        false,
        reg.provider("opencode").unwrap().extra_headers.clone(),
    )
    .unwrap();
    let msgs = vec![Message::user("hi")];
    let m1 = p_zen
        .stream(
            ProviderRequest {
                model: &zen,
                system: "",
                messages: &msgs,
                tools: &[],
                thinking: ThinkingLevel::Off,
                max_tokens: None,
            },
            &mut |_| {},
            &AbortSignal::new(),
        )
        .await
        .unwrap();
    assert_eq!(m1.text(), "zen-ok");

    // GitHub Copilot extra headers
    let mut copilot = reg.find("github-copilot/gpt-4.1").unwrap();
    copilot.base_url = base.clone();
    let p_cop = create_provider_with_options(
        &copilot,
        Some("tid=copilot_session_tok".into()),
        None,
        AuthHeaderStyle::Bearer,
        true,
        reg.provider("github-copilot")
            .unwrap()
            .extra_headers
            .clone(),
    )
    .unwrap();
    p_cop
        .stream(
            ProviderRequest {
                model: &copilot,
                system: "",
                messages: &msgs,
                tools: &[],
                thinking: ThinkingLevel::Off,
                max_tokens: None,
            },
            &mut |_| {},
            &AbortSignal::new(),
        )
        .await
        .unwrap();

    let recorded = seen.lock().unwrap();
    let h0 = recorded[0].0.to_ascii_lowercase();
    assert!(h0.starts_with("post /zen/v1/chat/completions"));
    assert!(h0.contains("authorization: bearer public"));
    let h1 = recorded[1].0.to_ascii_lowercase();
    assert!(h1.contains("copilot-integration-id: vscode-chat"));
    assert!(h1.contains("editor-version: vscode/1.99.0"));
}

#[tokio::test]
async fn github_copilot_device_flow_and_token_exchange() {
    let (base, _) = mock_server(vec![
        (
            200,
            "application/json",
            json!({
                "device_code": "dev_123",
                "user_code": "ABCD-1234",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 300,
                "interval": 1
            })
            .to_string(),
        ),
        (
            200,
            "application/json",
            json!({"error": "authorization_pending"}).to_string(),
        ),
        (
            200,
            "application/json",
            json!({"access_token": "ghu_device_tok_987654321"}).to_string(),
        ),
        (
            200,
            "application/json",
            json!({"token": "tid=session_token_xyz", "expires_at": 4_000_000_000i64}).to_string(),
        ),
    ])
    .await;

    let client = http_client().unwrap();
    let cfg = DeviceFlowConfig {
        client_id: "Iv1.test".into(),
        device_code_url: format!("{base}/login/device/code"),
        token_url: format!("{base}/login/oauth/access_token"),
        scope: "read:user".into(),
    };
    let auth = start_device_flow(&client, &cfg).await.unwrap();
    assert_eq!(auth.user_code, "ABCD-1234");
    let entry = poll_device_flow(&client, &cfg, &auth, &AbortSignal::new())
        .await
        .unwrap();
    let access = entry.effective_secret().unwrap().to_string();
    assert_eq!(access, "ghu_device_tok_987654321");

    let (st, exp) = exchange_github_copilot_token(
        &client,
        &access,
        &format!("{base}/copilot_internal/v2/token"),
    )
    .await
    .unwrap();
    assert_eq!(st, "tid=session_token_xyz");
    assert_eq!(exp, 4_000_000_000i64);
}

#[tokio::test]
async fn openai_codex_pkce_callback_csrf_exchange_and_refresh() {
    // 1. CSRF state mismatch is rejected
    let (listener_bad, redirect_bad) = bind_callback_listener(None, "/auth/callback")
        .await
        .unwrap();
    let bad_url = format!("{redirect_bad}?code=evil&state=wrong_state");
    tokio::spawn(async move {
        let _ = http_client().unwrap().get(bad_url).send().await;
    });
    let err = wait_for_pkce_callback(
        listener_bad,
        "expected_state",
        Duration::from_secs(5),
        &AbortSignal::new(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("state mismatch"));

    // 2. Valid callback + token exchange + refresh
    let pkce = PkceChallenge::generate();
    let (listener, redirect) = bind_callback_listener(None, "/auth/callback")
        .await
        .unwrap();
    let (token_base, seen) = mock_server(vec![
        (
            200,
            "application/json",
            json!({
                "access_token": "eyJaccess_initial_12345",
                "refresh_token": "rt_initial_98765",
                "expires_in": 3600
            })
            .to_string(),
        ),
        (
            200,
            "application/json",
            json!({
                "access_token": "eyJaccess_refreshed_67890",
                "refresh_token": "rt_rotated_11111",
                "expires_in": 3600
            })
            .to_string(),
        ),
    ])
    .await;
    let cfg = PkceFlowConfig {
        client_id: "client_test".into(),
        authorize_url: "https://auth.example.com/oauth/authorize".into(),
        token_url: format!("{token_base}/oauth/token"),
        scope: "openid".into(),
        redirect_path: "/auth/callback".into(),
    };
    let auth_url = build_pkce_authorize_url(&cfg, &pkce, &redirect);
    assert!(auth_url.contains("code_challenge_method=S256"));

    let cb_url = format!("{redirect}?code=good_code_42&state={}", pkce.state);
    tokio::spawn(async move {
        let _ = http_client().unwrap().get(cb_url).send().await;
    });
    let code = wait_for_pkce_callback(
        listener,
        &pkce.state,
        Duration::from_secs(5),
        &AbortSignal::new(),
    )
    .await
    .unwrap();
    assert_eq!(code, "good_code_42");

    let client = http_client().unwrap();
    let entry = exchange_pkce_code(&client, &cfg, &code, &pkce.verifier, &redirect)
        .await
        .unwrap();
    assert_eq!(entry.effective_secret(), Some("eyJaccess_initial_12345"));
    assert!(
        seen.lock().unwrap()[0]
            .1
            .contains(&format!("code_verifier={}", pkce.verifier))
    );

    let refreshed = refresh_oauth_token(&client, &entry).await.unwrap();
    assert_eq!(
        refreshed.effective_secret(),
        Some("eyJaccess_refreshed_67890")
    );
    match refreshed {
        AuthEntry::OAuth { refresh, .. } => {
            assert_eq!(refresh.as_deref(), Some("rt_rotated_11111"))
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn test_provider_connection_and_runtime_login_redaction() {
    let dir = TempDir::new("conn");
    let ws = dir.0.join("ws");
    let agent = dir.0.join("agent");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&agent).unwrap();

    let (base, _) = mock_server(vec![
        (
            200,
            "application/json",
            json!({"data": [{"id": "custom-coder-1"}, {"id": "custom-fast-2"}]}).to_string(),
        ),
        (
            401,
            "application/json",
            json!({"error": {"message": "bad token"}}).to_string(),
        ),
    ])
    .await;

    ModelRegistry::save_custom_provider(
        &agent,
        &CustomProviderSpec {
            name: "demo-gw".into(),
            display_name: Some("Demo GW".into()),
            base_url: format!("{base}/v1"),
            api: Api::OpenAiCompletions,
            api_key_env: None,
            default_model: Some("custom-coder-1".into()),
            auth_header: AuthHeaderStyle::Bearer,
            headers: Default::default(),
            context_window: None,
            max_tokens: None,
        },
    )
    .unwrap();

    let raw_secret = "oc_sk_supersecretkey99887766";
    let mut rt = Runtime::new(RuntimeOptions {
        cwd: ws,
        agent_dir: Some(agent.clone()),
        no_session: true,
        mode: Some(Mode::Plan),
        ..Default::default()
    })
    .unwrap();

    let CommandResult::Info(login_msg) = rt
        .run_command(&format!("/login demo-gw {raw_secret}"), &AbortSignal::new())
        .await
        .unwrap()
    else {
        panic!("expected Info");
    };
    assert!(
        !login_msg.contains(raw_secret),
        "login reply must never echo raw key: {login_msg}"
    );
    assert!(
        rt.ctx
            .redactor
            .redact(&format!("leak {raw_secret}"))
            .contains("[REDACTED]"),
        "saved auth.json secret must be registered in redactor"
    );
    assert_eq!(rt.model.provider, "demo-gw", "auto-switches from scripted");

    let client = http_client().unwrap();
    let ok_res = test_provider_connection(&client, &rt.registry, "demo-gw", &agent)
        .await
        .unwrap();
    assert!(ok_res.ok);
    assert_eq!(ok_res.model_count, 2);
    assert_eq!(ok_res.sample_models[0], "custom-coder-1");

    let bad_res = test_provider_connection(&client, &rt.registry, "demo-gw", &agent)
        .await
        .unwrap();
    assert!(!bad_res.ok);
    assert_eq!(bad_res.status, Some(401));

    // Logout removes credential and stays secret-free
    let CommandResult::Info(out_msg) = rt
        .run_command("/logout demo-gw", &AbortSignal::new())
        .await
        .unwrap()
    else {
        panic!("expected Info");
    };
    assert!(out_msg.contains("Logged out"));
    let store = AuthStore::load(&agent).unwrap();
    assert!(store.get("demo-gw").is_none());
    let _v: Value =
        serde_json::from_str(&std::fs::read_to_string(agent.join("auth.json")).unwrap()).unwrap();
}
