//! Screen tests with ratatui's `TestBackend`. Golden text snapshots live in
//! `src/tui/snapshots/`; regenerate them with `OHMYFAVE_UPDATE_SNAPSHOTS=1`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use serde_json::json;
use tokio::sync::oneshot;

use super::app::{Action, App, Header, PickItem, Picker, PickerKind};
use super::theme::theme;
use super::view;
use crate::agent::{AgentEvent, Approval};
use crate::model::{ModelRegistry, ThinkingLevel};
use crate::permission::Mode;
use crate::provider::StreamEvent;
use crate::runtime::{BUILTIN_COMMANDS, CommandInfo};
use crate::types::{
    AssistantMessage, Content, Message, StopReason, ToolCall, ToolResultMessage, Usage,
};

fn header() -> Header {
    Header {
        provider: "anthropic".into(),
        model_id: "claude-sonnet-4-5".into(),
        model_name: "Claude Sonnet 4.5".into(),
        reasoning: true,
        offline_model: false,
        thinking: ThinkingLevel::Medium,
        mode: Mode::Ask,
        role: Some("back-end".into()),
        cwd: "~/work/shop".into(),
        branch: Some("main".into()),
        session_name: None,
        session_saved: true,
        context_window: 200_000,
        context_files: vec!["~/work/shop/AGENTS.md".into()],
        skills: 2,
        templates: 1,
    }
}

fn commands() -> Vec<CommandInfo> {
    BUILTIN_COMMANDS
        .iter()
        .map(|(n, d)| CommandInfo {
            name: (*n).into(),
            description: (*d).into(),
            source: "builtin",
            path: None,
        })
        .collect()
}

fn app() -> App {
    App::new(header(), commands())
}

fn render(app: &App, w: u16, h: u16) -> (String, Buffer) {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| view::draw(f, app)).unwrap();
    let buf = term.backend().buffer().clone();
    let mut s = String::new();
    for y in 0..h {
        let mut row = String::new();
        for x in 0..w {
            row.push_str(buf.cell((x, y)).map_or(" ", |c| c.symbol()));
        }
        s.push_str(row.trim_end());
        s.push('\n');
    }
    (s, buf)
}

fn snapshot(name: &str, screen: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tui/snapshots")
        .join(format!("{name}.txt"));
    if std::env::var_os("OHMYFAVE_UPDATE_SNAPSHOTS").is_some() || !path.exists() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, screen).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    assert!(
        expected == screen,
        "snapshot {name} changed; rerun with OHMYFAVE_UPDATE_SNAPSHOTS=1 to accept.\n--- expected\n{expected}\n--- actual\n{screen}"
    );
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn type_text(app: &mut App, s: &str) {
    for c in s.chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
}

fn model() -> crate::ModelInfo {
    ModelRegistry::default()
        .find("anthropic/claude-sonnet-4-5")
        .unwrap()
}

fn assistant(content: Vec<Content>) -> Message {
    Message::Assistant(AssistantMessage {
        content,
        stop_reason: StopReason::Stop,
        ..AssistantMessage::empty(&model())
    })
}

fn tool_result(
    id: &str,
    name: &str,
    text: &str,
    is_error: bool,
    details: serde_json::Value,
) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: name.into(),
        content: vec![Content::text(text)],
        is_error,
        details: Some(details),
        timestamp: 0,
    })
}

fn conversation() -> Vec<Message> {
    let call = |id: &str, name: &str, args: serde_json::Value| {
        Content::ToolCall(ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args,
        })
    };
    vec![
        Message::user("The add test fails. Fix it and run the tests."),
        assistant(vec![
            Content::Thinking {
                thinking: "The test expects 5 from add(2, 3).\nLet me read the source first."
                    .into(),
                signature: None,
                redacted: false,
            },
            Content::text("I'll look at `src/lib.rs` first."),
            call("c1", "read", json!({"path": "src/lib.rs"})),
        ]),
        tool_result(
            "c1",
            "read",
            "1\tpub fn add(a: i32, b: i32) -> i32 {\n2\t    a - b\n3\t}",
            false,
            json!({"path": "src/lib.rs", "from": 1, "to": 3, "lines": 3}),
        ),
        assistant(vec![call(
            "c2",
            "edit",
            json!({"path": "src/lib.rs", "oldText": "    a - b", "newText": "    a + b"}),
        )]),
        tool_result(
            "c2",
            "edit",
            "Edited src/lib.rs: +1 -1.",
            false,
            json!({"path": "src/lib.rs", "added": 1, "removed": 1, "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n pub fn add(a: i32, b: i32) -> i32 {\n-    a - b\n+    a + b\n }\n"}),
        ),
        assistant(vec![
            call("c3", "bash", json!({"command": "cargo test -q"})),
            call("c4", "todo", json!({"todos": []})),
        ]),
        tool_result(
            "c3",
            "bash",
            "running 3 tests\n...\ntest result: ok. 3 passed; 0 failed",
            false,
            json!({"exitCode": 0}),
        ),
        tool_result(
            "c4",
            "todo",
            "Todo list (2/3 done)",
            false,
            json!({"todos": [{"content": "Read src/lib.rs", "status": "completed"}, {"content": "Fix add", "status": "completed"}, {"content": "Run the full suite", "status": "in_progress"}]}),
        ),
        assistant(vec![Content::text(
            "## Fixed\n\n`add` subtracted instead of adding.\n\n- Changed `a - b` to **`a + b`** in `src/lib.rs`\n- `cargo test` now passes (3 tests)\n\n```rust\npub fn add(a: i32, b: i32) -> i32 { a + b }\n```",
        )]),
    ]
}

