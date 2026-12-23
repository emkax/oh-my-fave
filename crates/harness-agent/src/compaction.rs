//! Context compaction, following Pi's rules: compact when the context
//! exceeds `contextWindow - reserveTokens`, keep the most recent
//! `keepRecentTokens` verbatim, and replace everything older with a
//! structured summary. The cut is always placed before a user message so
//! a tool call is never separated from its result. Files read and changed
//! are tracked cumulatively across compactions.

use std::collections::BTreeSet;

use crate::abort::AbortSignal;
use crate::error::Result;
use crate::model::{ModelInfo, ThinkingLevel};
use crate::provider::{Provider, ProviderRequest};
use crate::settings::CompactionSettings;
use crate::types::{Content, Message, Usage, estimate_message_tokens, estimate_tokens};

/// Context size of the next request: the last assistant message's reported
/// usage, plus estimates for anything added after it.
pub fn context_tokens(messages: &[Message]) -> u64 {
    let last = messages.iter().rposition(
        |m| matches!(m, Message::Assistant(a) if a.usage.input + a.usage.cache_read > 0),
    );
    match last {
        Some(i) => {
            let Message::Assistant(a) = &messages[i] else {
                unreachable!()
            };
            a.usage.context_tokens() + estimate_tokens(&messages[i + 1..])
        }
        None => estimate_tokens(messages),
    }
}

pub fn should_compact(messages: &[Message], model: &ModelInfo, s: &CompactionSettings) -> bool {
    s.enabled
        && model.context_window > 0
        && context_tokens(messages)
            > u64::from(model.context_window).saturating_sub(u64::from(s.reserve_tokens))
}

/// True when `messages[..i]` contains a result for every tool call it
/// makes, so cutting at `i` never separates a call from its result.
fn is_clean_boundary(messages: &[Message], i: usize) -> bool {
    if i == 0 || i >= messages.len() {
        return false;
    }
    match &messages[i] {
        Message::User(_) => true,
        // A turn boundary inside a long tool loop: the next model reply.
        Message::Assistant(_) => {
            let mut open: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for m in &messages[..i] {
                match m {
                    Message::Assistant(a) => {
                        open.extend(a.tool_calls().iter().map(|c| c.id.as_str()))
                    }
                    Message::ToolResult(t) => {
                        open.remove(t.tool_call_id.as_str());
                    }
                    Message::User(_) => {}
                }
            }
            open.is_empty()
        }
        Message::ToolResult(_) => false,
    }
}

