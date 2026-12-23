//! Model routing through the agent loop and the runtime, with scripted
//! providers standing in for real ones: a simple edit goes to the fast
//! model and escalates after failures; a failing provider falls back and
//! is skipped once its circuit is open; the reviewer subagent runs on a
//! different model from the author; a spent session budget refuses the
//! next run; compaction uses the summarize route; `/router` reports it all.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use harness_agent::agent::{
    Agent, AgentConfig, AgentEvent, Approval, Queues, RunHandles, RunOutcome, auto_approver,
};
use harness_agent::error::AgentError;
use harness_agent::model::{Api, ModelCost, ModelInfo};
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::provider::{BoxFuture, Provider, ProviderRequest, Sink};
use harness_agent::router::{ModelFactory, Profile, Router, RouterSettings, spec_of};
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::stop::StopSettings;
use harness_agent::subagent::builtin_agents;
use harness_agent::tools::task::{SubagentEnv, TaskTool};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{AbortSignal, AssistantMessage, Content, Message, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);
impl Ws {
    fn new() -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-router-{}", uuid::Uuid::new_v4().simple()));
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

fn model(spec: &str, input_price: f64) -> ModelInfo {
    let (p, id) = spec.split_once('/').unwrap();
    ModelInfo {
        id: id.into(),
        name: id.into(),
        api: Api::Scripted,
        provider: p.into(),
        base_url: String::new(),
        reasoning: false,
        input: vec!["text".into()],
        context_window: 128_000,
        max_tokens: 4096,
        cost: ModelCost {
            input: input_price,
            ..Default::default()
        },
    }
}

/// One scripted provider per model, served by the router's factory.
struct Fleet {
    providers: HashMap<String, Arc<ScriptedProvider>>,
}

impl Fleet {
    fn new(scripts: &[(&str, Value)]) -> Self {
        Self {
            providers: scripts
                .iter()
                .map(|(spec, script)| {
                    (
                        spec.to_string(),
                        Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap()),
                    )
                })
                .collect(),
        }
    }

    fn requests(&self, spec: &str) -> usize {
        self.providers[spec].requests().len()
    }

    fn router(&self, settings: RouterSettings) -> Arc<Router> {
        let map: HashMap<String, Arc<dyn Provider>> = self
            .providers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone() as Arc<dyn Provider>))
            .collect();
        let factory: ModelFactory = Arc::new(move |spec: &str| {
            let p = map
                .get(spec)
                .cloned()
                .ok_or_else(|| AgentError::Config(format!("no credentials for {spec}")))?;
            Ok((model(spec, 0.0), p))
        });
        Arc::new(Router::new(settings, Some(factory), Vec::new(), Vec::new()))
    }

    fn agent(&self, ws: &Ws, current: &str, router: Arc<Router>, stop: StopSettings) -> Agent {
        let mut ctx = ToolContext::new(&ws.0);
        ctx.router = router;
        ctx.stop = Arc::new(stop);
        let mut tools = builtin_tools();
        tools.push(Arc::new(TaskTool::new(SubagentEnv::new(builtin_agents()))));
        Agent {
            config: AgentConfig {
                model: model(current, 0.0),
                thinking: ThinkingLevel::Off,
                system_prompt: "test".into(),
                max_turns: 20,
                retry: RetrySettings {
                    enabled: true,
                    max_retries: 2,
                    base_delay_ms: 1,
                    max_delay_ms: 2,
                },
                steering_mode: QueueMode::OneAtATime,
                follow_up_mode: QueueMode::OneAtATime,
            },
            provider: self.providers[current].clone(),
            tools,
            ctx,
            gate: Arc::new(Gate::new(Mode::Yolo, &ws.0)),
            queues: Arc::new(Queues::default()),
            before_request: None,
            on_message: None,
        }
    }
}

async fn run(agent: &Agent, prompt: &str) -> (RunOutcome, Vec<AgentEvent>) {
    let (etx, mut erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let out = agent
        .run(
            &[],
            vec![Content::text(prompt)],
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
    (out, events)
}

fn models_used(out: &RunOutcome) -> Vec<String> {
    out.new_messages
        .iter()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(format!("{}/{}", a.provider, a.model)),
            _ => None,
        })
        .collect()
}

