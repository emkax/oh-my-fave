//! Subagents end to end: the `task` tool runs child agents with the
//! scripted provider and real tools in a temporary workspace.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use harness_agent::agent::{
    Agent, AgentConfig, AgentEvent, Approval, ApprovalSender, Queues, RunHandles, RunOutcome,
    auto_approver,
};
use harness_agent::permission::{Gate, Mode, RoleProfile};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::provider::{BoxFuture, Provider, ProviderRequest, Sink};
use harness_agent::runtime::{CommandResult, Runtime, RuntimeOptions};
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::subagent::builtin_agents;
use harness_agent::tools::task::{SubagentEnv, TaskTool};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{
    AbortSignal, AssistantMessage, Content, Message, ModelRegistry, ThinkingLevel,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Sends the main agent's requests to `main` and each subagent's requests to
/// the child script whose key appears in the subagent's prompt, so parallel
/// subagents get deterministic replies.
struct Routed {
    main: ScriptedProvider,
    children: HashMap<&'static str, ScriptedProvider>,
}

impl Provider for Routed {
    fn name(&self) -> &str {
        "scripted"
    }

    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, harness_agent::Result<AssistantMessage>> {
        if !req.system.contains("# Subagent") {
            return self.main.stream(req, sink, abort);
        }
        let first = req
            .messages
            .iter()
            .find_map(|m| match m {
                Message::User(_) => Some(m.plain_text()),
                _ => None,
            })
            .unwrap_or_default();
        let child = self
            .children
            .iter()
            .find(|(k, _)| first.contains(*k))
            .map(|(_, p)| p)
            .expect("no child script matches the subagent prompt");
        child.stream(req, sink, abort)
    }
}

fn routed(main: Value, children: &[(&'static str, Value)]) -> Arc<Routed> {
    Arc::new(Routed {
        main: ScriptedProvider::from_json(&main.to_string()).unwrap(),
        children: children
            .iter()
            .map(|(k, v)| (*k, ScriptedProvider::from_json(&v.to_string()).unwrap()))
            .collect(),
    })
}

struct Ws(PathBuf);

impl Ws {
    fn new(label: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "ohmyfave-sub-{label}-{}",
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
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn agent(ws: &Ws, provider: Arc<dyn Provider>, mode: Mode, role: Option<&str>) -> Agent {
    let mut tools = builtin_tools();
    tools.push(Arc::new(TaskTool::new(SubagentEnv::new(builtin_agents()))));
    Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "You are the main test agent.".into(),
            max_turns: 10,
            retry: RetrySettings {
                enabled: false,
                ..Default::default()
            },
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
        },
        provider,
        tools,
        ctx: ToolContext::new(&ws.0),
        gate: Arc::new(
            Gate::new(mode, &ws.0).with_role(role.map(|r| RoleProfile::builtin(r).unwrap())),
        ),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    }
}

async fn run(
    a: &Agent,
    approvals: mpsc::UnboundedSender<(String, ApprovalSender)>,
    abort: &AbortSignal,
) -> (RunOutcome, Vec<AgentEvent>) {
    let (etx, mut erx) = mpsc::unbounded_channel();
    let out = a
        .run(
            &[],
            vec![Content::text("go")],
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

fn task_results(out: &RunOutcome) -> Vec<(String, bool, Value)> {
    out.new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) if r.tool_name == "task" => Some((
                r.text(),
                r.is_error,
                r.details.clone().unwrap_or(Value::Null),
            )),
            _ => None,
        })
        .collect()
}

fn task(agent: &str, prompt: &str) -> Value {
    json!({"name": "task", "arguments": {"agent": agent, "description": "test", "prompt": prompt}})
}

#[tokio::test]
async fn explore_subagents_run_in_parallel_and_report_back() {
    let ws = Ws::new("parallel");
    ws.write("src/a.rs", "fn foo() {}\n");
    ws.write("src/b.rs", "fn bar() {}\n");
    let provider = routed(
        json!([{"toolCalls": [task("explore", "ALPHA: where is foo"), task("explore", "BETA: where is bar")]}, "Both found."]),
        &[
            (
                "ALPHA",
                json!([{"delayMs": 600, "text": "Searching.", "toolCalls": [{"name": "grep", "arguments": {"pattern": "fn foo"}}]}, "foo is at src/a.rs:1"]),
            ),
            (
                "BETA",
                json!([{"delayMs": 600, "toolCalls": [{"name": "read", "arguments": {"path": "src/b.rs"}}]}, "bar is at src/b.rs:1"]),
            ),
        ],
    );
    let a = agent(&ws, provider, Mode::Ask, None);
    let (tx, _t) = auto_approver(Approval::Deny);
    let start = Instant::now();
    let (out, events) = run(&a, tx, &AbortSignal::new()).await;
    let elapsed = start.elapsed();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(
        elapsed < Duration::from_millis(1100),
        "two 600 ms subagents in parallel took {elapsed:?}"
    );
    let results = task_results(&out);
    assert_eq!(results.len(), 2);
    assert!(
        results[0].0.starts_with("foo is at src/a.rs:1"),
        "{}",
        results[0].0
    );
    assert!(
        results[1].0.starts_with("bar is at src/b.rs:1"),
        "{}",
        results[1].0
    );
    for (text, is_error, details) in &results {
        assert!(!is_error);
        assert!(text.contains("[explore subagent: plan mode, 2 turns, 1 tool calls"));
        assert_eq!(details["subagent"]["mode"], "plan");
        assert_eq!(details["subagent"]["toolCalls"], 1);
        assert!(details["subagent"]["usage"]["output"].as_u64().unwrap() > 0);
    }
    // Child usage is added to the parent's run usage.
    let main_only: u64 = out
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(a.usage.output),
            _ => None,
        })
        .sum();
    assert!(out.usage.output > main_only);
    // Child tool calls stream into the task card; child events do not leak.
    let progress: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionUpdate { partial, .. } => Some(partial.as_str()),
            _ => None,
        })
        .collect();
    assert!(progress.contains("→ grep"), "{progress}");
    assert!(progress.contains("→ read src/b.rs"), "{progress}");
    assert!(progress.contains("Searching."), "{progress}");
    let settled = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::AgentSettled { .. }))
        .count();
    assert_eq!(
        settled, 1,
        "only the parent's agent_settled reaches the caller"
    );
}

