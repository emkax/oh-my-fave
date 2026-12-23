//! Long-task context through the loop and the runtime: masking of old
//! outputs in requests, recall, dedupe, task-state recording, recitation,
//! persistence across resume, and the task state in compaction summaries.

use std::sync::Arc;

use harness_agent::agent::{Agent, AgentConfig, Approval, Queues, RunHandles, auto_approver};
use harness_agent::budget::ContextSettings;
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::runtime::{CommandResult, Runtime, RuntimeOptions};
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);
impl Ws {
    fn new() -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-ctx-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(p.join(".git")).unwrap();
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

fn big_file(name: &str) -> String {
    (0..300)
        .map(|i| format!("// {name} line {i} with some padding text to make it large\n"))
        .collect()
}

fn results(msgs: &[Message]) -> Vec<(String, String)> {
    msgs.iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some((r.tool_name.clone(), r.text())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn masking_recall_dedupe_recording_and_recitation() {
    let ws = Ws::new();
    for i in 0..6 {
        ws.write(&format!("src/f{i}.rs"), &big_file(&format!("f{i}")));
    }
    ws.write(
        "t.test.mjs",
        "import test from 'node:test';\ntest('ok', () => {});\n",
    );
    let node = harness_agent::lsp::which("node").is_some();
    let mut script = vec![
        json!({"toolCalls": [{"name": "plan", "arguments": {"objective": "Fix f3", "steps": ["Read files", "Fix", "Test"], "acceptance": ["tests pass"]}}]}),
    ];
    for i in 0..6 {
        script.push(json!({"toolCalls": [{"name": "read", "arguments": {"path": format!("src/f{i}.rs")}, "id": format!("r{i}")}]}));
    }
    // The same file again, unchanged: deduplicated.
    script.push(
        json!({"toolCalls": [{"name": "read", "arguments": {"path": "src/f5.rs"}, "id": "again"}]}),
    );
    script.push(json!({"toolCalls": [{"name": "recall", "arguments": {"id": "r0"}}]}));
    script.push(json!({"toolCalls": [{"name": "edit", "arguments": {"path": "src/f3.rs", "oldText": "// f3 line 0 with", "newText": "// f3 line 0 fixed with"}}]}));
    script.push(json!({"toolCalls": [{"name": "edit", "arguments": {"path": "src/f3.rs", "oldText": "no such text", "newText": "x"}}]}));
    if node {
        script.push(json!({"toolCalls": [{"name": "bash", "arguments": {"command": "node --test t.test.mjs"}}]}));
    }
    script.push(json!("done"));
    let provider =
        Arc::new(ScriptedProvider::from_json(&Value::Array(script).to_string()).unwrap());
    let mut ctx = ToolContext::new(&ws.0);
    ctx.context = Arc::new(ContextSettings {
        mask_start_tokens: Some(6000),
        keep_recent_results: 2,
        recite_every: 3,
        ..Default::default()
    });
    let agent = Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
            max_turns: 20,
            retry: RetrySettings::default(),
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
            vec![Content::text("fix the bug in f3")],
            RunHandles {
                events: &etx,
                approvals: &atx,
                abort: &AbortSignal::new(),
            },
        )
        .await;
    drop(etx);
    assert!(out.error.is_none(), "{:?}", out.error);
    let r = results(&out.new_messages);
    // Dedupe: the second read of f5 points at the first.
    let again = &r
        .iter()
        .find(|x| x.1.contains("Same output as the earlier read call"))
        .expect("deduplicated read")
        .1;
    assert!(again.contains("id \"r5\""), "{again}");
    // Recall brings back the full first read.
    let recalled = &r.iter().find(|x| x.0 == "recall").unwrap().1;
    assert!(
        recalled.starts_with("read src/f0.rs:") && recalled.contains("f0 line 299"),
        "{}",
        &recalled[..200.min(recalled.len())]
    );
    // Recitation: a digest appears every 3 tool turns.
    assert!(
        r.iter().any(|x| x
            .1
            .contains("<task-state>Objective: Fix f3 · Plan 0/3 done; next: Read files")),
        "{r:?}"
    );

    // The requests sent later hid the early large reads.
    let reqs = provider.requests();
    let last = reqs.last().unwrap();
    let texts: Vec<String> = last
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(x) => Some(x.text()),
            _ => None,
        })
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("[Earlier output hidden to save context: read src/f0.rs")),
        "{texts:?}"
    );
    let sent: usize = last.iter().map(|m| m.plain_text().len()).sum();
    let full: usize = out.new_messages.iter().map(|m| m.plain_text().len()).sum();
    assert!(
        sent * 2 < full,
        "masked request {sent} chars vs full {full}"
    );
    // The session keeps the full output.
    assert!(r[1].1.contains("f0 line 299"));
    let notices: Vec<String> = std::iter::from_fn(|| erx.try_recv().ok())
        .filter_map(|e| match e {
            harness_agent::agent::AgentEvent::Notice { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        notices
            .iter()
            .any(|n| n.contains("Hid") && n.contains("old tool output")),
        "{notices:?}"
    );

    // Task state recorded from tool calls.
    let st = agent.ctx.task.lock().unwrap().clone();
    assert_eq!(st.objective, "Fix f3");
    assert!(st.files_modified.contains("src/f3.rs"), "{st:?}");
    assert!(st.files_read.contains("src/f0.rs") && !st.files_read.contains("src/f3.rs"));
    assert!(
        st.errors
            .iter()
            .any(|e| e.tool == "edit" && e.message.contains("oldText not found")),
        "{:?}",
        st.errors
    );
    if node {
        let t = st.last_check(Some("test")).expect("test run recorded");
        assert!(t.passed && t.command == "node --test t.test.mjs", "{t:?}");
        assert!(!st.edits_since_check(Some("test")));
    }
    assert_eq!(
        agent.ctx.todos.lock().unwrap().len(),
        3,
        "plan steps feed the todo panel"
    );
}

/// Cumulative input tokens over a simulated long task (40 reads of
/// 300-line files, then edits), with and without masking and dedupe.
#[tokio::test]
async fn masking_cuts_cumulative_input_tokens_on_a_long_task() {
    async fn run_once(ws: &Ws, ctxs: ContextSettings) -> (u64, usize) {
        let mut script = Vec::new();
        for i in 0..40 {
            script.push(json!({"toolCalls": [{"name": "read", "arguments": {"path": format!("src/f{}.rs", i % 25)}}]}));
        }
        for i in 0..10 {
            script.push(json!({"toolCalls": [{"name": "edit", "arguments": {"path": format!("src/f{i}.rs"), "oldText": format!("// f{i} line 7 with"), "newText": format!("// f{i} line 7 changed with")}}]}));
        }
        script.push(json!("done"));
        let provider =
            Arc::new(ScriptedProvider::from_json(&Value::Array(script).to_string()).unwrap());
        let mut ctx = ToolContext::new(&ws.0);
        ctx.context = Arc::new(ctxs);
        let agent = Agent {
            config: AgentConfig {
                model: ModelRegistry::default().find("scripted/scripted").unwrap(),
                thinking: ThinkingLevel::Off,
                system_prompt: "test".into(),
                max_turns: 60,
                retry: RetrySettings::default(),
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
        let (etx, _erx) = mpsc::unbounded_channel();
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
        assert!(out.error.is_none(), "{:?}", out.error);
        let edits_ok = out
            .new_messages
            .iter()
            .filter(|m| matches!(m, Message::ToolResult(r) if r.tool_name == "edit" && !r.is_error))
            .count();
        // Each request's input, as the provider saw it.
        let tokens: u64 = provider
            .requests()
            .iter()
            .map(|r| harness_agent::types::estimate_tokens(r))
            .sum();
        (tokens, edits_ok)
    }
    let ws = Ws::new();
    for i in 0..25 {
        ws.write(&format!("src/f{i}.rs"), &big_file(&format!("f{i}")));
    }
    let off = ContextSettings {
        mask_observations: false,
        dedupe: false,
        recite_every: 0,
        ..Default::default()
    };
    let on = ContextSettings {
        mask_start_tokens: Some(30_000),
        ..Default::default()
    };
    let (base, base_edits) = run_once(&ws, off).await;
    for i in 0..25 {
        ws.write(&format!("src/f{i}.rs"), &big_file(&format!("f{i}")));
    }
    let (masked, masked_edits) = run_once(&ws, on).await;
    eprintln!(
        "cumulative input tokens: {base} without masking, {masked} with ({:.0}% less)",
        (1.0 - masked as f64 / base as f64) * 100.0
    );
    assert_eq!(base_edits, 10);
    assert_eq!(masked_edits, 10, "the work still succeeds with masking");
    assert!(masked * 2 < base, "{masked} vs {base}");
    if std::env::var("OHMYFAVE_WRITE_BENCH").is_ok() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../benchmarks/native-agent/context-budget.json");
        std::fs::write(
            p,
            serde_json::to_string_pretty(&json!({
                "scenario": "51 model requests: 40 reads of 300-line files (15 repeated), 10 edits, scripted model",
                "estimator": "chars / 4 + 4 per message, summed over every request the provider received",
                "cumulativeInputTokens": {"noMaskingNoDedupe": base, "maskingAt30kWithDedupe": masked},
                "reductionPercent": ((1.0 - masked as f64 / base as f64) * 100.0).round(),
                "editsSucceeded": {"noMasking": base_edits, "masking": masked_edits},
            }))
            .unwrap()
                + "\n",
        )
        .unwrap();
    }
}

#[tokio::test]
async fn runtime_persists_restores_and_compacts_with_task_state() {
    let ws = Ws::new();
    ws.write("src/a.rs", &big_file("a"));
    ws.write("src/b.rs", &big_file("b"));
    let script = json!([
        {"toolCalls": [{"name": "plan", "arguments": {"objective": "Refactor a", "steps": ["Read a", "Change a"], "acceptance": ["builds"], "decision": "keep the public API"}}]},
        {"toolCalls": [{"name": "read", "arguments": {"path": "src/a.rs"}}]},
        {"toolCalls": [{"name": "read", "arguments": {"path": "src/b.rs"}}]},
        {"toolCalls": [{"name": "plan", "arguments": {"step": {"index": 1, "status": "completed"}, "issue": "b.rs duplicates a.rs"}}]},
        "Read both files.",
        "ok"
    ]);
    let agent_dir = ws.0.join("agent");
    let opts = RuntimeOptions {
        cwd: ws.0.clone(),
        agent_dir: Some(agent_dir.clone()),
        model: Some("scripted/scripted".into()),
        mode: Some(Mode::Yolo),
        provider_override: Some(Arc::new(
            ScriptedProvider::from_json(&script.to_string()).unwrap(),
        )),
        ..Default::default()
    };
    let mut rt = Runtime::new(opts.clone()).unwrap();
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let out = rt
        .prompt(
            vec![Content::text("refactor a")],
            &etx,
            &atx,
            &AbortSignal::new(),
        )
        .await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let path = rt.session_path().unwrap();
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(
        file.contains("\"type\":\"custom\"")
            && file.contains("\"customType\":\"ohmyfave.task_state\""),
        "Pi custom entry"
    );

    // Resume: the state comes back.
    let rt2 = Runtime::new(RuntimeOptions {
        session_path: Some(path.clone()),
        ..opts.clone()
    })
    .unwrap();
    let st = rt2.ctx.task.lock().unwrap().clone();
    assert_eq!(st.objective, "Refactor a");
    assert_eq!(
        st.steps[0].status,
        harness_agent::state::StepStatus::Completed
    );
    assert_eq!(st.decisions, ["keep the public API"]);
    assert!(st.files_read.contains("src/b.rs"));
    assert_eq!(rt2.ctx.todos.lock().unwrap().len(), 2);
    let stats = rt2.stats_json();
    assert!(
        stats["taskState"]
            .as_str()
            .unwrap()
            .contains("Plan 1/2 done; next: Change a"),
        "{stats}"
    );

    // Compaction keeps the structured state verbatim.
    let mut rt3 = Runtime::new(RuntimeOptions {
        session_path: Some(path),
        ..opts.clone()
    })
    .unwrap();
    let c = rt3
        .compact_now(None, &AbortSignal::new())
        .await
        .unwrap()
        .expect("compacted");
    assert!(c.summary.contains("<task-state>"), "{}", c.summary);
    assert!(
        c.summary.contains("Decisions:\n  - keep the public API"),
        "{}",
        c.summary
    );
    assert!(
        c.summary
            .contains("Open issues:\n  - #1 b.rs duplicates a.rs"),
        "{}",
        c.summary
    );
    let first = rt3.messages().first().unwrap().plain_text();
    assert!(
        first.contains("<task-state>"),
        "the summary message carries it"
    );

    // A new session starts with an empty state.
    let CommandResult::Clear = rt3.run_command("/new", &AbortSignal::new()).await.unwrap() else {
        panic!()
    };
    assert!(rt3.ctx.task.lock().unwrap().is_empty());
}