fn notices(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Notice { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn settings(profiles: &[(Profile, &[&str])]) -> RouterSettings {
    let mut s = RouterSettings::default();
    for (p, list) in profiles {
        s.profiles
            .insert(*p, list.iter().map(|x| x.to_string()).collect());
    }
    s
}

#[tokio::test]
async fn simple_edit_uses_the_fast_model_and_escalates_after_failures() {
    let ws = Ws::new();
    let bad = |n: u32| json!({"toolCalls": [{"name": "edit", "arguments": {"path": "a.rs", "oldText": format!("missing {n}"), "newText": "x"}}]});
    let fleet = Fleet::new(&[
        ("main/default", json!([])),
        ("cheap/fast", json!([bad(1), bad(2)])),
        ("big/strong", json!(["Renamed it."])),
    ]);
    let router = fleet.router(settings(&[
        (Profile::Fast, &["cheap/fast"]),
        (Profile::Reasoning, &["big/strong"]),
    ]));
    let stop = StopSettings {
        max_consecutive_errors: 2,
        ..Default::default()
    };
    let agent = fleet.agent(&ws, "main/default", router.clone(), stop);
    let (out, events) = run(&agent, "Rename `a` to `b` in a.rs").await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        models_used(&out),
        ["cheap/fast", "cheap/fast", "big/strong"]
    );
    let n = notices(&events);
    assert!(
        n.iter()
            .any(|m| m == "Model cheap/fast for simple_edit (fast profile)."),
        "{n:?}"
    );
    assert!(
        n.iter().any(|m| m.starts_with(
            "Model big/strong for simple_edit (reasoning profile: escalated from fast"
        )),
        "{n:?}"
    );
    assert_eq!(
        fleet.requests("main/default"),
        0,
        "the selected model was not needed"
    );
    let last = router.recent().last().cloned().unwrap();
    assert_eq!(last.model, "big/strong");
    assert_eq!(
        last.fallbacks,
        ["main/default"],
        "the selected model is the last fallback"
    );
}

#[tokio::test]
async fn failing_provider_falls_back_and_is_skipped_while_unhealthy() {
    let ws = Ws::new();
    let overloaded = json!({"error": {"kind": "overloaded", "message": "busy"}});
    let fleet = Fleet::new(&[
        ("main/default", json!([])),
        (
            "flaky/fast",
            json!([overloaded.clone(), overloaded.clone(), overloaded]),
        ),
        ("backup/fast", json!(["first", "second"])),
    ]);
    let mut s = settings(&[(Profile::Fast, &["flaky/fast", "backup/fast"])]);
    s.failure_threshold = 1;
    let router = fleet.router(s);
    let agent = fleet.agent(&ws, "main/default", router.clone(), StopSettings::default());

    let (out, events) = run(&agent, "Bump the version to 1.2.0").await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(models_used(&out), ["backup/fast"]);
    assert_eq!(
        fleet.requests("flaky/fast"),
        2,
        "one retry on flaky, then fallback (retriesBeforeFallback = 1)"
    );
    assert!(
        notices(&events)
            .iter()
            .any(|m| m.starts_with("flaky/fast failed")
                && m.ends_with("falling back to backup/fast.")),
        "{:?}",
        notices(&events)
    );
    let h = router.health();
    assert_eq!((h["flaky"].failures, h["backup"].successes), (1, 1));
    assert!(h["flaky"].open_for_secs > 0);

    // Next run: flaky's circuit is open, so it is not even tried.
    let (out, _) = run(&agent, "Bump the version to 1.3.0").await;
    assert_eq!(models_used(&out), ["backup/fast"]);
    assert_eq!(fleet.requests("flaky/fast"), 2);
    let d = router.recent().last().cloned().unwrap();
    assert!(
        d.skipped
            .iter()
            .any(|(m, w)| m == "flaky/fast" && w.contains("unhealthy")),
        "{:?}",
        d.skipped
    );
    assert!(
        router
            .render(&model("main/default", 0.0))
            .contains("flaky: 0 ok, 1 failed")
    );
}

#[tokio::test]
async fn reviewer_subagent_runs_on_an_independent_model() {
    let ws = Ws::new();
    let fleet = Fleet::new(&[
        (
            "main/default",
            json!([
                {"toolCalls": [{"name": "task", "arguments": {"agent": "reviewer", "prompt": "Review the change in a.rs"}}]},
                "Review done."
            ]),
        ),
        ("other/reviewer", json!(["No issues found in a.rs."])),
    ]);
    let router = fleet.router(settings(&[(
        Profile::Review,
        &["main/default", "other/reviewer"],
    )]));
    let agent = fleet.agent(&ws, "main/default", router.clone(), StopSettings::default());
    let (out, _) = run(&agent, "Add a doc comment to a.rs").await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(fleet.requests("other/reviewer"), 1);
    let tool_text: String = out
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some(r.text()),
            _ => None,
        })
        .collect();
    assert!(
        tool_text.contains("No issues found in a.rs."),
        "{tool_text}"
    );
    let review = router
        .recent()
        .into_iter()
        .find(|d| d.profile == Profile::Review)
        .unwrap();
    assert_eq!(
        review.model, "other/reviewer",
        "the author's model is moved last"
    );
    assert_eq!(review.independent, Some(true));
}

