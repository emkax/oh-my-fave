//! Tool engine through the agent loop: argument validation and structured
//! errors, dynamic loading (deferred tools activate on use and through
//! tool_search), per-tool timeouts, output caps, and the schema budget.

use std::sync::Arc;
use std::time::{Duration, Instant};

use harness_agent::agent::{
    Agent, AgentConfig, Approval, Queues, RunHandles, RunOutcome, auto_approver,
};
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::BoxFuture;
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::runtime::{Runtime, RuntimeOptions};
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::tools::engine::EngineSettings;
use harness_agent::tools::loading::{LoadingSettings, ToolSearchTool, ToolSet};
use harness_agent::tools::{Progress, Tool, ToolContext, ToolKind, ToolOutput, builtin_tools};
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);
impl Ws {
    fn new() -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-engine-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(p).unwrap())
    }
}
impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A read tool that sleeps, or prints a lot.
struct Slow;
impl Tool for Slow {
    fn name(&self) -> &'static str {
        "slow"
    }
    fn description(&self) -> String {
        "test".into()
    }
    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {"ms": {"type": "integer"}, "big": {"type": "boolean"}}})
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
            tokio::time::sleep(Duration::from_millis(args["ms"].as_u64().unwrap_or(0))).await;
            if args["big"] == true {
                return ToolOutput::text(format!("START{}END", "x".repeat(200_000)));
            }
            ToolOutput::text("done")
        })
    }
}

async fn run(agent: &Agent) -> (RunOutcome, Vec<(String, String, bool, Value)>) {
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
    let results = out
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some((
                r.tool_name.clone(),
                r.text(),
                r.is_error,
                r.details.clone().unwrap_or(Value::Null),
            )),
            _ => None,
        })
        .collect();
    (out, results)
}

fn agent(
    ws: &Ws,
    script: Value,
    dynamic: bool,
    engine: EngineSettings,
) -> (Agent, Arc<ScriptedProvider>) {
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let mut tools = builtin_tools();
    tools.push(Arc::new(Slow));
    let mut ctx = ToolContext::new(&ws.0);
    let set = ToolSet::new(
        &LoadingSettings {
            dynamic,
            core: Some(vec!["read".into(), "bash".into(), "slow".into()]),
        },
        &tools,
    );
    if dynamic {
        tools.push(Arc::new(ToolSearchTool::new(set.clone(), &tools)));
    }
    ctx.tool_set = set;
    ctx.engine = Arc::new(engine);
    // This test checks raw outputs; no task-state digest appended.
    ctx.context = Arc::new(harness_agent::budget::ContextSettings {
        recite_every: 0,
        ..Default::default()
    });
    let a = Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
            max_turns: 12,
            retry: RetrySettings::default(),
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
        },
        provider: provider.clone(),
        tools,
        ctx,
        gate: Arc::new(Gate::new(Mode::Yolo, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    };
    (a, provider)
}

#[tokio::test]
async fn validation_loading_timeouts_and_caps() {
    let ws = Ws::new();
    std::fs::write(ws.0.join("a.txt"), "1\n2\n3\n").unwrap();
    let script = json!([
        // Bad arguments: one structured error lists every problem.
        {"toolCalls": [{"name": "read", "arguments": {"offset": "two"}}]},
        // Coercion: "2" becomes 2.
        {"toolCalls": [{"name": "read", "arguments": {"path": "a.txt", "offset": "2", "limit": "1"}}]},
        // A deferred tool called directly runs and loads.
        {"toolCalls": [{"name": "ls", "arguments": {}}]},
        // tool_search loads by need.
        {"toolCalls": [{"name": "tool_search", "arguments": {"query": "git history of a file"}}]},
        // Timeout of a read tool.
        {"toolCalls": [{"name": "slow", "arguments": {"ms": 3000}}]},
        // Output cap.
        {"toolCalls": [{"name": "slow", "arguments": {"big": true}}]},
        {"toolCalls": [{"name": "nope", "arguments": {}}]},
        "done"
    ]);
    let (a, provider) = agent(
        &ws,
        script,
        true,
        EngineSettings {
            read_timeout_secs: 1,
            max_output_chars: 5000,
            ..Default::default()
        },
    );
    let start = Instant::now();
    let (out, r) = run(&a).await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "the slow call was cut off"
    );
    let (_, bad, is_err, d) = &r[0];
    assert!(*is_err);
    assert!(bad.starts_with("Error [invalid_arguments]: missing required argument 'path'; 'offset' must be an integer"), "{bad}");
    assert!(
        bad.contains("Hint: read(limit?: integer, offset?: integer, path)"),
        "{bad}"
    );
    assert_eq!(d["error"]["kind"], "invalid_arguments");
    assert!(r[1].1.starts_with("2\t2"), "coerced offset: {}", r[1].1);
    assert!(
        !r[2].2
            && r[2].1.contains("a.txt")
            && r[2]
                .1
                .contains("[ls is now loaded for the rest of the session.]"),
        "{}",
        r[2].1
    );
    assert!(r[3].1.starts_with("git("), "{}", r[3].1);
    assert!(
        r[4].2
            && r[4]
                .1
                .starts_with("Error [timeout]: slow did not finish within 1 s"),
        "{}",
        r[4].1
    );
    assert_eq!(r[4].3["error"]["retryable"], true);
    let big = &r[5].1;
    assert!(
        big.len() < 6000
            && big.starts_with("START")
            && big.ends_with("END")
            && big.contains("characters omitted"),
        "{}",
        big.len()
    );
    assert!(
        r[6].1
            .starts_with("Error [unknown_tool]: unknown tool 'nope'"),
        "{}",
        r[6].1
    );

    // The tool list sent to the model grows only when tools are loaded.
    let reqs = provider.requests();
    assert_eq!(reqs.len(), 8);
    let now: Vec<String> = a.tool_specs().into_iter().map(|s| s.name).collect();
    for want in ["read", "bash", "slow", "tool_search", "ls", "git"] {
        assert!(now.contains(&want.to_string()), "{want} active: {now:?}");
    }
    assert!(
        !now.contains(&"web_fetch".to_string()),
        "not loaded: {now:?}"
    );
}