#[tokio::test]
async fn explore_cannot_change_anything_even_under_yolo() {
    let ws = Ws::new("explore-ro");
    let provider = routed(
        json!([{"toolCalls": [task("explore", "RO: try to write")]}, "ok"]),
        &[(
            "RO",
            json!([
                {"toolCalls": [
                    {"name": "write", "arguments": {"path": "x.txt", "content": "1"}},
                    {"name": "bash", "arguments": {"command": "touch y.txt"}},
                    {"name": "task", "arguments": {"prompt": "nested"}}
                ]},
                "I could not change anything."
            ]),
        )],
    );
    let a = agent(&ws, provider, Mode::Yolo, None);
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, tx, &AbortSignal::new()).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(!ws.0.join("x.txt").exists());
    assert!(!ws.0.join("y.txt").exists());
    let (_, _, details) = &task_results(&out)[0];
    let calls = details["subagent"]["transcript"].as_array().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|c| c["isError"] == true), "{calls:?}");
    assert_eq!(details["subagent"]["mode"], "plan");
}

#[tokio::test]
async fn general_inherits_role_and_asks_through_the_parent() {
    let ws = Ws::new("role");
    let provider = routed(
        json!([{"toolCalls": [task("general", "GEN: add files")]}, "done"]),
        &[(
            "GEN",
            json!([
                {"toolCalls": [{"name": "write", "arguments": {"path": "server/a.rs", "content": "ok"}}]},
                {"toolCalls": [{"name": "write", "arguments": {"path": "web/x.ts", "content": "no"}}]},
                "Wrote server/a.rs; web/x.ts is outside my role."
            ]),
        )],
    );
    let a = agent(&ws, provider, Mode::Ask, Some("back-end"));
    let (atx, mut arx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
    let answers = tokio::spawn(async move {
        let mut n = 0;
        while let Some((_, reply)) = arx.recv().await {
            n += 1;
            let _ = reply.send(Approval::Once);
        }
        n
    });
    let (out, events) = run(&a, atx, &AbortSignal::new()).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        std::fs::read_to_string(ws.0.join("server/a.rs")).unwrap(),
        "ok"
    );
    assert!(
        !ws.0.join("web/x.ts").exists(),
        "role scope applies inside the subagent"
    );
    assert_eq!(answers.await.unwrap(), 1, "one ask, for the in-scope write");
    let req = events.iter().find_map(|e| match e {
        AgentEvent::PermissionRequest { summary, call, .. } => {
            Some((summary.clone(), call.name.clone()))
        }
        _ => None,
    });
    let (summary, tool) = req.expect("the child's permission request reached the parent");
    assert!(
        summary.starts_with("general subagent: server/a.rs"),
        "{summary}"
    );
    assert_eq!(tool, "write");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::PermissionResolved { approved: true, .. }))
    );
    let (_, _, details) = &task_results(&out)[0];
    assert_eq!(details["subagent"]["role"], "back-end");
}

