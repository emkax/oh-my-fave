//! The parallel engine through the agent loop. A prompt-driven test model
//! lets concurrent workers act on their own prompts (`write`, `bash`,
//! `sleep`, `fail` directives), so results do not depend on which worker
//! asks the model first.
//!
//! Covered: independent read-only tasks run at the same time and the
//! measured speedup reflects it; writers in git work in their own
//! worktrees, see uncommitted changes, are limited to the files they own,
//! are ordered when their files overlap, and are merged back (journaled,
//! undoable); a failed dependency skips its dependents; time and token
//! quotas stop workers; invalid batches are rejected.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use harness_agent::agent::{
    Agent, AgentConfig, Approval, Queues, RunHandles, RunOutcome, auto_approver,
};
use harness_agent::parallel::ParallelSettings;
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::{
    ScriptedCall, ScriptedError, ScriptedProvider, ScriptedTurn,
};
use harness_agent::provider::{BoxFuture, Provider, ProviderRequest, Sink};
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::subagent::builtin_agents;
use harness_agent::tools::task::SubagentEnv;
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{
    AbortSignal, AssistantMessage, Content, Message, ModelRegistry, ProviderErrorKind,
    ThinkingLevel,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The main agent follows `parent`; a worker follows the directives in
/// its prompt.
struct Driven {
    parent: Mutex<VecDeque<ScriptedTurn>>,
    prompts: Mutex<Vec<String>>,
}

impl Driven {
    fn new(parent: Vec<ScriptedTurn>) -> Arc<Self> {
        Arc::new(Self {
            parent: Mutex::new(parent.into()),
            prompts: Mutex::new(Vec::new()),
        })
    }

    fn prompt_of(&self, id: &str) -> String {
        self.prompts
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.starts_with(&format!("id {id}\n")))
            .cloned()
            .unwrap_or_default()
    }

    fn worker_turn(&self, messages: &[Message], prompt: &str) -> ScriptedTurn {
        let results: Vec<String> = messages
            .iter()
            .filter_map(|m| match m {
                Message::ToolResult(r) => Some(r.text().lines().next().unwrap_or("").to_string()),
                _ => None,
            })
            .collect();
        let mut id = String::new();
        let mut delay = None;
        let mut calls = Vec::new();
        for line in prompt
            .lines()
            .take_while(|l| !l.starts_with("<earlier-results>"))
        {
            let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
            match cmd {
                "id" => id = rest.to_string(),
                "sleep" => delay = rest.parse().ok(),
                "fail" => {
                    return ScriptedTurn {
                        error: Some(ScriptedError {
                            kind: ProviderErrorKind::BadRequest,
                            message: "scripted failure".into(),
                        }),
                        ..Default::default()
                    };
                }
                "write" => {
                    let (path, content) = rest.split_once(' ').unwrap();
                    calls.push(ScriptedCall {
                        name: "read".into(),
                        arguments: json!({"path": path}),
                        id: None,
                    });
                    calls.push(ScriptedCall {
                        name: "write".into(),
                        arguments: json!({"path": path, "content": format!("{content}\n")}),
                        id: None,
                    });
                }
                "bash" => calls.push(ScriptedCall {
                    name: "bash".into(),
                    arguments: json!({"command": rest}),
                    id: None,
                }),
                _ => {}
            }
        }
        if results.is_empty() && !calls.is_empty() {
            return ScriptedTurn {
                tool_calls: calls,
                delay_ms: delay,
                ..Default::default()
            };
        }
        let mut text = format!("report from {id}");
        for r in results.iter().filter(|r| !r.is_empty()) {
            text.push_str(&format!(" | {r}"));
        }
        ScriptedTurn {
            text: Some(text),
            delay_ms: if calls.is_empty() { delay } else { None },
            ..Default::default()
        }
    }
}

impl Provider for Driven {
    fn name(&self) -> &str {
        "driven"
    }

