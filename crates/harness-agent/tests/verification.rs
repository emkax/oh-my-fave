//! The completion gate end to end on a real Node project: a wrong fix is
//! sent back with the failing test, the repair passes, open acceptance
//! criteria need evidence, a model that never fixes stops after the round
//! limit, and a change without any checker is reported as unverifiable.

use std::sync::Arc;

use harness_agent::agent::{
    Agent, AgentConfig, AgentEvent, Approval, CompletionStatus, Queues, RunHandles, RunOutcome,
    auto_approver,
};
use harness_agent::lsp::which;
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::verify::VerifySettings;
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);
impl Ws {
    fn new() -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-verify-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(p).unwrap())
    }
    fn write(&self, rel: &str, s: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }
}
impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn node_project(ws: &Ws) {
    ws.write(
        "package.json",
        r#"{"name":"shop","type":"module","scripts":{"test":"node --test"}}"#,
    );
    ws.write(
        "src/price.mjs",
        "export function cents(amount) {\n  return Math.floor(amount * 100);\n}\n",
    );
    ws.write(
        "test/price.test.mjs",
        "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { cents } from '../src/price.mjs';\n\ntest('rounds to the nearest cent', () => {\n  assert.equal(cents(0.29), 29);\n  assert.equal(cents(1.005), 101);\n});\n",
    );
}

fn edit(old: &str, new: &str) -> Value {
    json!({"toolCalls": [{"name": "edit", "arguments": {"path": "src/price.mjs", "oldText": old, "newText": new}}]})
}

fn read() -> Value {
    json!({"toolCalls": [{"name": "read", "arguments": {"path": "src/price.mjs"}}]})
}

async fn run(ws: &Ws, script: Value, cfg: VerifySettings) -> (RunOutcome, Vec<AgentEvent>, Agent) {
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let mut ctx = ToolContext::new(&ws.0);
    ctx.verify = Arc::new(cfg);
    ctx.context = Arc::new(harness_agent::budget::ContextSettings {
        recite_every: 0,
        ..Default::default()
    });
    let agent = Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
            max_turns: 30,
            retry: RetrySettings::default(),
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
        },
        provider,
        tools: builtin_tools(),
        ctx,
        gate: Arc::new(Gate::new(Mode::AutoEdit, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    };
    let (etx, mut erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Deny);
    let out = agent
        .run(
            &[],
            vec![Content::text("fix rounding in cents()")],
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
    (out, events, agent)
}

fn harness_messages(out: &RunOutcome) -> Vec<String> {
    out.new_messages
        .iter()
        .filter(|m| matches!(m, Message::User(_)))
        .map(|m| m.plain_text())
        .filter(|t| t.starts_with("<harness-verification"))
        .collect()
}

fn gate() -> VerifySettings {
    VerifySettings::default()
}

#[tokio::test]
async fn wrong_fix_is_sent_back_and_the_repair_is_verified() {
    if which("node").is_none() || which("npm").is_none() {
        eprintln!("skipped: node/npm not installed");
        return;
    }
    let ws = Ws::new();
    node_project(&ws);
    let script = json!([
        read(),
        // A wrong fix: trunc still gives 28 for 0.29.
        edit("Math.floor(amount * 100)", "Math.trunc(amount * 100)"),
        "Fixed: cents() now rounds correctly.",
        // After the harness reports the failing test:
        edit(
            "Math.trunc(amount * 100)",
            "Math.round(Number((amount * 100).toFixed(2)))"
        ),
        "Now it rounds to the nearest cent.",
        "unused"
    ]);
    let (out, events, agent) = run(&ws, script, gate()).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let c = out.completion.clone().expect("completion decided");
    assert_eq!(c.status, CompletionStatus::Verified, "{c:?}");
    assert_eq!(c.rounds, 2);
    let fb = harness_messages(&out);
    assert_eq!(fb.len(), 1, "one repair request: {fb:?}");
    assert!(
        fb[0].starts_with("<harness-verification round=\"1/3\">\nVerification: FAIL"),
        "{}",
        fb[0]
    );
    assert!(
        fb[0].contains(
            "[targeted tests] `node --test --test-reporter=tap test/price.test.mjs`: FAIL"
        ),
        "{}",
        fb[0]
    );
    assert!(
        fb[0].contains("failing: rounds to the nearest cent"),
        "{}",
        fb[0]
    );
    assert!(fb[0].contains("do not weaken or delete tests"), "{}", fb[0]);
    let statuses: Vec<CompletionStatus> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Verification { status, .. } => Some(*status),
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [CompletionStatus::Repairing, CompletionStatus::Verified]
    );
    let st = agent.ctx.task.lock().unwrap().clone();
    let v: Vec<bool> = st
        .checks
        .iter()
        .filter(|c| c.kind == "verify")
        .map(|c| c.passed)
        .collect();
    assert_eq!(v, [false, true]);
    assert!(
        st.checks
            .iter()
            .any(|c| c.kind == "test" && c.command == "npm test" && c.passed),
        "full suite ran after the targeted pass: {:?}",
        st.checks
    );
    // The verify runs show up as tool cards.
    assert_eq!(
        events
            .iter()
            .filter(
                |e| matches!(e, AgentEvent::ToolExecutionEnd { call, .. } if call.name == "verify")
            )
            .count(),
        2
    );
}