#[test]
fn welcome_screen() {
    let a = app();
    let (screen, buf) = render(&a, 100, 32);
    assert!(
        screen.contains("██████╗"),
        "logo is shown on wide terminals"
    );
    assert!(screen.contains("Claude Sonnet 4.5"));
    assert!(screen.contains(" ASK"));
    assert!(screen.contains("◈ back-end"));
    assert!(screen.contains("1 context file · 2 skills · 1 template"));
    assert!(screen.contains("Ready"));
    let logo_cell = (0..100)
        .find_map(|x| {
            (0..32).find_map(|y| buf.cell((x, y)).filter(|c| c.symbol() == "█").map(|c| c.fg))
        })
        .unwrap();
    assert_eq!(logo_cell, theme().accent);
    snapshot("welcome_100x32", &screen);
    let mut offline = app();
    offline.header.offline_model = true;
    let (warn, _) = render(&offline, 80, 32);
    assert!(
        warn.contains("or pass --model."),
        "the offline warning wraps instead of being cut off:\n{warn}"
    );
    let (small, _) = render(&a, 60, 20);
    assert!(
        small.contains("◆ OhMyFAVE") && !small.contains("██████╗"),
        "compact title on small terminals"
    );
}

#[test]
fn loaded_conversation_with_tool_cards_and_markdown() {
    let mut a = app();
    a.load_messages(&conversation());
    a.todos = serde_json::from_value(json!([{"content": "Read src/lib.rs", "status": "completed"}, {"content": "Fix add", "status": "completed"}, {"content": "Run the full suite", "status": "in_progress"}])).unwrap();
    let (screen, buf) = render(&a, 100, 48);
    for needle in [
        "❯ The add test fails. Fix it and run the tests.",
        "✻ Thought · 2 lines · Ctrl+O",
        "◆ I'll look at src/lib.rs first.",
        "✓ read src/lib.rs",
        "3 lines",
        "✓ edit src/lib.rs",
        "+1 −1",
        "-     a - b",
        "+     a + b",
        "✓ bash cargo test -q",
        "test result: ok. 3 passed; 0 failed",
        "✔ Read src/lib.rs",
        "▸ Run the full suite",
        "◆ Fixed",
        "• Changed a - b to a + b in src/lib.rs",
        "╭─ rust",
        "☰ 2/3",
    ] {
        assert!(screen.contains(needle), "missing {needle:?} in\n{screen}");
    }
    // Diff lines are tinted: green on a green background, red on a red background.
    let find = |sym: &str, after: &str| {
        (0..48u16).find_map(|y| {
            let row: String = (0..100u16)
                .map(|x| buf.cell((x, y)).map_or(" ", |c| c.symbol()))
                .collect();
            let col = row.find(after)?;
            let x = row[..col].chars().count() as u16;
            buf.cell((x, y)).filter(|c| c.symbol() == sym).cloned()
        })
    };
    let add = find("+", "+     a + b").unwrap();
    assert_eq!((add.fg, add.bg), (theme().ok, theme().add_bg));
    let del = find("-", "-     a - b").unwrap();
    assert_eq!((del.fg, del.bg), (theme().err, theme().del_bg));
    snapshot("conversation_100x48", &screen);

    a.on_key(ctrl('o'));
    let (expanded, _) = render(&a, 100, 48);
    assert!(
        expanded.contains("┊ The test expects 5 from add(2, 3)."),
        "Ctrl+O expands thinking"
    );
}

