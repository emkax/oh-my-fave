//! End-to-end agent loop tests with the scripted provider and real tools
//! in a temporary workspace.

use std::sync::Arc;
use std::time::{Duration, Instant};

use harness_agent::agent::{
    Agent, AgentConfig, AgentEvent, Approval, ApprovalSender, Queues, RunHandles, RunOutcome,
    auto_approver,
};
use harness_agent::permission::{Gate, Mode, RoleProfile};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);

impl Ws {
    fn new(label: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "ohmyfave-loop-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(p).unwrap())
    }
    fn write(&self, rel: &str, s: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.0.join(rel)).unwrap()
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn agent(ws: &Ws, script: &str, mode: Mode, max_turns: u32) -> (Agent, Arc<ScriptedProvider>) {
    let provider = Arc::new(ScriptedProvider::from_json(script).unwrap());
    let model = ModelRegistry::default().find("scripted/scripted").unwrap();
    let a = Agent {
        config: AgentConfig {
            model,
            thinking: ThinkingLevel::Off,
            system_prompt: "You are a test agent.".into(),
            max_turns,
            retry: RetrySettings {
                enabled: true,
                max_retries: 2,
                base_delay_ms: 10,
                max_delay_ms: 50,
            },
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
        },
        provider: provider.clone(),
        tools: builtin_tools(),
        ctx: ToolContext::new(&ws.0),
        gate: Arc::new(Gate::new(mode, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    };
    (a, provider)
}

async fn run(
    a: &Agent,
    prompt: &str,
    approvals: mpsc::UnboundedSender<(String, ApprovalSender)>,
    abort: &AbortSignal,
) -> (RunOutcome, Vec<AgentEvent>) {
    let (etx, mut erx) = mpsc::unbounded_channel();
    let out = a
        .run(
            &[],
            vec![Content::text(prompt)],
            RunHandles {
                events: &etx,
                approvals: &approvals,
                abort,
            },
        )
        .await;
    drop(etx);
    let mut events = Vec::new();
    while let Some(e) = erx.recv().await {
        events.push(e);
    }
    (out, events)
}

fn types(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .map(|e| e.to_json()["type"].as_str().unwrap().to_string())
        .filter(|t| t != "message_update")
        .collect()
}

#[tokio::test]
async fn reads_then_edits_a_file_and_finishes_with_pi_event_sequence() {
    let ws = Ws::new("edit");
    ws.write(
        "src/lib.rs",
        "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n",
    );
    let script = json!([
        {"text": "Let me look.", "toolCalls": [{"name": "read", "arguments": {"path": "src/lib.rs"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "src/lib.rs", "oldText": "    a - b", "newText": "    a + b"}}]},
        "Fixed: add now adds."
    ])
    .to_string();
    let (a, provider) = agent(&ws, &script, Mode::AutoEdit, 10);
    let (tx, _t) = auto_approver(Approval::Deny);
    let (out, events) = run(&a, "fix add", tx, &AbortSignal::new()).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.turns, 3);
    assert_eq!(
        ws.read("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n"
    );
    let last = out.new_messages.last().unwrap();
    assert_eq!(last.plain_text(), "Fixed: add now adds.");
    let t = types(&events);
    assert_eq!(t.first().map(String::as_str), Some("agent_start"));
    assert_eq!(&t[t.len() - 2..], ["agent_end", "agent_settled"]);
    assert_eq!(t.iter().filter(|x| *x == "turn_start").count(), 3);
    assert_eq!(t.iter().filter(|x| *x == "tool_execution_end").count(), 2);
    // The model saw the read result before deciding to edit.
    let second_request = &provider.requests()[1];
    let saw = second_request
        .iter()
        .any(|m| matches!(m, Message::ToolResult(r) if r.text().contains("2\t    a - b")));
    assert!(saw);
    let edit_end = events.iter().find_map(|e| match e {
        AgentEvent::ToolExecutionEnd { result, .. } if result.tool_name == "edit" => {
            Some(result.clone())
        }
        _ => None,
    });
    assert!(
        edit_end.unwrap().details.unwrap()["diff"]
            .as_str()
            .unwrap()
            .contains("+    a + b")
    );
}

#[tokio::test]
async fn consecutive_read_only_calls_run_in_parallel() {
    use harness_agent::provider::BoxFuture;
    use harness_agent::tools::{Progress, Tool, ToolKind, ToolOutput};

    /// A read-only tool that takes 500 ms, to make parallelism measurable.
    struct SlowRead;
    impl Tool for SlowRead {
        fn name(&self) -> &'static str {
            "slow_read"
        }
        fn description(&self) -> String {
            "test".into()
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn kind(&self) -> ToolKind {
            ToolKind::Read
        }
        fn summary(&self, _: &Value) -> String {
            "slow".into()
        }
        fn execute<'a>(
            &'a self,
            args: Value,
            _: &'a ToolContext,
            _: &'a AbortSignal,
            _: Progress<'a>,
        ) -> BoxFuture<'a, ToolOutput> {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                ToolOutput::text(format!("slow {}", args["n"]))
            })
        }
    }

    let ws = Ws::new("parallel");
    let reads: Vec<Value> = (0..4)
        .map(|i| json!({"name": "slow_read", "arguments": {"n": i}}))
        .collect();
    let script = json!([{"toolCalls": reads}, "done"]).to_string();
    let (mut a, _) = agent(&ws, &script, Mode::Yolo, 10);
    a.tools.push(Arc::new(SlowRead));
    let (tx, _t) = auto_approver(Approval::Once);
    let start = Instant::now();
    let (out, _) = run(&a, "go", tx, &AbortSignal::new()).await;
    let elapsed = start.elapsed();
    assert!(out.error.is_none());
    assert!(
        elapsed < Duration::from_millis(1500),
        "four 500 ms reads in parallel took {elapsed:?} (sequential would be 2 s)"
    );
    let texts: Vec<String> = out
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some(r.text()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        ["slow 0", "slow 1", "slow 2", "slow 3"],
        "results keep call order"
    );
}