#[tokio::test]
async fn open_acceptance_criteria_need_evidence_and_rounds_are_bounded() {
    if which("node").is_none() || which("npm").is_none() {
        return;
    }
    // Acceptance: checks pass, then the model must record evidence.
    let ws = Ws::new();
    node_project(&ws);
    let script = json!([
        {"toolCalls": [{"name": "plan", "arguments": {"objective": "fix cents", "acceptance": ["cents(1.005) is 101"]}}]},
        read(),
        edit("Math.floor(amount * 100)", "Math.round(Number((amount * 100).toFixed(2)))"),
        "Done.",
        {"toolCalls": [{"name": "plan", "arguments": {"criterion": {"index": 1, "status": "passed", "evidence": "node --test test/price.test.mjs: 1 passed"}}}]},
        "Recorded the evidence.",
        "unused"
    ]);
    let (out, _, _) = run(&ws, script, gate()).await;
    let c = out.completion.clone().unwrap();
    assert_eq!(c.status, CompletionStatus::Verified, "{c:?}");
    let fb = harness_messages(&out);
    assert_eq!(fb.len(), 1, "{fb:?}");
    assert!(
        fb[0].contains("Acceptance criteria not verified yet:\n  1. cents(1.005) is 101"),
        "{}",
        fb[0]
    );

    // A model that never repairs: the gate stops after max rounds.
    let ws = Ws::new();
    node_project(&ws);
    let script = json!([
        read(),
        edit("Math.floor(amount * 100)", "Math.trunc(amount * 100)"),
        "Fixed.",
        "Fixed, really.",
        "Definitely fixed.",
        "unused"
    ]);
    let (out, _, _) = run(
        &ws,
        script,
        VerifySettings {
            max_repair_rounds: 2,
            ..gate()
        },
    )
    .await;
    let c = out.completion.clone().unwrap();
    assert_eq!((c.status, c.rounds), (CompletionStatus::Failed, 2), "{c:?}");
    assert_eq!(
        harness_messages(&out).len(),
        1,
        "one repair request, then the second failure ends the run"
    );
    assert!(out.turns <= 6, "bounded: {} turns", out.turns);
}

#[tokio::test]
async fn unverifiable_no_changes_and_gate_off() {
    let ws = Ws::new();
    ws.write("notes.txt", "hello\n");
    let script = json!([
        {"toolCalls": [{"name": "read", "arguments": {"path": "notes.txt"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "notes.txt", "oldText": "hello", "newText": "hello world"}}]},
        "Updated the note.",
    ]);
    let (out, _, _) = run(&ws, script.clone(), gate()).await;
    assert_eq!(
        out.completion.clone().unwrap().status,
        CompletionStatus::Unverifiable
    );
    assert!(harness_messages(&out).is_empty(), "nothing to repair");

    let ws2 = Ws::new();
    let (out, _, _) = run(&ws2, json!(["Just answering."]), gate()).await;
    assert_eq!(
        out.completion.clone().unwrap().status,
        CompletionStatus::NoChanges
    );

    let ws3 = Ws::new();
    ws3.write("notes.txt", "hello\n");
    let (out, _, _) = run(
        &ws3,
        script,
        VerifySettings {
            gate: false,
            ..gate()
        },
    )
    .await;
    assert!(out.completion.is_none(), "gate off: no decision");

    // Invalid JSON written by the model fails patch validation even without a project.
    let ws4 = Ws::new();
    let (out, _, _) = run(
        &ws4,
        json!([
            {"toolCalls": [{"name": "write", "arguments": {"path": "config.json", "content": "{\"a\": 1,}"}}]},
            "Wrote the config.",
            {"toolCalls": [{"name": "read", "arguments": {"path": "config.json"}}]},
            {"toolCalls": [{"name": "write", "arguments": {"path": "config.json", "content": "{\"a\": 1}"}}]},
            "Fixed the JSON.",
            "unused"
        ]),
        gate(),
    )
    .await;
    let fb = harness_messages(&out);
    assert!(
        fb[0].contains("[patch] config.json:1 error: invalid JSON"),
        "{fb:?}"
    );
    assert_eq!(
        out.completion.clone().unwrap().status,
        CompletionStatus::Unverifiable,
        "valid JSON, no checker: unverifiable, not failed"
    );
}