#[tokio::test]
async fn spent_session_budget_refuses_the_next_run() {
    let ws = Ws::new();
    let fleet = Fleet::new(&[("main/default", json!(["one", "two"]))]);
    let router = fleet.router(RouterSettings {
        session_max_cost_usd: Some(0.001),
        ..Default::default()
    });
    let mut agent = fleet.agent(&ws, "main/default", router.clone(), StopSettings::default());
    // $1000 per million input tokens: one request spends the budget.
    agent.config.model = model("main/default", 1000.0);
    let (out, _) = run(&agent, "hello there").await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(router.session_spent() > 0.001, "{}", router.session_spent());
    let (out, _) = run(&agent, "hello again").await;
    let err = out.error.unwrap_or_default();
    assert!(err.contains("session budget of $0.00 is used up"), "{err}");
}

/// Records the model of every request, answering like a scripted provider.
struct Recorder {
    inner: ScriptedProvider,
    models: Mutex<Vec<String>>,
}

impl Provider for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }
    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, harness_agent::Result<AssistantMessage>> {
        self.models.lock().unwrap().push(spec_of(req.model));
        self.inner.stream(req, sink, abort)
    }
}

#[tokio::test]
async fn runtime_routes_compaction_and_reports_routes() {
    use harness_agent::runtime::{CommandResult, Runtime, RuntimeOptions};
    let ws = Ws::new();
    let agent_dir = ws.0.join("agent");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("settings.json"),
        r#"{"router":{"profiles":{"small":["scripted/tiny"]}}}"#,
    )
    .unwrap();
    let long = "word ".repeat(3000);
    let rec = Arc::new(Recorder {
        inner: ScriptedProvider::from_json(
            &json!([long.clone(), long.clone(), "Summary of the work so far."]).to_string(),
        )
        .unwrap(),
        models: Mutex::new(Vec::new()),
    });
    let mut rt = Runtime::new(RuntimeOptions {
        cwd: ws.0.clone(),
        agent_dir: Some(agent_dir),
        model: Some("scripted/scripted".into()),
        mode: Some(Mode::Yolo),
        provider_override: Some(rec.clone()),
        no_session: true,
        no_context_files: true,
        ..Default::default()
    })
    .unwrap();
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let abort = AbortSignal::new();
    for p in [
        "Explain the design in detail",
        "Continue explaining in detail",
    ] {
        let out = rt
            .prompt(
                vec![Content::text(format!("{p} {long}"))],
                &etx,
                &atx,
                &abort,
            )
            .await;
        assert!(out.error.is_none(), "{:?}", out.error);
    }
    let c = rt.compact_now(None, &abort).await.unwrap();
    assert!(c.is_some(), "compacted");
    let used = rec.models.lock().unwrap().clone();
    assert_eq!(
        used.last().map(String::as_str),
        Some("scripted/tiny"),
        "compaction used the small profile: {used:?}"
    );
    assert!(
        used[..2].iter().all(|m| m == "scripted/scripted"),
        "{used:?}"
    );

    let info = |r: harness_agent::Result<CommandResult>| match r.unwrap() {
        CommandResult::Info(s) => s,
        other => panic!("{other:?}"),
    };
    let status = info(rt.run_command("/router", &abort).await);
    assert!(status.contains("Model router: on"), "{status}");
    assert!(
        status.contains("small     scripted/tiny → scripted/scripted"),
        "{status}"
    );
    assert!(
        status.contains("Last route: summarize → scripted/tiny"),
        "{status}"
    );
    let c = info(
        rt.run_command("/router classify Fix the login bug in src/auth.rs", &abort)
            .await,
    );
    assert!(
        c.starts_with("investigation → reasoning profile (scripted/scripted)"),
        "{c}"
    );
    assert!(
        info(rt.run_command("/router off", &abort).await)
            .contains("every request uses scripted/scripted")
    );
    assert!(!rt.ctx.router.is_enabled());
}
