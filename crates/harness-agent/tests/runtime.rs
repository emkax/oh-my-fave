//! Runtime end-to-end: session persistence, auto-compaction during a run,
//! slash commands, templates and skills, branch / fork / resume.

use std::path::PathBuf;
use std::sync::Arc;

use harness_agent::agent::{Approval, auto_approver};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::runtime::{CommandResult, Runtime, RuntimeOptions};
use harness_agent::session::{EntryData, Session};
use harness_agent::{AbortSignal, Content, Message, Mode};
use serde_json::json;
use tokio::sync::mpsc;

struct Env {
    base: PathBuf,
    cwd: PathBuf,
    agent_dir: PathBuf,
}

impl Env {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "ohmyfave-rt-{label}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cwd = base.join("project");
        let agent_dir = base.join("agent");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        std::fs::create_dir_all(&agent_dir).unwrap();
        Self {
            cwd: std::fs::canonicalize(cwd).unwrap(),
            agent_dir,
            base,
        }
    }

    fn opts(&self, script: &serde_json::Value) -> (RuntimeOptions, Arc<ScriptedProvider>) {
        let p = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
        let o = RuntimeOptions {
            cwd: self.cwd.clone(),
            agent_dir: Some(self.agent_dir.clone()),
            model: Some("scripted/scripted".into()),
            mode: Some(Mode::Yolo),
            provider_override: Some(p.clone()),
            ..Default::default()
        };
        (o, p)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

async fn prompt(rt: &mut Runtime, text: &str) -> harness_agent::agent::RunOutcome {
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    rt.prompt(vec![Content::text(text)], &etx, &atx, &AbortSignal::new())
        .await
}

#[tokio::test]
async fn persists_every_message_and_resumes_with_context_and_system_prompt() {
    let env = Env::new("persist");
    std::fs::write(env.cwd.join("AGENTS.md"), "Always write tests first.").unwrap();
    let script = json!([{"toolCalls": [{"name": "write", "arguments": {"path": "notes.txt", "content": "hi"}}]}, "Wrote notes.txt", "second answer"]);
    let (opts, provider) = env.opts(&script);
    let mut rt = Runtime::new(opts.clone()).unwrap();
    assert!(rt.system_prompt.contains("Always write tests first."));
    assert!(rt.system_prompt.contains("- edit: Edit a file"));
    let out = prompt(&mut rt, "make notes").await;
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(
        std::fs::read_to_string(env.cwd.join("notes.txt")).unwrap(),
        "hi"
    );
    let path = rt.session_path().unwrap();
    let saved = Session::open(&path).unwrap();
    let msgs = saved.all_messages();
    let roles: Vec<&str> = msgs.iter().map(Message::role).collect();
    assert_eq!(
        roles,
        ["user", "assistant", "toolResult", "assistant"],
        "every message is on disk as soon as it is final"
    );

    // A second runtime continues the latest session and sends the old messages again.
    let mut again = Runtime::new(RuntimeOptions {
        continue_last: true,
        ..opts
    })
    .unwrap();
    assert_eq!(again.session_path().unwrap(), path);
    prompt(&mut again, "and now?").await;
    let req = provider.requests().last().unwrap().clone();
    let texts: Vec<String> = req.iter().map(Message::plain_text).collect();
    assert_eq!(texts.first().unwrap(), "make notes");
    assert_eq!(texts.last().unwrap(), "and now?");
    assert!(again.stats_json()["assistantMessages"].as_u64().unwrap() >= 3);
}

#[tokio::test]
async fn auto_compaction_runs_mid_task_and_is_recorded() {
    let env = Env::new("compact");
    std::fs::write(
        env.agent_dir.join("settings.json"),
        r#"{"compaction":{"reserveTokens":1000,"keepRecentTokens":1500}}"#,
    )
    .unwrap();
    std::fs::write(
        env.agent_dir.join("models.json"),
        r#"{"providers":{"scripted":{"models":[{"id":"tiny","contextWindow":6000}]}}}"#,
    )
    .unwrap();
    let big = "x".repeat(6000);
    let mut turns: Vec<serde_json::Value> = (0..6).map(|i| json!({"toolCalls": [{"name": "bash", "arguments": {"command": format!("echo {i}; printf '{big}'")}}]})).collect();
    turns.push(json!("all done"));
    let (mut opts, provider) = env.opts(&json!(turns));
    opts.model = Some("scripted/tiny".into());
    let mut rt = Runtime::new(opts).unwrap();
    let (etx, mut erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Once);
    let out = rt
        .prompt(
            vec![Content::text("long task")],
            &etx,
            &atx,
            &AbortSignal::new(),
        )
        .await;
    drop(etx);
    assert!(out.error.is_none(), "{:?}", out.error);
    assert!(
        out.compacted.is_some(),
        "context crossed the threshold during the run"
    );
    let mut saw = false;
    while let Some(e) = erx.recv().await {
        if e.to_json()["type"] == "auto_compaction_end" {
            saw = true;
        }
    }
    assert!(saw);
    let s = Session::open(&rt.session_path().unwrap()).unwrap();
    assert!(
        s.entries
            .iter()
            .any(|e| matches!(e.data, EntryData::Compaction { .. }))
    );
    let ctx = rt.messages();
    assert!(
        ctx[0].plain_text().starts_with("<summary>"),
        "context now starts with the summary"
    );
    assert!(ctx.len() < s.all_messages().len());
    let last_req = provider.requests().last().unwrap().clone();
    assert!(
        last_req[0].plain_text().contains("long task"),
        "the summary keeps the original request"
    );
}

#[tokio::test]
async fn slash_commands_templates_skills_branch_fork_and_resume() {
    let env = Env::new("cmds");
    std::fs::create_dir_all(env.cwd.join(".ohmyfave/prompts")).unwrap();
    std::fs::write(
        env.cwd.join(".ohmyfave/prompts/fix.md"),
        "---\ndescription: Fix an issue\n---\nFix issue #$1 carefully.",
    )
    .unwrap();
    std::fs::create_dir_all(env.agent_dir.join("skills/tdd")).unwrap();
    std::fs::write(
        env.agent_dir.join("skills/tdd/SKILL.md"),
        "---\nname: tdd\ndescription: Test-driven workflow\n---\nWrite a failing test first.",
    )
    .unwrap();
    let (opts, provider) = env.opts(&json!(["one", "two", "two again", "three"]));
    let mut rt = Runtime::new(opts).unwrap();
    let abort = AbortSignal::new();

    let names: Vec<String> = rt.commands().iter().map(|c| c.name.clone()).collect();
    assert!(
        names.contains(&"fix".to_string())
            && names.contains(&"skill:tdd".to_string())
            && names.contains(&"compact".to_string())
    );
    assert_eq!(rt.expand_input("/fix 42"), "Fix issue #42 carefully.");
    assert!(
        rt.expand_input("/skill:tdd add login")
            .contains("Write a failing test first.\n\nadd login")
    );
    assert!(
        rt.system_prompt.contains("tdd"),
        "skills are listed in the system prompt"
    );

    prompt(&mut rt, "/fix 7").await;
    assert_eq!(
        provider.requests()[0].last().unwrap().plain_text(),
        "Fix issue #7 carefully."
    );
    prompt(&mut rt, "second question").await;

    match rt.run_command("/mode plan", &abort).await.unwrap() {
        CommandResult::Info(s) => assert!(s.contains("plan")),
        other => panic!("{other:?}"),
    }
    assert_eq!(rt.mode(), Mode::Plan);
    assert!(rt.system_prompt.contains("Permission mode: plan"));
    rt.run_command("/role back-end", &abort).await.unwrap();
    assert_eq!(rt.gate.role.as_ref().unwrap().name, "back-end");
    rt.run_command("/allow bash(cargo test*)", &abort)
        .await
        .unwrap();
    assert_eq!(rt.gate.rules().len(), 1);
    rt.run_command("/mode yolo", &abort).await.unwrap();
    assert_eq!(rt.gate.rules().len(), 1, "rules survive a mode change");
    rt.run_command("/role none", &abort).await.unwrap();

    // Branch back to before the second question and ask again.
    let branched = rt.run_command("/branch 2", &abort).await.unwrap();
    assert_eq!(branched, CommandResult::Prompt("second question".into()));
    prompt(&mut rt, "second question").await;
    let s = Session::open(&rt.session_path().unwrap()).unwrap();
    assert_eq!(s.all_messages().len(), 4, "active branch: q1, a1, q2, a2'");
    assert_eq!(
        s.entries.len(),
        6,
        "q1 a1 q2 a2 plus the new q2' a2': the old branch is still in the file"
    );
    match rt.run_command("/tree", &abort).await.unwrap() {
        CommandResult::Info(t) => assert!(t.contains("◀")),
        other => panic!("{other:?}"),
    }

    let original = rt.session_path().unwrap();
    rt.run_command("/name my work", &abort).await.unwrap();
    match rt.run_command("/fork", &abort).await.unwrap() {
        CommandResult::Info(s) => assert!(s.starts_with("Forked into")),
        other => panic!("{other:?}"),
    }
    assert_ne!(rt.session_path().unwrap(), original);
    match rt.run_command("/resume", &abort).await.unwrap() {
        CommandResult::Info(list) => assert!(list.contains("my work"), "{list}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        rt.run_command("/resume 2", &abort).await.unwrap(),
        CommandResult::Clear
    );
    match rt.run_command("/export", &abort).await.unwrap() {
        CommandResult::Info(s) => {
            let p = s.trim_start_matches("Exported to ").to_string();
            assert!(std::fs::read_to_string(p).unwrap().contains("## User"));
        }
        other => panic!("{other:?}"),
    }
    match rt.run_command("/session", &abort).await.unwrap() {
        CommandResult::Info(s) => assert!(s.contains("Context:")),
        other => panic!("{other:?}"),
    }
    assert!(rt.run_command("/nonsense", &abort).await.is_err());
    assert_eq!(
        rt.run_command("/quit", &abort).await.unwrap(),
        CommandResult::Quit
    );
    assert_eq!(
        rt.run_command("/new", &abort).await.unwrap(),
        CommandResult::Clear
    );
    assert!(rt.display_messages().is_empty());
}

#[tokio::test]
async fn manual_compact_and_no_session_mode() {
    let env = Env::new("manual");
    let replies: Vec<serde_json::Value> = (0..8)
        .map(|i| json!(format!("answer {i} {}", "y".repeat(3000))))
        .collect();
    let (mut opts, _) = env.opts(&json!(replies));
    opts.no_session = true;
    let mut rt = Runtime::new(opts).unwrap();
    assert!(rt.session_path().is_none());
    for i in 0..6 {
        prompt(&mut rt, &format!("question {i} {}", "z".repeat(3000))).await;
    }
    let before = rt.messages().len();
    match rt
        .run_command("/compact keep the API decisions", &AbortSignal::new())
        .await
        .unwrap()
    {
        CommandResult::Info(s) => assert!(s.starts_with("Compacted"), "{s}"),
        other => panic!("{other:?}"),
    }
    let after = rt.messages();
    assert!(after.len() < before);
    assert!(
        after[0].plain_text().contains("question 0"),
        "offline summary keeps the requests"
    );
    assert!(
        !env.agent_dir.join("sessions").exists(),
        "--no-session writes nothing"
    );
}

#[tokio::test]
async fn workflow_bridge_commands_and_custom_role_toml() {
    let env = Env::new("wf-role");
    let custom_role_dir = env.cwd.join(".ohmyfave/roles");
    std::fs::create_dir_all(&custom_role_dir).unwrap();
    std::fs::write(
        custom_role_dir.join("custom-ops.toml"),
        "role = \"custom-ops\"\ndescription = \"Custom ops role\"\nallowed_write_globs = [\"deploy/**\"]\nallowed_command_profiles = [\"ops-check\"]\n",
    )
    .unwrap();

    let (opts, _) = env.opts(&json!(["ok"]));
    let mut rt = Runtime::new(opts).unwrap();
    let cmds = rt.commands();
    assert!(
        cmds.iter()
            .any(|c| c.name == "workflows" && c.source == "workflow")
    );
    assert!(
        cmds.iter()
            .any(|c| c.name == "plan" && c.source == "workflow")
    );
    assert!(rt.is_builtin_command("/workflows"));
    assert!(rt.is_builtin_command("/plan goal"));

    rt.run_command("/role custom-ops", &AbortSignal::new())
        .await
        .unwrap();
    let role = rt.gate.role.as_ref().expect("custom role loaded");
    assert_eq!(role.name, "custom-ops");
    assert_eq!(role.write_globs, vec!["deploy/**".to_string()]);
    assert!(role.can_execute);
}

#[tokio::test]
async fn workspace_map_command_and_system_prompt_injection() {
    let env = Env::new("map");
    std::fs::create_dir_all(env.cwd.join("server")).unwrap();
    std::fs::create_dir_all(env.cwd.join("web")).unwrap();
    std::fs::write(env.cwd.join("README.md"), "# Demo\nRoot app.\n").unwrap();
    std::fs::write(env.cwd.join("server/README.md"), "# Server\nAPI service.\n").unwrap();
    std::fs::write(env.cwd.join("web/app.ts"), "export {};\n").unwrap();

    let (opts, _) = env.opts(&json!(["ok"]));
    let mut rt = Runtime::new(opts).unwrap();
    assert!(rt.system_prompt.contains("# Workspace Map"));
    assert!(
        rt.system_prompt
            .contains("server/ [README.md] — API service.")
    );
    assert!(rt.system_prompt.contains("web/ [MISSING .md]"));

    match rt.run_command("/map 2", &AbortSignal::new()).await.unwrap() {
        CommandResult::Info(s) => {
            assert!(s.contains("2/3 folders documented"));
            assert!(s.contains("Missing .md guides (1): web"));
        }
        other => panic!("{other:?}"),
    }
}