#[test]
fn live_events_stream_text_tools_and_status() {
    let mut a = app();
    a.start_run();
    let m = model();
    a.apply(AgentEvent::AgentStart);
    a.apply(AgentEvent::MessageStart {
        message: Message::user("list files"),
    });
    a.apply(AgentEvent::TurnStart { turn: 1 });
    a.apply(AgentEvent::MessageStart {
        message: Message::Assistant(AssistantMessage::empty(&m)),
    });
    let (thinking, _) = render(&a, 90, 24);
    assert!(thinking.contains("◆") && thinking.contains("Thinking"));
    for d in ["Here are ", "the files:"] {
        a.apply(AgentEvent::Stream {
            event: StreamEvent::TextDelta {
                index: 0,
                delta: d.into(),
            },
            usage: Usage::default(),
        });
    }
    let (streaming, _) = render(&a, 90, 24);
    assert!(streaming.contains("◆ Here are the files:▍"), "{streaming}");
    assert!(streaming.contains("Working") && streaming.contains("turn 1"));
    let mut done = AssistantMessage::empty(&m);
    done.content = vec![Content::text("Here are the files:")];
    done.usage = Usage {
        input: 50_000,
        output: 1200,
        ..Usage::default()
    };
    a.apply(AgentEvent::MessageEnd {
        message: Message::Assistant(done),
    });
    let call = ToolCall {
        id: "t1".into(),
        name: "bash".into(),
        arguments: json!({"command": "ls"}),
    };
    a.apply(AgentEvent::ToolExecutionStart {
        call: call.clone(),
        summary: "ls".into(),
    });
    a.apply(AgentEvent::ToolExecutionUpdate {
        call_id: "t1".into(),
        tool_name: "bash".into(),
        partial: "Cargo.toml\nsrc\n".into(),
    });
    let (running, _) = render(&a, 90, 24);
    assert!(running.contains("bash ls") && running.contains("src"));
    assert!(
        super::theme::SPINNER
            .iter()
            .any(|s| running.contains(&format!("{s} bash"))),
        "running tool shows a spinner"
    );
    a.apply(AgentEvent::ToolExecutionEnd {
        call,
        result: ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            content: vec![Content::text("Cargo.toml\nsrc")],
            is_error: false,
            details: Some(json!({"exitCode": 0})),
            timestamp: 0,
        },
    });
    a.apply(AgentEvent::AutoRetryStart {
        attempt: 1,
        max_attempts: 3,
        delay_ms: 2000,
        error: "overloaded".into(),
    });
    let (retry, _) = render(&a, 90, 24);
    assert!(retry.contains("✓ bash ls"));
    assert!(retry.contains("Retrying") && retry.contains("retry 1/3 in 2s"));
    assert!(
        retry.contains("25%"),
        "context gauge uses the reported usage: {retry}"
    );
    a.apply(AgentEvent::AutoRetryEnd {
        attempt: 1,
        success: true,
    });
    a.apply(AgentEvent::AgentSettled { aborted: false });
    let (idle, _) = render(&a, 90, 24);
    assert!(idle.contains("Ready"));
}

#[test]
fn permission_dialog_shows_diff_and_answers_with_keys() {
    let mut a = app();
    a.start_run();
    let (tx, mut rx) = oneshot::channel::<Approval>();
    let call = ToolCall {
        id: "w1".into(),
        name: "write".into(),
        arguments: json!({"path": "notes.md", "content": "hello"}),
    };
    a.add_approval_sender("perm-1".into(), tx);
    assert!(
        a.current_approval().is_none(),
        "the dialog waits for both halves"
    );
    a.apply(AgentEvent::PermissionRequest {
        id: "perm-1".into(),
        call,
        summary: "notes.md (1 lines)".into(),
        reason: "file change".into(),
        preview: Some("--- a/notes.md\n+++ b/notes.md\n@@ -0,0 +1,1 @@\n+hello\n".into()),
        suggested_rule: "write(**)".into(),
    });
    let (screen, _) = render(&a, 100, 30);
    for needle in [
        "⚠ Permission needed",
        "write notes.md (1 lines)",
        "why  file change",
        "+hello",
        " y  Allow once",
        " a  Always: write(**)",
        " n  Deny",
        "Waiting for approval",
    ] {
        assert!(screen.contains(needle), "missing {needle:?}\n{screen}");
    }
    type_text(&mut a, "x");
    assert!(a.editor.is_empty(), "the dialog captures the keyboard");
    a.on_key(key(KeyCode::Char('a')));
    assert_eq!(rx.try_recv().unwrap(), Approval::Always);
    let (after, _) = render(&a, 100, 30);
    assert!(!after.contains("Permission needed"));

    let (tx2, mut rx2) = oneshot::channel::<Approval>();
    a.add_approval_sender("perm-2".into(), tx2);
    a.apply(AgentEvent::PermissionRequest {
        id: "perm-2".into(),
        call: ToolCall {
            id: "b1".into(),
            name: "bash".into(),
            arguments: json!({"command": "npm install left-pad"}),
        },
        summary: "npm install left-pad".into(),
        reason: "risky: installs or removes packages".into(),
        preview: None,
        suggested_rule: "bash(npm install*)".into(),
    });
    let (bash, _) = render(&a, 100, 30);
    assert!(bash.contains("$ npm install left-pad"));
    a.on_key(key(KeyCode::Esc));
    assert_eq!(rx2.try_recv().unwrap(), Approval::Deny);
}

