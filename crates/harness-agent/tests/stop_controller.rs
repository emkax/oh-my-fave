//! Stop controller through the agent loop: identical failed patches are
//! warned then blocked and the run ends; turns without progress end the
//! run; budgets and provider retries end it; claims that contradict the
//! evidence get one correction round and are reported in the completion.

use std::sync::Arc;

use harness_agent::agent::{
    Agent, AgentConfig, AgentEvent, Approval, CompletionStatus, Queues, RunHandles, RunOutcome,
    auto_approver,
};
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::stop::{HaltKind, StopSettings};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);
impl Ws {
    fn new() -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-stop-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("a.rs"), "fn a() {}\n").unwrap();
        Self(std::fs::canonicalize(p).unwrap())
    }
}
impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn run(
    ws: &Ws,
    script: Value,
    stop: StopSettings,
) -> (RunOutcome, Vec<AgentEvent>, Arc<ScriptedProvider>) {
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let mut ctx = ToolContext::new(&ws.0);
    ctx.stop = Arc::new(stop);
    ctx.context = Arc::new(harness_agent::budget::ContextSettings {
        recite_every: 0,
        ..Default::default()
    });
    let agent = Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
            max_turns: 40,
            retry: RetrySettings {
                enabled: true,
                max_retries: 3,
                base_delay_ms: 5,
                max_delay_ms: 10,
            },
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
        },
        provider: provider.clone(),
        tools: builtin_tools(),
        ctx,
        gate: Arc::new(Gate::new(Mode::Yolo, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    };
    let (etx, mut erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let out = agent
        .run(
            &[],
            vec![Content::text("go")],
            RunHandles {
                events: &etx,
                approvals: &atx,
                abort: &AbortSignal::new(),
            },
        )
        .await;
    drop(etx);
    let mut events = Vec::new();
    while let Some(e) = erx.recv().await {
        events.push(e);
    }
    (out, events, provider)
}

fn results(out: &RunOutcome) -> Vec<(String, bool)> {
    out.new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some((r.text(), r.is_error)),
            _ => None,
        })
        .collect()
}

fn injected(out: &RunOutcome, tag: &str) -> Vec<String> {
    out.new_messages
        .iter()
        .filter(|m| matches!(m, Message::User(_)))
        .map(|m| m.plain_text())
        .filter(|t| t.starts_with(tag))
        .collect()
}

#[tokio::test]
async fn identical_failed_patch_is_warned_blocked_and_the_run_stops() {
    let ws = Ws::new();
    let bad = json!({"toolCalls": [{"name": "edit", "arguments": {"path": "a.rs", "oldText": "fn b() {}", "newText": "fn c() {}"}}]});
    let mut script = vec![json!({"toolCalls": [{"name": "read", "arguments": {"path": "a.rs"}}]})];
    script.extend(std::iter::repeat_n(bad, 8));
    script.push(json!("unused"));
    let (out, _, provider) = run(&ws, Value::Array(script), StopSettings::default()).await;
    let r = results(&out);
    assert!(
        r[1].0
            .starts_with("No changes made to a.rs: oldText not found"),
        "{}",
        r[1].0
    );
    assert!(r[2].0.contains("[Loop check: you made this exact edit call twice and it failed the same way both times."), "{}", r[2].0);
    for blocked in &r[3..6] {
        assert!(blocked.1 && blocked.0.starts_with("Error [loop_blocked]: Blocked by loop detection: this exact edit call was not run again because it failed the same way 2 times"), "{}", blocked.0);
    }
    assert_eq!(r.len(), 6, "the run ends after three blocked repeats");
    let c = out.completion.clone().unwrap();
    assert_eq!(c.status, CompletionStatus::Stopped);
    assert_eq!(c.halt.unwrap().kind, HaltKind::RepeatedCalls);
    assert!(out.error.as_deref().unwrap().contains("stop controller"));
    assert_eq!(
        provider.remaining(),
        4,
        "the rest of the script was never requested"
    );
}