#[tokio::test]
async fn runtime_core_set_cuts_schema_tokens_and_lists_deferred_tools() {
    let ws = Ws::new();
    std::fs::create_dir_all(ws.0.join(".git")).unwrap();
    let agent_dir = ws.0.join("agent");
    let opts = |dir: &std::path::Path| RuntimeOptions {
        cwd: ws.0.clone(),
        agent_dir: Some(dir.to_path_buf()),
        model: Some("scripted/scripted".into()),
        provider_override: Some(Arc::new(ScriptedProvider::from_json("[]").unwrap())),
        no_session: true,
        ..Default::default()
    };
    let dynamic = Runtime::new(opts(&agent_dir)).unwrap();
    let schema_tokens = |rt: &Runtime| -> usize {
        rt.agent()
            .tool_specs()
            .iter()
            .map(|s| serde_json::to_string(&json!({"name": s.name, "description": s.description, "input_schema": s.parameters})).unwrap().len())
            .sum::<usize>()
            / 4
    };
    let d_tokens = schema_tokens(&dynamic);
    let d_prompt = dynamic.system_prompt.len() / 4;
    assert!(
        dynamic.system_prompt.contains("More tools (not loaded yet"),
        "deferred list in the prompt"
    );
    assert!(
        dynamic.system_prompt.contains("- git(action:"),
        "{}",
        dynamic.system_prompt
    );
    assert!(
        dynamic.system_prompt.contains("run search with mode task"),
        "localization guideline"
    );

    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("settings.json"),
        r#"{"tools":{"dynamic":false}}"#,
    )
    .unwrap();
    let full = Runtime::new(opts(&agent_dir)).unwrap();
    let f_tokens = schema_tokens(&full);
    let f_prompt = full.system_prompt.len() / 4;
    assert!(!full.system_prompt.contains("More tools"));
    eprintln!(
        "schema tokens: dynamic {d_tokens} (+{d_prompt} prompt) vs all {f_tokens} (+{f_prompt} prompt)"
    );
    let saved = (f_tokens + f_prompt) as f64 - (d_tokens + d_prompt) as f64;
    assert!(
        saved / (f_tokens + f_prompt) as f64 >= 0.25,
        "dynamic loading saves at least 25% per request: {d_tokens}+{d_prompt} vs {f_tokens}+{f_prompt}"
    );
    if std::env::var("OHMYFAVE_WRITE_BENCH").is_ok() {
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../benchmarks/native-agent/tool-schemas.json");
        let tools_all: Vec<String> = full
            .agent()
            .tool_specs()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let tools_core: Vec<String> = dynamic
            .agent()
            .tool_specs()
            .into_iter()
            .map(|s| s.name)
            .collect();
        std::fs::write(
            out,
            serde_json::to_string_pretty(&json!({
                "estimator": "bytes / 4 of {name, description, input_schema} JSON and of the system prompt",
                "allTools": {"tools": tools_all, "schemaTokens": f_tokens, "systemPromptTokens": f_prompt, "total": f_tokens + f_prompt},
                "dynamic": {"tools": tools_core, "schemaTokens": d_tokens, "systemPromptTokens": d_prompt, "total": d_tokens + d_prompt},
                "savedPerRequest": saved,
                "savedPercent": (saved * 100.0 / (f_tokens + f_prompt) as f64).round(),
            }))
            .unwrap()
                + "\n",
        )
        .unwrap();
    }
}