#[test]
fn command_palette_completion_and_pickers() {
    let mut a = app();
    type_text(&mut a, "/co");
    let (screen, _) = render(&a, 100, 30);
    for n in ["/compact", "/context", "/copy", " commands "] {
        assert!(screen.contains(n), "palette lacks {n}\n{screen}");
    }
    a.on_key(key(KeyCode::Tab));
    assert_eq!(a.editor.text(), "/compact ");
    a.editor.clear();
    type_text(&mut a, "/he");
    assert_eq!(
        a.on_key(key(KeyCode::Enter)),
        Some(Action::Submit("/help".into())),
        "Enter runs the highlighted command"
    );

    a.picker = Some(Picker::new(
        PickerKind::Model,
        "Switch model",
        vec![
            PickItem {
                label: "anthropic/claude-sonnet-4-5".into(),
                detail: "Claude Sonnet 4.5".into(),
                value: "anthropic/claude-sonnet-4-5".into(),
            },
            PickItem {
                label: "openai/gpt-5".into(),
                detail: "GPT-5".into(),
                value: "openai/gpt-5".into(),
            },
            PickItem {
                label: "ollama/qwen3-coder".into(),
                detail: "local".into(),
                value: "ollama/qwen3-coder".into(),
            },
        ],
        Some("openai/gpt-5"),
    ));
    let (picker, _) = render(&a, 100, 30);
    assert!(picker.contains(" Switch model ") && picker.contains("▸ openai/gpt-5"));
    type_text(&mut a, "qwen");
    let (filtered, _) = render(&a, 100, 30);
    assert!(filtered.contains("▸ ollama/qwen3-coder") && !filtered.contains("openai/gpt-5"));
    assert_eq!(
        a.on_key(key(KeyCode::Enter)),
        Some(Action::Picked(
            PickerKind::Model,
            "ollama/qwen3-coder".into()
        ))
    );
    assert!(a.picker.is_none());
}

#[test]
fn keyboard_actions() {
    let mut a = app();
    assert_eq!(a.on_key(ctrl('c')), Some(Action::Redraw));
    assert_eq!(
        a.on_key(ctrl('c')),
        Some(Action::Quit),
        "Ctrl+C twice quits"
    );
    let mut a = app();
    type_text(&mut a, "line one\\");
    a.on_key(key(KeyCode::Enter));
    type_text(&mut a, "line two");
    assert_eq!(
        a.editor.text(),
        "line one\nline two",
        "backslash-Enter adds a newline"
    );
    a.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    assert!(a.editor.text().ends_with('\n'));
    assert_eq!(a.on_key(key(KeyCode::BackTab)), Some(Action::CycleMode));
    assert_eq!(a.on_key(ctrl('l')), Some(Action::OpenModelPicker));
    a.start_run();
    assert_eq!(a.on_key(key(KeyCode::Esc)), Some(Action::Abort));
    assert_eq!(
        a.on_key(ctrl('c')),
        Some(Action::Abort),
        "Ctrl+C stops a run"
    );
    a.restore_queued(vec!["steer me".into()], vec!["then this".into()]);
    assert!(a.editor.text().starts_with("steer me\nthen this"));
}