#[tokio::test]
async fn delegation_rules_are_enforced() {
    let ws = Ws::new("rules");
    // A specialist cannot start another role.
    let provider = routed(
        json!([{"toolCalls": [task("front-end", "FE: build ui")]}, "ok"]),
        &[("FE", json!(["should not run"]))],
    );
    let a = agent(&ws, provider, Mode::Yolo, Some("back-end"));
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, tx, &AbortSignal::new()).await;
    let (text, is_error, _) = &task_results(&out)[0];
    assert!(is_error);
    assert!(text.contains("cannot start a front-end subagent"), "{text}");

    // God Mode delegates to a specialist, which gets that role's scope.
    let provider = routed(
        json!([{"toolCalls": [task("front-end", "FE2: build ui")]}, "ok"]),
        &[(
            "FE2",
            json!([
                {"toolCalls": [
                    {"name": "write", "arguments": {"path": "web/app.ts", "content": "ui"}},
                    {"name": "write", "arguments": {"path": "server/x.rs", "content": "no"}}
                ]},
                "done"
            ]),
        )],
    );
    let a = agent(&ws, provider, Mode::AutoEdit, Some("god-mode"));
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, tx, &AbortSignal::new()).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        std::fs::read_to_string(ws.0.join("web/app.ts")).unwrap(),
        "ui"
    );
    assert!(!ws.0.join("server/x.rs").exists());
    let (_, is_error, details) = &task_results(&out)[0];
    assert!(!is_error);
    assert_eq!(details["subagent"]["role"], "front-end");
    assert_eq!(details["subagent"]["mode"], "auto-edit");

    // Unknown agents are reported with the list of valid ones.
    let provider = routed(json!([{"toolCalls": [task("nope", "X")]}, "ok"]), &[]);
    let a = agent(&ws, provider, Mode::Ask, None);
    let (tx, _t) = auto_approver(Approval::Once);
    let (out, _) = run(&a, tx, &AbortSignal::new()).await;
    let (text, is_error, _) = &task_results(&out)[0];
    // The schema's enum of agent names rejects it before the tool runs.
    assert!(*is_error, "{text}");
    assert!(
        text.starts_with("Error [invalid_arguments]: 'agent' must be one of explore, general"),
        "{text}"
    );
}

#[tokio::test]
async fn abort_stops_a_running_subagent() {
    let ws = Ws::new("abort");
    let provider = routed(
        json!([{"toolCalls": [task("general", "SLOW: think")]}, "never"]),
        &[("SLOW", json!([{"delayMs": 10000, "text": "late"}]))],
    );
    let a = agent(&ws, provider, Mode::Ask, None);
    let (tx, _t) = auto_approver(Approval::Once);
    let abort = AbortSignal::new();
    let a2 = abort.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        a2.abort();
    });
    let start = Instant::now();
    let (out, _) = run(&a, tx, &abort).await;
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(out.aborted);
    let (text, is_error, _) = &task_results(&out)[0];
    assert!(is_error);
    assert!(text.contains("stopped by the user"), "{text}");
}