#[tokio::test]
async fn mutating_calls_run_one_at_a_time_in_order() {
    let ws = Ws::new("sequential");
    let calls: Vec<Value> = (0..4)
        .map(|i| json!({"name": "bash", "arguments": {"command": format!("sleep 0.4; echo r{i}")}}))
        .collect();
    let script = json!([{"toolCalls": calls}, "done"]).to_string();
    let (a, _) = agent(&ws, &script, Mode::Yolo, 10);
    let (tx, _t) = auto_approver(Approval::Once);
    let start = Instant::now();
    let (out, events) = run(&a, "go", tx, &AbortSignal::new()).await;
    assert!(out.error.is_none());
    let order: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd { result, .. } if result.tool_name == "bash" => {
                Some(result.text().lines().next().unwrap_or("").to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(order, ["r0", "r1", "r2", "r3"]);
    assert!(
        start.elapsed() >= Duration::from_millis(1500),
        "four sequential 0.4 s commands"
    );
}

#[tokio::test]
async fn permission_ask_deny_and_always_rules() {
    let ws = Ws::new("perm");
    let script = json!([
        {"toolCalls": [{"name": "write", "arguments": {"path": "a.txt", "content": "1"}}]},
        {"toolCalls": [{"name": "write", "arguments": {"path": "b.txt", "content": "2"}}]},
        {"toolCalls": [{"name": "write", "arguments": {"path": "c.txt", "content": "3"}}]},
        "ok"
    ])
    .to_string();
    let (a, _) = agent(&ws, &script, Mode::Ask, 10);
    let (atx, mut arx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
    let answers = tokio::spawn(async move {
        let mut n = 0;
        while let Some((_, reply)) = arx.recv().await {
            n += 1;
            let _ = reply.send(if n == 1 {
                Approval::Deny
            } else {
                Approval::Always
            });
        }
        n
    });
    let (out, events) = run(&a, "write files", atx, &AbortSignal::new()).await;
    assert!(out.error.is_none());
    assert!(!ws.0.join("a.txt").exists(), "denied write did not happen");
    assert_eq!(ws.read("b.txt"), "2");
    assert_eq!(
        ws.read("c.txt"),
        "3",
        "the saved rule allowed the third write without asking"
    );
    assert_eq!(answers.await.unwrap(), 2, "asked twice: deny, then always");
    let req = events.iter().find_map(|e| match e {
        AgentEvent::PermissionRequest {
            preview,
            suggested_rule,
            ..
        } => Some((preview.clone(), suggested_rule.clone())),
        _ => None,
    });
    let (preview, rule) = req.unwrap();
    assert!(
        preview.unwrap().contains("+1"),
        "approval shows the diff before the change"
    );
    assert_eq!(rule, "write(**)");
    let denied = out.new_messages.iter().find_map(|m| match m {
        Message::ToolResult(r) if r.is_error => Some(r.text()),
        _ => None,
    });
    assert!(denied.unwrap().contains("declined"));
}

#[tokio::test]
async fn hard_denies_and_role_scopes_reach_the_model_as_errors() {
    let ws = Ws::new("deny");
    ws.write("server/app.rs", "");
    let script = json!([
        {"toolCalls": [
            {"name": "bash", "arguments": {"command": "rm -rf ~"}},
            {"name": "write", "arguments": {"path": "web/x.tsx", "content": ""}},
            {"name": "nope", "arguments": {}}
        ]},
        "understood"
    ])
    .to_string();
    let (mut a, _) = agent(&ws, &script, Mode::Yolo, 10);
    a.gate = Arc::new(Gate::new(Mode::Yolo, &ws.0).with_role(RoleProfile::builtin("back-end")));
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, "go", tx, &AbortSignal::new()).await;
    let errors: Vec<String> = out
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) if r.is_error => Some(r.text()),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 3);
    assert!(errors[0].contains("Permission denied: blocked"));
    assert!(errors[1].contains("role back-end may only write"));
    assert!(
        errors[2].starts_with("Error [unknown_tool]: unknown tool 'nope'"),
        "{}",
        errors[2]
    );
    assert!(!ws.0.join("web").exists());
}