#[test]
fn queue_strip_scrolling_and_odd_sizes() {
    let mut a = app();
    let many: Vec<Message> = (0..40)
        .flat_map(|i| {
            vec![
                Message::user(format!("question {i}")),
                assistant(vec![Content::text(format!("answer {i}"))]),
            ]
        })
        .collect();
    a.load_messages(&many);
    a.queue.0.push("also update the README".into());
    let (bottom, _) = render(&a, 90, 24);
    assert!(bottom.contains("answer 39"));
    assert!(bottom.contains("⏵ steer  also update the README"));
    a.on_key(key(KeyCode::PageUp));
    a.on_key(key(KeyCode::PageUp));
    let (up, _) = render(&a, 90, 24);
    assert!(
        !up.contains("answer 39") && up.contains("newer lines"),
        "{up}"
    );
    a.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
    assert!(render(&a, 90, 24).0.contains("answer 39"));

    let (tx, _rx) = oneshot::channel::<Approval>();
    a.add_approval_sender("p".into(), tx);
    a.apply(AgentEvent::PermissionRequest {
        id: "p".into(),
        call: ToolCall {
            id: "x".into(),
            name: "edit".into(),
            arguments: json!({"path": "a"}),
        },
        summary: "a".into(),
        reason: "file change".into(),
        preview: Some((0..200).map(|i| format!("+line {i}\n")).collect()),
        suggested_rule: "edit(**)".into(),
    });
    type_text(&mut a, "/");
    for (w, h) in [(24, 8), (30, 10), (44, 14), (80, 24), (300, 80), (10, 3)] {
        let (s, _) = render(&a, w, h);
        assert!(!s.is_empty());
    }
    let (big, _) = render(&a, 120, 30);
    assert!(
        big.contains("more lines") && big.contains("Allow once"),
        "long previews keep the buttons visible"
    );
}

#[test]
fn login_modal_masks_secret_and_supports_paste_and_toggle() {
    use super::app::{LoginModal, LoginModalKind};

    let mut a = app();
    a.login_modal = Some(LoginModal::api_key(
        "opencode",
        "OpenCode Zen",
        Some("https://opencode.ai/auth".into()),
        Some("OPENCODE_API_KEY".into()),
    ));
    type_text(&mut a, "oc_sk_abc");
    a.on_paste("12345");
    let (masked_screen, _) = render(&a, 90, 24);
    assert!(masked_screen.contains("Connect OpenCode Zen"));
    assert!(masked_screen.contains("••••••••••••••"));
    assert!(
        !masked_screen.contains("oc_sk_abc12345"),
        "secret must be masked by default"
    );
    a.on_key(key(KeyCode::Tab));
    let (shown_screen, _) = render(&a, 90, 24);
    assert!(shown_screen.contains("oc_sk_abc12345"));

    let act = a.on_key(key(KeyCode::Enter));
    match act {
        Some(Action::SubmitLogin(modal)) => {
            assert_eq!(modal.input, "oc_sk_abc12345");
            assert!(
                matches!(modal.kind, LoginModalKind::ApiKey { provider, .. } if provider == "opencode")
            );
        }
        other => panic!("expected SubmitLogin, got {other:?}"),
    }
    assert!(a.login_modal.is_none());

    // Custom provider 5-step wizard
    a.login_modal = Some(LoginModal::custom_provider());
    for step_val in [
        "my-gw",
        "http://127.0.0.1:9000/v1",
        "openai-completions",
        "qwen3",
    ] {
        type_text(&mut a, step_val);
        assert_eq!(a.on_key(key(KeyCode::Enter)), Some(Action::Redraw));
    }
    type_text(&mut a, "sk-custom-99");
    match a.on_key(key(KeyCode::Enter)) {
        Some(Action::SubmitLogin(m)) => match m.kind {
            LoginModalKind::CustomProvider {
                name,
                base_url,
                model,
                api_key,
                ..
            } => {
                assert_eq!(name, "my-gw");
                assert_eq!(base_url, "http://127.0.0.1:9000/v1");
                assert_eq!(model, "qwen3");
                assert_eq!(api_key, "sk-custom-99");
            }
            other => panic!("unexpected modal kind: {other:?}"),
        },
        other => panic!("expected SubmitLogin, got {other:?}"),
    }
}

#[test]
fn slash_palette_displays_login_providers_and_map() {
    let mut a = app();
    type_text(&mut a, "/");
    let (screen, _) = render(&a, 100, 32);
    for cmd in ["/login", "/logout", "/providers", "/map"] {
        assert!(screen.contains(cmd), "missing {cmd} in palette:\n{screen}");
    }

    a.editor.clear();
    type_text(&mut a, "/lo");
    assert_eq!(
        a.on_key(key(KeyCode::Enter)),
        Some(Action::Submit("/login".into())),
        "Enter on /lo submits /login"
    );
}