/// Index of the first message to keep: walk back from the end until
/// `keep_tokens` is reached, then move back to the nearest clean boundary
/// (a user message, or the start of a turn whose earlier tool calls all
/// have results). Long autonomous tool loops can therefore be compacted
/// too. Returns `None` when there is nothing to summarize.
pub fn find_cut(messages: &[Message], keep_tokens: u32) -> Option<usize> {
    if estimate_tokens(messages) <= u64::from(keep_tokens) {
        return None;
    }
    let mut acc = 0u64;
    let mut idx = messages.len();
    while idx > 0 {
        let t = estimate_message_tokens(&messages[idx - 1]);
        if acc + t > u64::from(keep_tokens) && acc > 0 {
            break;
        }
        acc += t;
        idx -= 1;
    }
    let backward = (1..=idx.min(messages.len().saturating_sub(1)))
        .rev()
        .find(|&i| is_clean_boundary(messages, i));
    // Keep at least the final message verbatim; otherwise look forward.
    backward.or_else(|| (idx..messages.len()).find(|&i| is_clean_boundary(messages, i)))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileOps {
    pub read: BTreeSet<String>,
    pub modified: BTreeSet<String>,
}

pub fn file_ops(messages: &[Message]) -> FileOps {
    let mut ops = FileOps::default();
    for m in messages {
        if let Message::Assistant(a) = m {
            for tc in a.tool_calls() {
                if tc.name == "apply_patch" {
                    ops.modified
                        .extend(crate::tools::patch::patch_paths(&tc.arguments));
                    continue;
                }
                let Some(p) = tc.arguments.get("path").and_then(|v| v.as_str()) else {
                    continue;
                };
                match tc.name.as_str() {
                    "read" => {
                        ops.read.insert(p.to_string());
                    }
                    "write" | "edit" => {
                        ops.modified.insert(p.to_string());
                    }
                    _ => {}
                }
            }
        }
    }
    ops.read.retain(|p| !ops.modified.contains(p));
    ops
}

const SUMMARY_PROMPT: &str = "Summarize the conversation above so another engineer can continue the work without it. \
Be specific: keep file paths, function names, commands, error messages, decisions and user preferences. Use exactly these sections:

## Goal
## Constraints and preferences
## Progress
### Done
### In progress
### Blocked
## Key decisions
## Next steps
## Critical context

Write only the summary.";

const UPDATE_PROMPT: &str = "The conversation above starts with a previous summary followed by newer messages. Produce one updated summary \
that merges both: keep what is still true from the previous summary, add the new progress, and drop items that are finished or obsolete. \
Use the same sections as the previous summary. Write only the summary.";

/// Serializes messages into plain text for the summarizer, with long tool
/// output shortened (the summary needs the gist, not the full dump).
pub fn transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for m in messages {
        match m {
            Message::User(_) => out.push_str(&format!("[User]: {}\n\n", m.plain_text())),
            Message::Assistant(a) => {
                let text = a.text();
                if !text.is_empty() {
                    out.push_str(&format!("[Assistant]: {text}\n\n"));
                }
                for tc in a.tool_calls() {
                    out.push_str(&format!("[Tool call] {} {}\n\n", tc.name, tc.arguments));
                }
            }
            Message::ToolResult(t) => {
                let body = t.text();
                let short: String = if body.chars().count() > 1500 {
                    format!(
                        "{}… [{} chars omitted]",
                        body.chars().take(1500).collect::<String>(),
                        body.chars().count() - 1500
                    )
                } else {
                    body
                };
                out.push_str(&format!(
                    "[Tool result {}{}]: {short}\n\n",
                    t.tool_name,
                    if t.is_error { ", error" } else { "" }
                ));
            }
        }
    }
    out
}

fn files_section(ops: &FileOps) -> String {
    let mut s = String::new();
    if !ops.modified.is_empty() {
        s.push_str(&format!(
            "\n<modified-files>\n{}\n</modified-files>\n",
            ops.modified.iter().cloned().collect::<Vec<_>>().join("\n")
        ));
    }
    if !ops.read.is_empty() {
        s.push_str(&format!(
            "\n<read-files>\n{}\n</read-files>\n",
            ops.read.iter().cloned().collect::<Vec<_>>().join("\n")
        ));
    }
    s
}

/// Summary without a model: the user's requests and the files touched.
/// Used when the model call fails or for the scripted provider. A previous
/// summary at the start is merged in, so repeated compactions keep the
/// original requests instead of summarizing the summary away.
pub fn offline_summary(messages: &[Message], ops: &FileOps) -> String {
    let is_summary = |m: &Message| m.role() == "user" && m.plain_text().starts_with("<summary>");
    let mut asks: Vec<String> = Vec::new();
    if let Some(prev) = messages.first().filter(|m| is_summary(m)) {
        let text = prev.plain_text();
        let carried = text
            .split("Requests so far:\n")
            .nth(1)
            .map(|rest| {
                rest.lines()
                    .take_while(|l| l.starts_with("- "))
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if carried.is_empty() {
            // A model-written summary: keep its Goal section verbatim.
            let goal = text
                .split("## Goal")
                .nth(1)
                .and_then(|g| g.split("\n## ").next())
                .map(str::trim)
                .unwrap_or("")
                .chars()
                .take(800)
                .collect::<String>();
            if !goal.is_empty() {
                asks.push(format!("- (earlier) {goal}"));
            }
        } else {
            asks.extend(carried);
        }
    }
    asks.extend(
        messages
            .iter()
            .filter(|m| m.role() == "user" && !is_summary(m))
            .map(|m| {
                format!(
                    "- {}",
                    m.plain_text()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect::<String>()
                )
            }),
    );
    let last = messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) if !a.text().is_empty() => {
            Some(a.text().chars().take(600).collect::<String>())
        }
        _ => None,
    });
    format!(
        "## Goal\nRequests so far:\n{}\n\n## Progress\nLast assistant update: {}\n\n## Critical context\nThis summary was generated without a model; read the files below again if details are needed.{}",
        if asks.is_empty() {
            "- (none)".into()
        } else {
            asks.join("\n")
        },
        last.unwrap_or_else(|| "(none)".into()),
        files_section(ops)
    )
}

