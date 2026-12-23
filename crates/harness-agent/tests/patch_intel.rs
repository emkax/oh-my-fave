//! Patch intelligence and adaptive planning through the agent loop, with a
//! scripted model: every file change is journaled and can be undone; a
//! change that reformats a file gets a format note; an edit scoped to a
//! symbol only touches that symbol; the plan is told when the evidence no
//! longer matches it; `/undo` reverts from the runtime.

use std::sync::Arc;

use harness_agent::agent::{
    Agent, AgentConfig, Approval, Queues, RunHandles, RunOutcome, auto_approver,
};
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);
impl Ws {
    fn new(files: &[(&str, &str)]) -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-patch-{}", uuid::Uuid::new_v4().simple()));
        for (rel, text) in files {
            let f = p.join(rel);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, text).unwrap();
        }
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(p).unwrap())
    }
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.0.join(rel)).unwrap_or_default()
    }
}
impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn agent(ws: &Ws, script: Value) -> Agent {
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let mut ctx = ToolContext::new(&ws.0);
    ctx.context = Arc::new(harness_agent::budget::ContextSettings {
        recite_every: 0,
        ..Default::default()
    });
    Agent {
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
        gate: Arc::new(Gate::new(Mode::Yolo, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    }
}

async fn run(agent: &Agent) -> RunOutcome {
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    agent
        .run(
            &[],
            vec![Content::text("go")],
            RunHandles {
                events: &etx,
                approvals: &atx,
                abort: &AbortSignal::new(),
            },
        )
        .await
}

fn results(out: &RunOutcome) -> Vec<(String, String, bool, Option<Value>)> {
    out.new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => {
                Some((r.tool_name.clone(), r.text(), r.is_error, r.details.clone()))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn changes_are_journaled_reviewed_and_undone_newest_first() {
    let original: String = (0..45).map(|i| format!("fn f{i}() {{ x(); }}\n")).collect();
    let crlf = "one\r\ntwo\r\n";
    let ws = Ws::new(&[("lib.rs", &original), ("win.txt", crlf)]);
    // A whole-file rewrite that only changes spacing, an LF rewrite of a
    // CRLF file, then two undos.
    let reformatted: String = (0..45)
        .map(|i| format!("fn f{i}() {{  x();  }}\n"))
        .collect();
    let script = json!([
        {"toolCalls": [{"name": "read", "arguments": {"path": "lib.rs"}}, {"name": "read", "arguments": {"path": "win.txt"}}]},
        {"toolCalls": [{"name": "write", "arguments": {"path": "lib.rs", "content": reformatted}}]},
        {"toolCalls": [{"name": "write", "arguments": {"path": "win.txt", "content": "one\ntwo\nthree\n"}}]},
        {"toolCalls": [{"name": "undo", "arguments": {}}]},
        {"toolCalls": [{"name": "undo", "arguments": {}}]},
        {"toolCalls": [{"name": "undo", "arguments": {}}]},
        "done"
    ]);
    let a = agent(&ws, script);
    let out = run(&a).await;
    let r = results(&out);
    let (_, w1, _, d1) = &r[2];
    assert!(w1.contains("Format check: lib.rs:"), "{w1}");
    assert!(w1.contains("changed only in whitespace"), "{w1}");
    assert!(w1.contains("prefer a minimal edit"), "{w1}");
    assert_eq!(d1.as_ref().unwrap()["change"], 1, "journal id in details");
    let (_, w2, _, _) = &r[3];
    assert!(w2.contains("line endings changed from CRLF to LF"), "{w2}");

    let (_, u1, err1, _) = &r[4];
    assert!(
        !err1 && u1.contains("Undid change #2 (write win.txt (3 lines))"),
        "{u1}"
    );
    assert_eq!(ws.read("win.txt"), crlf);
    let (_, u2, _, _) = &r[5];
    assert!(
        u2.contains("Undid change #1") && u2.contains("No earlier changes remain"),
        "{u2}"
    );
    assert_eq!(ws.read("lib.rs"), original);
    let (_, u3, err3, _) = &r[6];
    assert!(*err3 && u3.contains("Nothing to undo"), "{u3}");
    // Undo counts as a change: verification evidence from before is stale.
    let st = a.ctx.task.lock().unwrap();
    assert_eq!(st.edit_count, 4, "two writes and two undos");
}

#[tokio::test]
async fn symbol_scoped_edit_touches_only_that_definition() {
    let src = "pub fn parse(s: &str) -> i32 {\n    s.len() as i32\n}\n\npub fn render(s: &str) -> i32 {\n    s.len() as i32\n}\n";
    let ws = Ws::new(&[("src/lib.rs", src)]);
    let script = json!([
        {"toolCalls": [{"name": "read", "arguments": {"path": "src/lib.rs"}}]},
        // Ambiguous without a symbol.
        {"toolCalls": [{"name": "edit", "arguments": {"path": "src/lib.rs", "oldText": "s.len() as i32", "newText": "s.trim().len() as i32"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "src/lib.rs", "symbol": "parse", "oldText": "s.len() as i32", "newText": "s.trim().len() as i32"}}]},
        "done"
    ]);
    let out = run(&agent(&ws, script)).await;
    let r = results(&out);
    assert!(r[1].2 && r[1].1.contains("matches 2 times"), "{}", r[1].1);
    assert!(!r[2].2, "{}", r[2].1);
    assert!(
        r[2].1.contains("scoped to function parse (lines 1-3)"),
        "{}",
        r[2].1
    );
    assert_eq!(
        ws.read("src/lib.rs"),
        src.replacen("s.len() as i32", "s.trim().len() as i32", 1)
    );
}

#[tokio::test]
async fn plan_check_reports_drift_once() {
    let ws = Ws::new(&[("a.rs", "fn a() {}\n")]);
    let script = json!([
        {"toolCalls": [{"name": "plan", "arguments": {"objective": "x", "steps": ["Edit `a` in a.rs", "Run cargo test"]}}]},
        {"toolCalls": [{"name": "read", "arguments": {"path": "a.rs"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "a.rs", "oldText": "fn a() {}", "newText": "fn a() { 1; }"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "a.rs", "oldText": "fn a() { 1; }", "newText": "fn a() { 2; }"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "a.rs", "oldText": "fn a() { 2; }", "newText": "fn a() { 3; }"}}]},
        "done"
    ]);
    let out = run(&agent(&ws, script)).await;
    let checks: Vec<String> = results(&out)
        .into_iter()
        .filter(|r| r.1.contains("<plan-check>"))
        .map(|r| r.1)
        .collect();
    assert_eq!(checks.len(), 1, "reported once per situation: {checks:?}");
    assert!(
        checks[0].contains("no plan step is in progress"),
        "{}",
        checks[0]
    );
}

#[tokio::test]
async fn runtime_undo_command_reverts_and_lists() {
    use harness_agent::runtime::{CommandResult, Runtime, RuntimeOptions};
    let ws = Ws::new(&[("a.txt", "before\n")]);
    let home = Ws::new(&[]);
    let mut rt = Runtime::new(RuntimeOptions {
        cwd: ws.0.clone(),
        agent_dir: Some(home.0.clone()),
        model: Some("scripted/scripted".into()),
        no_session: true,
        no_project_config: true,
        no_context_files: true,
        ..Default::default()
    })
    .unwrap();
    let info = |r: harness_agent::Result<CommandResult>| match r.unwrap() {
        CommandResult::Info(s) => s,
        other => panic!("{other:?}"),
    };
    let abort = AbortSignal::new();
    assert!(info(rt.run_command("/undo", &abort).await).contains("Nothing to undo"));
    let path = ws.0.join("a.txt");
    let snap = harness_agent::patch_intel::snapshot(std::slice::from_ref(&path));
    std::fs::write(&path, "after\n").unwrap();
    rt.ctx.journal.lock().unwrap().record("edit", "a.txt", snap);
    assert!(info(rt.run_command("/undo list", &abort).await).contains("#1 edit a.txt — a.txt"));
    let msg = info(rt.run_command("/undo", &abort).await);
    assert!(
        msg.contains("Undid change #1") && msg.contains("read these files again"),
        "{msg}"
    );
    assert_eq!(ws.read("a.txt"), "before\n");
    let st = rt.ctx.task.lock().unwrap();
    assert!(
        st.decisions
            .iter()
            .any(|d| d.contains("reverted change #1")),
        "{:?}",
        st.decisions
    );
}