    fn stream<'a>(
        &'a self,
        req: ProviderRequest<'a>,
        sink: Sink<'a>,
        abort: &'a AbortSignal,
    ) -> BoxFuture<'a, harness_agent::Result<AssistantMessage>> {
        let first = req
            .messages
            .iter()
            .find_map(|m| match m {
                Message::User(_) => Some(m.plain_text()),
                _ => None,
            })
            .unwrap_or_default();
        let turn = if first == "go" {
            self.parent
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ScriptedTurn {
                    text: Some("done".into()),
                    ..Default::default()
                })
        } else {
            if !req
                .messages
                .iter()
                .any(|m| matches!(m, Message::ToolResult(_)))
            {
                self.prompts.lock().unwrap().push(first.clone());
            }
            self.worker_turn(req.messages, &first)
        };
        Box::pin(async move {
            ScriptedProvider::new(vec![turn])
                .stream(req, sink, abort)
                .await
        })
    }
}

struct Ws(std::path::PathBuf);
impl Ws {
    fn new() -> Self {
        let p =
            std::env::temp_dir().join(format!("ohmyfave-par-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(p).unwrap())
    }
    fn write(&self, rel: &str, s: &str) {
        std::fs::write(self.0.join(rel), s).unwrap();
    }
    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(rel)).ok()
    }
    fn git(&self, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .args(args)
            .current_dir(&self.0)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@x")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@x")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).into_owned()
    }
}
impl Drop for Ws {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn agent(ws: &Ws, provider: Arc<Driven>, settings: ParallelSettings) -> Agent {
    let mut tools = builtin_tools();
    tools.push(harness_agent::tools::parallel::tool(
        SubagentEnv::new(builtin_agents()),
        settings,
    ));
    Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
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
        gate: Arc::new(Gate::new(Mode::Yolo, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    }
}

fn call(tasks: Value) -> Vec<ScriptedTurn> {
    vec![ScriptedTurn {
        tool_calls: vec![ScriptedCall {
            name: "parallel".into(),
            arguments: json!({ "tasks": tasks }),
            id: None,
        }],
        ..Default::default()
    }]
}

async fn run(a: &Agent) -> RunOutcome {
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    a.run(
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

/// (text, is_error, details["parallel"]) of the parallel call.
fn result(out: &RunOutcome) -> (String, bool, Value) {
    out.new_messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_name == "parallel" => Some((
                r.text(),
                r.is_error,
                r.details
                    .as_ref()
                    .map(|d| d["parallel"].clone())
                    .unwrap_or(Value::Null),
            )),
            _ => None,
        })
        .expect("a parallel result")
}

fn task<'a>(d: &'a Value, id: &str) -> &'a Value {
    d["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn independent_readers_run_at_once_and_the_speedup_is_measured() {
    let ws = Ws::new();
    let p = Driven::new(call(json!([
        {"id": "backend", "agent": "explore", "prompt": "id backend\nsleep 400"},
        {"id": "frontend", "agent": "explore", "prompt": "id frontend\nsleep 400"},
        {"id": "tests", "agent": "explore", "prompt": "id tests\nsleep 400"}
    ])));
    let out = run(&agent(&ws, p.clone(), ParallelSettings::default())).await;
    let (text, err, d) = result(&out);
    assert!(!err, "{text}");
    assert!(text.starts_with("Parallel batch: 3/3 done."), "{text}");
    for id in ["backend", "frontend", "tests"] {
        assert!(text.contains(&format!("## {id} (explore, done")), "{text}");
        assert!(text.contains(&format!("report from {id}")), "{text}");
    }
    let m = &d["metrics"];
    assert_eq!(m["peakConcurrency"], 3, "{m}");
    assert_eq!(m["width"], 3);
    let speedup = m["speedup"].as_f64().unwrap();
    assert!(speedup >= 2.0, "three 400 ms tasks at once: {m}");
    assert!(m["wallMs"].as_u64().unwrap() < 1100, "{m}");
    assert!(m["sequentialMs"].as_u64().unwrap() >= 1200, "{m}");
    assert!(text.contains(&format!("{speedup:.2}x speedup")), "{text}");
    assert_eq!(d["isolation"], "shared", "no writers, no worktrees");
    assert!(d["usage"]["totalTokens"].as_u64().unwrap() > 0);
    assert!(
        out.usage.total_tokens > d["usage"]["totalTokens"].as_u64().unwrap(),
        "worker usage counts in the run"
    );
}

#[tokio::test]
async fn writers_get_worktrees_own_their_files_and_are_merged_back() {
    if harness_agent::lsp::which("git").is_none() {
        return;
    }
    let ws = Ws::new();
    ws.git(&["init", "-q"]);
    ws.write("a.txt", "a0\n");
    ws.write("b.txt", "b0\n");
    ws.write("c.txt", "c0\n");
    ws.git(&["add", "."]);
    ws.git(&["commit", "-qm", "base"]);
    // Uncommitted: workers must see it.
    ws.write("c.txt", "c-dirty\n");
    let p = Driven::new(call(json!([
        {"id": "A", "prompt": "id A\nbash cat c.txt\nwrite a.txt A1", "writes": ["a.txt"]},
        {"id": "B", "prompt": "id B\nwrite b.txt B1\nwrite x.txt X\nbash echo y > y.txt", "writes": ["b.txt"]},
        {"id": "C", "prompt": "id C\nwrite a.txt C1", "writes": ["a.txt"]},
        {"id": "R", "agent": "explore", "prompt": "id R\nsleep 50"}
    ])));
    let a = agent(&ws, p.clone(), ParallelSettings::default());
    let out = run(&a).await;
    let (text, err, d) = result(&out);
    assert!(!err, "{text}");
    assert!(text.starts_with("Parallel batch: 4/4 done."), "{text}");
    assert_eq!(d["isolation"], "worktree");

    // A saw the uncommitted change; C ran after A (same file) and saw its result.
    assert!(text.contains("report from A | c-dirty"), "{text}");
    assert_eq!(d["implicit"][0]["before"], "A");
    assert_eq!(d["implicit"][0]["after"], "C");
    assert!(
        text.contains("Ordered A before C: both may write the same files (a.txt / a.txt)."),
        "{text}"
    );
    let c_prompt = p.prompt_of("C");
    assert!(
        c_prompt.contains("<earlier-results>\nTask A (general) finished:\nreport from A"),
        "{c_prompt}"
    );
    assert!(
        c_prompt.contains("Files it changed (already in your copy): a.txt"),
        "{c_prompt}"
    );

    // Merged results; ownership enforced by the gate and at merge time.
    assert_eq!(ws.read("a.txt").as_deref(), Some("C1\n"));
    assert_eq!(ws.read("b.txt").as_deref(), Some("B1\n"));
    assert_eq!(
        ws.read("c.txt").as_deref(),
        Some("c-dirty\n"),
        "untouched by the copy"
    );
    assert_eq!(ws.read("x.txt"), None);
    assert_eq!(ws.read("y.txt"), None);
    assert!(
        text.contains("report from B") && text.contains("task B owns only b.txt"),
        "{text}"
    );
    let b = task(&d, "B");
    assert_eq!(b["merge"]["merged"], json!(["b.txt"]));
    assert!(b["merge"]["rejected"][0][0] == "y.txt", "{b}");
    assert!(
        text.contains("Not merged: y.txt (not in the task's files (b.txt))"),
        "{text}"
    );
    assert_eq!(task(&d, "C")["merge"]["conflicts"], json!([]));
    assert!(
        task(&d, "R")["merge"]["merged"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Merges are journaled and count as edits of the run.
    {
        let st = a.ctx.task.lock().unwrap();
        assert!(st.files_modified.contains("a.txt") && st.files_modified.contains("b.txt"));
    }
    assert_eq!(
        a.ctx.journal.lock().unwrap().len(),
        3,
        "one entry per merge"
    );
    let order: Vec<String> = a
        .ctx
        .journal
        .lock()
        .unwrap()
        .list(&ws.0)
        .into_iter()
        .map(|e| e.2)
        .collect();
    assert_eq!(order[0], "task C merge", "{order:?}");
    harness_agent::tools::undo::undo_last(&a.ctx, false, false).unwrap();
    assert_eq!(
        ws.read("a.txt").as_deref(),
        Some("A1\n"),
        "undo reverts C's merge"
    );
    // Worktrees are gone.
    assert_eq!(ws.git(&["worktree", "list"]).lines().count(), 1);
}

#[tokio::test]
async fn failures_skip_dependents_and_quotas_stop_workers() {
    let ws = Ws::new();
    let p = Driven::new(call(json!([
        {"id": "X", "agent": "explore", "prompt": "id X\nfail"},
        {"id": "Y", "agent": "explore", "prompt": "id Y", "after": ["X"]},
        {"id": "Z", "agent": "explore", "prompt": "id Z\nsleep 20000"},
        {"id": "W", "agent": "explore", "prompt": "id W"}
    ])));
    let settings = ParallelSettings {
        worker_max_wall_secs: Some(1),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let out = run(&agent(&ws, p.clone(), settings)).await;
    let (text, err, d) = result(&out);
    assert!(!err, "W finished: {text}");
    assert!(
        started.elapsed().as_secs() < 10,
        "Z was stopped, not waited for"
    );
    assert!(
        text.starts_with("Parallel batch: 1/4 done, 2 failed, 1 skipped."),
        "{text}"
    );
    assert_eq!(task(&d, "X")["status"], "failed");
    assert!(
        task(&d, "X")["error"]
            .as_str()
            .unwrap()
            .contains("scripted failure")
    );
    assert_eq!(task(&d, "Y")["status"], "skipped");
    assert_eq!(task(&d, "Y")["error"], "X did not finish");
    assert_eq!(p.prompt_of("Y"), "", "Y never started");
    assert_eq!(task(&d, "Z")["status"], "failed");
    assert_eq!(task(&d, "Z")["timedOut"], true);
    assert_eq!(task(&d, "W")["status"], "done");
}

#[tokio::test]
async fn batch_budget_and_invalid_batches() {
    let ws = Ws::new();
    let p = Driven::new(call(json!([
        {"id": "one", "agent": "explore", "prompt": "id one"},
        {"id": "two", "agent": "explore", "prompt": "id two"}
    ])));
    let settings = ParallelSettings {
        max_workers: 1,
        batch_max_tokens: Some(1),
        ..Default::default()
    };
    let (text, _, d) = result(&run(&agent(&ws, p, settings)).await);
    assert_eq!(task(&d, "one")["status"], "done");
    assert_eq!(task(&d, "two")["status"], "skipped");
    assert!(
        task(&d, "two")["error"]
            .as_str()
            .unwrap()
            .starts_with("batch token budget used up"),
        "{text}"
    );
    assert!(
        !text.contains("Note: dependencies and shared files allowed only one task"),
        "independent tasks limited by maxWorkers are not reported as dependent"
    );

    for (tasks, want) in [
        (
            json!([{"agent": "explore", "prompt": "x", "writes": ["a.rs"]}, {"prompt": "y"}]),
            "is read-only here",
        ),
        (
            json!([{"agent": "nope", "prompt": "x"}, {"prompt": "y"}]),
            "unknown agent 'nope'",
        ),
        (
            json!([{"id": "a", "prompt": "x", "after": ["b"]}, {"id": "b", "prompt": "y", "after": ["a"]}]),
            "cycle",
        ),
        (json!([{"prompt": "only one"}]), "at least two"),
    ] {
        let (text, err, _) = result(
            &run(&agent(
                &ws,
                Driven::new(call(tasks)),
                ParallelSettings::default(),
            ))
            .await,
        );
        assert!(err && text.contains(want), "{want}: {text}");
    }
    // Two writers that both own everything run in order.
    let p = Driven::new(call(json!([
        {"id": "w1", "prompt": "id w1\nwrite n1.txt one"},
        {"id": "w2", "prompt": "id w2\nwrite n2.txt two"}
    ])));
    let (text, err, d) = result(&run(&agent(&ws, p, ParallelSettings::default())).await);
    assert!(!err, "{text}");
    assert_eq!(d["isolation"], "shared", "not a git repository");
    assert_eq!(d["metrics"]["width"], 1);
    assert!(
        text.contains("Note: dependencies and shared files allowed only one task at a time"),
        "{text}"
    );
    assert!(text.contains("Changed in the workspace: n1.txt"), "{text}");
    assert_eq!(ws.read("n2.txt").as_deref(), Some("two\n"));
}