#[tokio::test]
async fn steering_is_injected_between_turns_and_follow_ups_run_after() {
    let ws = Ws::new("queue");
    let script = json!([
        {"toolCalls": [{"name": "ls", "arguments": {}}], "delayMs": 50},
        "turn two",
        "follow-up answer"
    ])
    .to_string();
    let (a, provider) = agent(&ws, &script, Mode::Yolo, 10);
    a.queues
        .steering
        .lock()
        .unwrap()
        .push_back("also check README".into());
    a.queues
        .follow_up
        .lock()
        .unwrap()
        .push_back("now summarize".into());
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, "start", tx, &AbortSignal::new()).await;
    assert!(out.error.is_none());
    let users: Vec<String> = out
        .new_messages
        .iter()
        .filter(|m| m.role() == "user")
        .map(Message::plain_text)
        .collect();
    assert_eq!(users, ["start", "also check README", "now summarize"]);
    let reqs = provider.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(
        reqs[1].last().unwrap().plain_text(),
        "also check README",
        "steering arrives right after the tool result"
    );
    assert_eq!(reqs[2].last().unwrap().plain_text(), "now summarize");
}

#[tokio::test]
async fn retries_transient_errors_then_succeeds() {
    let ws = Ws::new("retry");
    let script = json!([{"error": {"kind": "overloaded", "message": "529"}}, {"error": {"kind": "rate_limit", "message": "429"}}, "finally"]).to_string();
    let (a, _) = agent(&ws, &script, Mode::Ask, 10);
    let (tx, _t) = auto_approver(Approval::Deny);
    let (out, events) = run(&a, "hi", tx, &AbortSignal::new()).await;
    assert!(out.error.is_none());
    assert_eq!(out.new_messages.last().unwrap().plain_text(), "finally");
    assert_eq!(
        types(&events)
            .iter()
            .filter(|t| *t == "auto_retry_start")
            .count(),
        2
    );
    let script = json!([{"error": {"kind": "auth", "message": "bad key"}}]).to_string();
    let (a, _) = agent(&ws, &script, Mode::Ask, 10);
    let (tx, _t) = auto_approver(Approval::Deny);
    let (out, _) = run(&a, "hi", tx, &AbortSignal::new()).await;
    assert!(
        out.error.unwrap().contains("bad key"),
        "auth errors are not retried"
    );
}

#[tokio::test]
async fn abort_stops_a_running_command_and_settles() {
    let ws = Ws::new("abort");
    let script =
        json!([{"toolCalls": [{"name": "bash", "arguments": {"command": "sleep 30"}}]}, "never"])
            .to_string();
    let (a, provider) = agent(&ws, &script, Mode::Yolo, 10);
    let abort = AbortSignal::new();
    let trigger = abort.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        trigger.abort();
    });
    let (tx, _t) = auto_approver(Approval::Once);
    let start = Instant::now();
    let (out, events) = run(&a, "go", tx, &abort).await;
    assert!(out.aborted);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(provider.remaining(), 1, "no model call after abort");
    assert!(matches!(
        events.last(),
        Some(AgentEvent::AgentSettled { aborted: true })
    ));
}

#[tokio::test]
async fn max_turns_stops_runaway_loops() {
    let ws = Ws::new("turns");
    let script = json!(
        (0..10)
            .map(|_| json!({"toolCalls": [{"name": "ls", "arguments": {}}]}))
            .collect::<Vec<_>>()
    )
    .to_string();
    let (a, _) = agent(&ws, &script, Mode::Yolo, 3);
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, "loop", tx, &AbortSignal::new()).await;
    assert_eq!(out.turns, 3);
    assert!(out.error.unwrap().contains("max_turns"));
}