#[derive(Debug, Clone)]
pub struct Compacted {
    pub summary: String,
    /// Index into the input messages of the first kept message.
    pub cut: usize,
    pub tokens_before: u64,
    pub ops: FileOps,
    pub usage: Usage,
}

/// Summarizes `messages[..cut]`. `previous` is the summary from an earlier
/// compaction, if the first message is that summary.
pub async fn compact(
    provider: &dyn Provider,
    model: &ModelInfo,
    messages: &[Message],
    keep_recent_tokens: u32,
    custom_instructions: Option<&str>,
    abort: &AbortSignal,
) -> Result<Option<Compacted>> {
    let Some(cut) = find_cut(messages, keep_recent_tokens) else {
        return Ok(None);
    };
    let tokens_before = context_tokens(messages);
    let old = &messages[..cut];
    let ops = file_ops(messages);
    let has_previous = old
        .first()
        .is_some_and(|m| m.role() == "user" && m.plain_text().starts_with("<summary>"));
    let mut instruction = if has_previous {
        UPDATE_PROMPT
    } else {
        SUMMARY_PROMPT
    }
    .to_string();
    if let Some(c) = custom_instructions.filter(|c| !c.trim().is_empty()) {
        instruction.push_str(&format!("\n\nAdditional focus from the user: {c}"));
    }
    let request = vec![Message::User(crate::types::UserMessage {
        content: vec![Content::text(format!(
            "<conversation>\n{}</conversation>\n\n{instruction}",
            transcript(old)
        ))],
        timestamp: crate::types::now_ms(),
    })];
    let req = ProviderRequest {
        model,
        system: "You write precise, compact engineering handoff summaries.",
        messages: &request,
        tools: &[],
        thinking: ThinkingLevel::Off,
        max_tokens: Some(model.max_tokens.min(8192)),
    };
    let (summary, usage) = match provider.stream(req, &mut |_e| {}, abort).await {
        Ok(msg) if !msg.text().trim().is_empty() && model.provider != "scripted" => {
            (msg.text(), msg.usage)
        }
        Ok(_) | Err(_) => (offline_summary(old, &ops), Usage::default()),
    };
    let summary = format!("{}{}", summary.trim_end(), files_section(&ops));
    Ok(Some(Compacted {
        summary,
        cut,
        tokens_before,
        ops,
        usage,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AssistantMessage, ToolCall, ToolResultMessage};
    use serde_json::json;

    fn model() -> ModelInfo {
        crate::ModelRegistry::default()
            .find("scripted/scripted")
            .unwrap()
    }

    fn turn(i: usize, size: usize) -> Vec<Message> {
        let m = model();
        vec![
            Message::user(format!("request {i} {}", "x".repeat(size))),
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall(ToolCall {
                    id: format!("c{i}"),
                    name: if i.is_multiple_of(2) {
                        "read".into()
                    } else {
                        "edit".into()
                    },
                    arguments: json!({"path": format!("src/f{i}.rs")}),
                })],
                ..AssistantMessage::empty(&m)
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: format!("c{i}"),
                tool_name: "read".into(),
                content: vec![Content::text("y".repeat(size))],
                is_error: false,
                details: None,
                timestamp: 0,
            }),
        ]
    }

    #[test]
    fn cut_lands_on_a_user_message_and_keeps_recent_tokens() {
        let msgs: Vec<Message> = (0..10).flat_map(|i| turn(i, 4000)).collect();
        let cut = find_cut(&msgs, 5000).unwrap();
        assert!(matches!(msgs[cut], Message::User(_)));
        assert!(estimate_tokens(&msgs[cut..]) >= 2000);
        assert!(cut >= 24, "most old turns are summarized, cut={cut}");
        assert_eq!(
            find_cut(&turn(0, 10), 100_000),
            None,
            "nothing to summarize"
        );
    }

    #[test]
    fn long_tool_loops_after_one_prompt_can_be_cut_between_turns() {
        // One user prompt, then many assistant/tool turns with no further user messages.
        let mut msgs = vec![Message::user("do the whole migration")];
        for i in 0..10 {
            let mut t = turn(i, 3000);
            t.remove(0);
            msgs.extend(t);
        }
        let cut = find_cut(&msgs, 4000).expect("a turn boundary is found");
        assert!(
            matches!(msgs[cut], Message::Assistant(_)),
            "cut at the start of a turn"
        );
        let calls: Vec<String> = msgs[..cut]
            .iter()
            .flat_map(|m| {
                if let Message::Assistant(a) = m {
                    a.tool_calls().iter().map(|c| c.id.clone()).collect()
                } else {
                    vec![]
                }
            })
            .collect();
        let results: Vec<String> = msgs[..cut]
            .iter()
            .filter_map(|m| {
                if let Message::ToolResult(r) = m {
                    Some(r.tool_call_id.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(calls, results, "no tool call is separated from its result");
        assert!(cut > 10);
    }

    #[test]
    fn threshold_uses_reported_usage() {
        let mut m = model();
        m.context_window = 10_000;
        let s = CompactionSettings {
            enabled: true,
            reserve_tokens: 2000,
            keep_recent_tokens: 1000,
        };
        let mut a = AssistantMessage::empty(&m);
        a.usage.input = 7000;
        a.usage.output = 500;
        let msgs = vec![Message::user("hi"), Message::Assistant(a.clone())];
        assert!(!should_compact(&msgs, &m, &s));
        a.usage.input = 8000;
        assert!(should_compact(
            &[Message::user("hi"), Message::Assistant(a)],
            &m,
            &s
        ));
        assert!(!should_compact(
            &msgs,
            &m,
            &CompactionSettings {
                enabled: false,
                ..s
            }
        ));
    }

    #[test]
    fn tracks_files_and_builds_offline_summary() {
        let msgs: Vec<Message> = (0..4).flat_map(|i| turn(i, 10)).collect();
        let ops = file_ops(&msgs);
        assert_eq!(
            ops.modified.iter().cloned().collect::<Vec<_>>(),
            ["src/f1.rs", "src/f3.rs"]
        );
        assert_eq!(
            ops.read.iter().cloned().collect::<Vec<_>>(),
            ["src/f0.rs", "src/f2.rs"]
        );
        let s = offline_summary(&msgs, &ops);
        assert!(s.contains("- request 0"));
        assert!(s.contains("<modified-files>\nsrc/f1.rs\nsrc/f3.rs"));
    }

    #[test]
    fn repeated_offline_compaction_keeps_original_requests() {
        let first = offline_summary(
            &[
                Message::user("migrate the database"),
                Message::user("also add tests"),
            ],
            &FileOps::default(),
        );
        let second_input = vec![
            crate::session::summary_message(&first),
            Message::user("now fix CI"),
        ];
        let second = offline_summary(&second_input, &FileOps::default());
        assert!(second.contains("- migrate the database"));
        assert!(second.contains("- also add tests"));
        assert!(second.contains("- now fix CI"));
        assert!(
            !second.contains("- <summary>"),
            "the previous summary is merged, not listed as a request"
        );
        let model_written =
            crate::session::summary_message("## Goal\nShip payments v1\n\n## Progress\nhalf done");
        let merged = offline_summary(
            &[model_written, Message::user("continue")],
            &FileOps::default(),
        );
        assert!(merged.contains("- (earlier) Ship payments v1"));
    }

    #[tokio::test]
    async fn compact_summarizes_old_messages_with_the_model() {
        let script = json!(["## Goal\nShip it"]).to_string();
        let p = crate::provider::scripted::ScriptedProvider::from_json(&script).unwrap();
        let mut m = model();
        m.provider = "test-llm".into();
        let msgs: Vec<Message> = (0..10).flat_map(|i| turn(i, 4000)).collect();
        let c = compact(
            &p,
            &m,
            &msgs,
            5000,
            Some("focus on tests"),
            &AbortSignal::new(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(c.summary.starts_with("## Goal\nShip it"));
        assert!(c.summary.contains("<modified-files>"));
        let sent = p.requests()[0][0].plain_text();
        assert!(sent.contains("[User]: request 0"));
        assert!(sent.contains("focus on tests"));
        assert!(
            sent.contains("chars omitted"),
            "long tool output is shortened"
        );
    }
}
