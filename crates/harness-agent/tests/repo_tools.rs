//! Repository intelligence through the agent loop: nested AGENTS.md files
//! are added to tool results once, edits report their impact, and the
//! `search`/`code` tools answer from the index.

use std::sync::Arc;

use harness_agent::agent::{Agent, AgentConfig, Approval, Queues, RunHandles, auto_approver};
use harness_agent::permission::{Gate, Mode};
use harness_agent::provider::scripted::ScriptedProvider;
use harness_agent::settings::{QueueMode, RetrySettings};
use harness_agent::tools::{ToolContext, builtin_tools};
use harness_agent::{AbortSignal, Content, Message, ModelRegistry, ThinkingLevel};
use serde_json::json;
use tokio::sync::mpsc;

struct Ws(std::path::PathBuf);

impl Ws {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "ohmyfave-repo-tools-{}",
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

#[tokio::test]
async fn guides_once_impact_after_edit_and_search_from_the_loop() {
    let ws = Ws::new();
    ws.write("src/db/AGENTS.md", "Every query must filter by tenant_id.");
    ws.write(
        "src/db/users.ts",
        "export function findUser(id) {\n  return db.users.find(id);\n}\n",
    );
    ws.write("src/api.ts", "import { findUser } from './db/users';\nexport function me(req) {\n  return findUser(req.id);\n}\n");
    ws.write(
        "tests/users.test.ts",
        "import { findUser } from '../src/db/users';\ntest('finds a user', () => {});\n",
    );
    let script = json!([
        {"toolCalls": [{"name": "search", "arguments": {"query": "find user by id in the database", "mode": "task"}}]},
        {"toolCalls": [{"name": "read", "arguments": {"path": "src/db/users.ts"}}]},
        {"toolCalls": [{"name": "edit", "arguments": {"path": "src/db/users.ts", "oldText": "db.users.find(id)", "newText": "db.users.find({ id, tenantId })"}}]},
        {"toolCalls": [{"name": "read", "arguments": {"path": "src/db/users.ts"}}]},
        {"toolCalls": [{"name": "code", "arguments": {"action": "callers", "symbol": "findUser"}}]},
        "Done."
    ]);
    let provider = Arc::new(ScriptedProvider::from_json(&script.to_string()).unwrap());
    let agent = Agent {
        config: AgentConfig {
            model: ModelRegistry::default().find("scripted/scripted").unwrap(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
            max_turns: 10,
            retry: RetrySettings::default(),
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
        },
        provider,
        tools: builtin_tools(),
        ctx: ToolContext::new(&ws.0),
        gate: Arc::new(Gate::new(Mode::AutoEdit, &ws.0)),
        queues: Arc::new(Queues::default()),
        before_request: None,
        on_message: None,
    };
    let (etx, _erx) = mpsc::unbounded_channel();
    let (atx, _t) = auto_approver(Approval::Deny);
    let out = agent
        .run(
            &[],
            vec![Content::text("fix tenant filter")],
            RunHandles {
                events: &etx,
                approvals: &atx,
                abort: &AbortSignal::new(),
            },
        )
        .await;
    assert!(out.error.is_none(), "{:?}", out.error);
    let results: Vec<(String, String)> = out
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some((r.tool_name.clone(), r.text())),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 5);
    let (_, search) = &results[0];
    assert!(search.contains("src/db/users.ts"), "{search}");
    assert!(
        search.contains("Tests:") && search.contains("tests/users.test.ts"),
        "{search}"
    );
    assert!(
        search.contains("Instructions that apply: src/db/AGENTS.md"),
        "{search}"
    );
    let (_, first_read) = &results[1];
    assert!(
        first_read.contains("<directory-instructions path=\"src/db/AGENTS.md\">\nEvery query must filter by tenant_id."),
        "{first_read}"
    );
    let (_, edit) = &results[2];
    assert!(edit.contains("Impact:"), "{edit}");
    assert!(edit.contains("imported by src/api.ts"), "{edit}");
    assert!(edit.contains("covered by tests/users.test.ts"), "{edit}");
    assert!(
        !edit.contains("directory-instructions"),
        "the guide is not repeated"
    );
    let (_, second_read) = &results[3];
    assert!(
        second_read.contains("tenantId"),
        "the index and file reflect the edit"
    );
    assert!(!second_read.contains("directory-instructions"));
    let (_, callers) = &results[4];
    assert!(
        callers.contains("← function me — src/api.ts:2-4"),
        "{callers}"
    );
}