#[tokio::test]
async fn runtime_registers_task_lists_agents_and_respects_settings() {
    let base =
        std::env::temp_dir().join(format!("ohmyfave-sub-rt-{}", uuid::Uuid::new_v4().simple()));
    let cwd = base.join("project");
    let agent_dir = base.join("agent");
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    std::fs::create_dir_all(cwd.join(".ohmyfave/agents")).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        cwd.join(".ohmyfave/agents/reviewer-bot.md"),
        "---\ndescription: Reviews diffs\ntools: read, grep\nmode: plan\n---\nReview carefully.",
    )
    .unwrap();
    std::fs::write(
        cwd.join(".ohmyfave/agents/bad.md"),
        "---\nmode: wild\n---\n",
    )
    .unwrap();
    let cwd = std::fs::canonicalize(cwd).unwrap();
    let script = json!([
        {"toolCalls": [{"name": "task", "arguments": {"agent": "reviewer-bot", "prompt": "review it"}}]},
        "Looks good.",
        "Review done."
    ]);
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let opts = RuntimeOptions {
        cwd: cwd.clone(),
        agent_dir: Some(agent_dir.clone()),
        model: Some("scripted/scripted".into()),
        mode: Some(Mode::Ask),
        provider_override: Some(provider.clone()),
        ..Default::default()
    };
    let mut rt = Runtime::new(opts.clone()).unwrap();
    assert!(rt.subagents_enabled());
    assert!(rt.system_prompt.contains("- task: Start a subagent"));
    let CommandResult::Info(list) = rt
        .run_command("/agents", &AbortSignal::new())
        .await
        .unwrap()
    else {
        panic!("expected info");
    };
    assert!(
        list.contains("explore") && list.contains("reviewer-bot"),
        "{list}"
    );
    assert!(
        list.contains("bad.md"),
        "skipped files are reported: {list}"
    );

    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let out = rt
        .prompt(vec![Content::text("go")], &etx, &atx, &AbortSignal::new())
        .await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let sub = out
        .new_messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_name == "task" => r.details.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(sub["subagent"]["agent"], "reviewer-bot");
    assert_eq!(sub["subagent"]["mode"], "plan");
    // Main turn, the subagent's turn, then the main agent's final turn.
    assert_eq!(provider.requests().len(), 3);
    let usage_after_run = rt.usage;
    // Usage survives a reload because it is stored in the tool result details.
    let path = rt.session_path().unwrap();
    let rt2 = Runtime::new(RuntimeOptions {
        session_path: Some(path),
        ..opts.clone()
    })
    .unwrap();
    assert_eq!(rt2.usage.output, usage_after_run.output);

    // --tools and settings can turn subagents off.
    let rt3 = Runtime::new(RuntimeOptions {
        tools: Some(vec!["read".into()]),
        no_session: true,
        ..opts.clone()
    })
    .unwrap();
    assert!(!rt3.subagents_enabled());
    std::fs::write(
        agent_dir.join("settings.json"),
        r#"{"subagents":{"enabled":false}}"#,
    )
    .unwrap();
    let rt4 = Runtime::new(RuntimeOptions {
        no_session: true,
        ..opts
    })
    .unwrap();
    assert!(!rt4.subagents_enabled());
    assert!(!rt4.system_prompt.contains("- task:"));
    let _ = std::fs::remove_dir_all(base);
}

#[tokio::test]
async fn background_jobs_are_listed_and_stopped_by_new_session() {
    let base = std::env::temp_dir().join(format!(
        "ohmyfave-sub-jobs-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let cwd = base.join("project");
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    let cwd = std::fs::canonicalize(cwd).unwrap();
    let marker = cwd.join("late.txt");
    let script = json!([
        {"toolCalls": [{"name": "bash", "arguments": {"command": "sleep 1; touch late.txt", "background": true}}]},
        "started"
    ]);
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let mut rt = Runtime::new(RuntimeOptions {
        cwd: cwd.clone(),
        agent_dir: Some(base.join("agent")),
        model: Some("scripted/scripted".into()),
        mode: Some(Mode::Yolo),
        provider_override: Some(provider),
        no_session: true,
        ..Default::default()
    })
    .unwrap();
    assert!(
        rt.system_prompt
            .contains("- jobs(action: list|output|wait|kill"),
        "jobs is listed as a deferred tool: {}",
        rt.system_prompt
    );
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let out = rt
        .prompt(
            vec![Content::text("start it")],
            &etx,
            &atx,
            &AbortSignal::new(),
        )
        .await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let CommandResult::Info(list) = rt.run_command("/jobs", &AbortSignal::new()).await.unwrap()
    else {
        panic!("expected info");
    };
    assert!(
        list.contains("running") && list.contains("sleep 1; touch late.txt"),
        "{list}"
    );
    rt.run_command("/new", &AbortSignal::new()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(!marker.exists(), "/new stopped the previous session's job");
    let CommandResult::Info(list) = rt.run_command("/jobs", &AbortSignal::new()).await.unwrap()
    else {
        panic!("expected info");
    };
    assert_eq!(list, "No background jobs.");
    let _ = std::fs::remove_dir_all(base);
}