#[tokio::test]
async fn turns_without_progress_warn_then_stop() {
    let ws = Ws::new();
    // plan without arguments only shows the state: no progress.
    let show = json!({"toolCalls": [{"name": "plan", "arguments": {}}]});
    let mut script = vec![
        json!({"toolCalls": [{"name": "plan", "arguments": {"objective": "x", "steps": ["a"]}}]}),
    ];
    script.extend(std::iter::repeat_n(show, 10));
    script.push(json!("unused"));
    let (out, _, _) = run(
        &ws,
        Value::Array(script),
        StopSettings {
            no_progress_turns: 2,
            ..Default::default()
        },
    )
    .await;
    let warn = injected(&out, "<harness-loop-check>");
    assert_eq!(warn.len(), 1, "{warn:?}");
    assert!(
        warn[0].contains("2 tool turns in a row changed nothing"),
        "{}",
        warn[0]
    );
    let c = out.completion.unwrap();
    assert_eq!(
        (c.status, c.halt.unwrap().kind),
        (CompletionStatus::Stopped, HaltKind::NoProgress)
    );
}

#[tokio::test]
async fn token_budget_and_provider_retries_end_the_run() {
    let ws = Ws::new();
    let reads: Vec<Value> = (0..10)
        .map(|i| json!({"toolCalls": [{"name": "ls", "arguments": {"path": ".", "limit": i + 1}}]}))
        .collect();
    let (out, events, _) = run(
        &ws,
        Value::Array(reads.clone()),
        StopSettings {
            max_tokens: Some(500),
            ..Default::default()
        },
    )
    .await;
    let warn = injected(&out, "<harness-loop-check>");
    assert!(
        warn.iter()
            .any(|w| w.contains("of the tokens budget is used")),
        "{warn:?}"
    );
    let c = out.completion.unwrap();
    assert_eq!(c.halt.unwrap().kind, HaltKind::Budget);
    assert!(
        out.usage.total_tokens >= 500 && out.usage.total_tokens < 800,
        "{}",
        out.usage.total_tokens
    );
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Notice { message, .. } if message.starts_with("Stopped: tokens budget used up"))));

    // Two rate limits per request; the run allows three retries in total.
    let rl = || json!({"error": {"kind": "rate_limit", "message": "429"}});
    let script = json!([rl(), rl(), reads[0], rl(), rl(), reads[1], "done"]);
    let (out, _, _) = run(
        &ws,
        script,
        StopSettings {
            max_run_retries: 3,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        out.completion.unwrap().halt.unwrap().kind,
        HaltKind::ExcessiveRetries
    );
}

#[tokio::test]
async fn contradicting_claims_get_one_correction_and_are_reported() {
    let ws = Ws::new();
    let edit = json!({"toolCalls": [{"name": "edit", "arguments": {"path": "a.rs", "oldText": "fn a() {}", "newText": "fn a() { b() }"}}]});
    let read = json!({"toolCalls": [{"name": "read", "arguments": {"path": "a.rs"}}]});
    // Corrected: the second reply states what was not verified.
    let (out, _, _) = run(
        &ws,
        json!([
            read,
            edit,
            "All tests pass now.",
            "I changed a.rs but did not run the tests; it is untested."
        ]),
        StopSettings::default(),
    )
    .await;
    let fb = injected(&out, "<harness-claim-check>");
    assert_eq!(fb.len(), 1);
    assert!(
        fb[0].contains("says tests pass, but no tests were run"),
        "{}",
        fb[0]
    );
    assert!(
        out.completion.is_none(),
        "an honest final reply with the gate off: no verdict"
    );

    // Insisting: reported as a contradiction, not corrected twice.
    let ws = Ws::new();
    let (out, events, _) = run(
        &ws,
        json!([
            read,
            edit,
            "All tests pass now.",
            "All tests pass now, really."
        ]),
        StopSettings::default(),
    )
    .await;
    assert_eq!(injected(&out, "<harness-claim-check>").len(), 1);
    let c = out.completion.unwrap();
    assert_eq!(c.status, CompletionStatus::Unverified);
    assert_eq!(c.contradictions, ["says tests pass, but no tests were run"]);
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Notice { message, .. } if message.contains("final reply says tests pass"))));

    // A reply without claims, or with stop control off, is left alone.
    let ws = Ws::new();
    let (out, _, _) = run(
        &ws,
        json!([read, edit, "All tests pass now."]),
        StopSettings {
            enabled: false,
            ..Default::default()
        },
    )
    .await;
    assert!(injected(&out, "<harness-claim-check>").is_empty() && out.completion.is_none());
}
