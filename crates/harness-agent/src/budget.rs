//! Token budget for the conversation sent to the model.
//!
//! Three layers, from cheap to expensive:
//!
//! 1. **Dedupe** (when a result is created): a tool output identical to an
//!    earlier, still visible one is replaced by a pointer to it.
//! 2. **Observation masking** (before each request): once the conversation
//!    passes `maskStartTokens`, the oldest large tool outputs are replaced
//!    in the request by a one-line summary with a `recall` id, until it is
//!    under the target. The session file keeps the full outputs; masked ids
//!    stay masked, so the request prefix (and the provider's prompt cache)
//!    changes only when a new batch is masked.
//! 3. **Compaction** (existing): past `contextWindow - reserveTokens`, old
//!    messages become a summary plus the structured task state.
//!
//! The `recall` tool returns a hidden output again by id, or lists stored
//! outputs that match a query.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::tools::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_str, clip_line};
use crate::types::{Content, Message, ToolCall, estimate_message_tokens};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContextSettings {
    /// Hide old tool outputs when the conversation is large.
    pub mask_observations: bool,
    /// Start masking above this many tokens (default: 45% of the window, at most 64k).
    pub mask_start_tokens: Option<u32>,
    /// Mask down to this fraction of the start threshold.
    pub mask_target_ratio: f32,
    /// The most recent tool results are never masked.
    pub keep_recent_results: usize,
    /// Outputs shorter than this are never masked.
    pub min_mask_chars: usize,
    /// Replace an output identical to an earlier visible one by a pointer.
    pub dedupe: bool,
    /// Repeat the task-state digest every this many tool turns (0 = never).
    pub recite_every: u32,
    /// Tell the model when the evidence shows its plan is out of date
    /// (steps closed while checks fail, repeated failures, edits with no
    /// step in progress).
    pub adaptive_plan: bool,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            mask_observations: true,
            mask_start_tokens: None,
            mask_target_ratio: 0.7,
            keep_recent_results: 6,
            min_mask_chars: 1200,
            dedupe: true,
            recite_every: 6,
            adaptive_plan: true,
        }
    }
}

impl ContextSettings {
    pub fn mask_start(&self, window: u32) -> u64 {
        self.mask_start_tokens
            .map(u64::from)
            .unwrap_or_else(|| (u64::from(window) * 45 / 100).min(64_000))
            .max(1000)
    }
}

#[derive(Debug, Clone)]
struct Obs {
    tool: String,
    summary: String,
    text: String,
}

/// Full tool outputs by call id, for `recall` and dedupe.
#[derive(Debug, Default)]
pub struct ObservationStore {
    entries: HashMap<String, Obs>,
    order: VecDeque<String>,
    bytes: usize,
    /// Output hash → call id of a visible earlier output.
    seen: HashMap<[u8; 32], String>,
    masked: HashSet<String>,
    /// Tokens saved by masking in the last view.
    pub saved_tokens: u64,
}

const STORE_BYTES: usize = 16 * 1024 * 1024;

fn hash(tool: &str, text: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(tool.as_bytes());
    h.update([0]);
    h.update(text.as_bytes());
    h.finalize().into()
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl ObservationStore {
    pub fn new() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::default()))
    }

    pub fn insert(&mut self, id: &str, tool: &str, summary: &str, text: &str) {
        if self.entries.contains_key(id) {
            return;
        }
        self.bytes += text.len();
        self.entries.insert(
            id.to_string(),
            Obs {
                tool: tool.into(),
                summary: summary.into(),
                text: text.into(),
            },
        );
        self.order.push_back(id.to_string());
        while self.bytes > STORE_BYTES
            && let Some(old) = self.order.pop_front()
        {
            if let Some(o) = self.entries.remove(&old) {
                self.bytes -= o.text.len();
            }
        }
    }

    /// Registers a new output. Returns the id of an identical visible
    /// earlier output, if there is one.
    pub fn dedupe(&mut self, id: &str, tool: &str, summary: &str, text: &str) -> Option<String> {
        self.insert(id, tool, summary, text);
        let h = hash(tool, text);
        match self.seen.get(&h) {
            Some(prev) if prev != id && !self.masked.contains(prev) => Some(prev.clone()),
            _ => {
                self.seen.insert(h, id.to_string());
                None
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<(String, String, String)> {
        self.entries
            .get(id)
            .map(|o| (o.tool.clone(), o.summary.clone(), o.text.clone()))
    }

    pub fn masked_count(&self) -> usize {
        self.masked.len()
    }

    /// After compaction the earlier outputs are gone from the context:
    /// nothing visible to point at, nothing to keep masked.
    pub fn reset_visibility(&mut self) {
        self.seen.clear();
        self.masked.clear();
        self.saved_tokens = 0;
    }

    /// Stored outputs whose text or summary contains every query word.
    pub fn search(&self, query: &str, limit: usize) -> Vec<(String, String, String, usize)> {
        let words: Vec<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        self.order
            .iter()
            .rev()
            .filter_map(|id| self.entries.get(id).map(|o| (id, o)))
            .filter(|(_, o)| {
                let hay = format!("{} {}", o.summary, o.text).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .take(limit)
            .map(|(id, o)| (id.clone(), o.tool.clone(), o.summary.clone(), o.text.len()))
            .collect()
    }
}

fn stub(tool: &str, summary: &str, text: &str, id: &str) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('['))
        .unwrap_or("");
    format!(
        "[Earlier output hidden to save context: {tool} {} — {} chars, starting \"{}\". Call recall with id \"{id}\" if you need it again.]",
        clip_line(summary, 100),
        text.len(),
        clip_line(first, 100)
    )
}

/// The messages to send: masked outputs replaced by stubs. `summarize`
/// gives a tool call's one-line summary. `overhead` is the system prompt
/// and tool schema tokens.
pub fn view(
    messages: &[Message],
    store: &Mutex<ObservationStore>,
    cfg: &ContextSettings,
    window: u32,
    overhead: u64,
    summarize: &dyn Fn(&ToolCall) -> String,
) -> (Vec<Message>, usize) {
    let Ok(mut st) = store.lock() else {
        return (messages.to_vec(), 0);
    };
    if !cfg.mask_observations {
        return (messages.to_vec(), 0);
    }
    let calls: HashMap<&str, &ToolCall> = messages
        .iter()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(a.tool_calls()),
            _ => None,
        })
        .flatten()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let result_idx: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::ToolResult(_)))
        .map(|(i, _)| i)
        .collect();
    let protected: HashSet<usize> = result_idx
        .iter()
        .rev()
        .take(cfg.keep_recent_results)
        .copied()
        .collect();
    let tokens_of = |i: usize, masked: &HashSet<String>| -> u64 {
        match &messages[i] {
            Message::ToolResult(r) if masked.contains(&r.tool_call_id) => 60,
            m => estimate_message_tokens(m),
        }
    };
    let mut total: u64 = overhead
        + (0..messages.len())
            .map(|i| tokens_of(i, &st.masked))
            .sum::<u64>();
    let start = cfg.mask_start(window);
    let mut newly = 0usize;
    if total > start {
        let target = (start as f32 * cfg.mask_target_ratio.clamp(0.2, 1.0)) as u64;
        for &i in &result_idx {
            if total <= target {
                break;
            }
            let Message::ToolResult(r) = &messages[i] else {
                continue;
            };
            if protected.contains(&i) || st.masked.contains(&r.tool_call_id) {
                continue;
            }
            let text = text_of(&r.content);
            if text.len() < cfg.min_mask_chars
                && !r.content.iter().any(|c| matches!(c, Content::Image { .. }))
            {
                continue;
            }
            let before = estimate_message_tokens(&messages[i]);
            let summary = calls
                .get(r.tool_call_id.as_str())
                .map(|c| summarize(c))
                .unwrap_or_default();
            st.insert(&r.tool_call_id, &r.tool_name, &summary, &text);
            st.masked.insert(r.tool_call_id.clone());
            st.seen.retain(|_, v| v != &r.tool_call_id);
            total = total.saturating_sub(before.saturating_sub(60));
            newly += 1;
        }
    }
    if st.masked.is_empty() {
        st.saved_tokens = 0;
        return (messages.to_vec(), 0);
    }
    let mut saved = 0u64;
    let out: Vec<Message> = messages
        .iter()
        .map(|m| match m {
            Message::ToolResult(r) if st.masked.contains(&r.tool_call_id) => {
                let text = text_of(&r.content);
                let summary = calls
                    .get(r.tool_call_id.as_str())
                    .map(|c| summarize(c))
                    .unwrap_or_default();
                // Make sure recall can find it after a resume.
                st.insert(&r.tool_call_id, &r.tool_name, &summary, &text);
                let mut r2 = r.clone();
                r2.content = vec![Content::text(stub(
                    &r.tool_name,
                    &summary,
                    &text,
                    &r.tool_call_id,
                ))];
                saved += estimate_message_tokens(m).saturating_sub(60);
                Message::ToolResult(r2)
            }
            other => other.clone(),
        })
        .collect();
    st.saved_tokens = saved;
    (out, newly)
}

/// `recall`: a hidden or earlier tool output by id, or a search over them.
pub struct RecallTool;

impl Tool for RecallTool {
    fn name(&self) -> &'static str {
        "recall"
    }

    fn description(&self) -> String {
        "Bring back an earlier tool output that was hidden to save context. id: the id shown in the hidden-output note. \
         query: words to find among earlier outputs (lists ids). Prefer re-reading a file when it may have changed."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "query": {"type": "string"}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        arg_str(args, "id")
            .or_else(|| arg_str(args, "query"))
            .unwrap_or("?")
            .to_string()
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        _abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Ok(st) = ctx.observations.lock() else {
                return ToolOutput::error("observation store unavailable");
            };
            if let Some(id) = arg_str(&args, "id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return match st.get(id) {
                    Some((tool, summary, text)) => {
                        ToolOutput::text(format!("{tool} {summary}:\n{text}"))
                            .with_details(json!({"id": id, "tool": tool}))
                    }
                    None => ToolOutput::error(format!(
                        "no stored output with id '{id}' (outputs from before a compaction or restart may be gone; run the tool again)"
                    )),
                };
            }
            let Some(q) = arg_str(&args, "query").filter(|q| !q.trim().is_empty()) else {
                return ToolOutput::error("recall needs id or query");
            };
            let hits = st.search(q, 10);
            if hits.is_empty() {
                return ToolOutput::text(format!("No earlier output contains '{q}'."));
            }
            let mut s = String::from("Earlier outputs (newest first):\n");
            for (id, tool, summary, n) in hits {
                s.push_str(&format!(
                    "  {id}: {tool} {} ({n} chars)\n",
                    clip_line(&summary, 100)
                ));
            }
            ToolOutput::text(s.trim_end())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AssistantMessage, ToolResultMessage};

    fn call(id: &str) -> Message {
        let mut a = AssistantMessage::empty(
            &crate::ModelRegistry::default()
                .find("scripted/scripted")
                .unwrap(),
        );
        a.content.push(Content::ToolCall(ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: json!({"path": format!("{id}.rs")}),
        }));
        Message::Assistant(a)
    }

    fn result(id: &str, n: usize) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![Content::text(format!("fn {id}() {{}}\n{}", "x".repeat(n)))],
            is_error: false,
            details: None,
            timestamp: 0,
        })
    }

    fn conv(n: usize, size: usize) -> Vec<Message> {
        let mut v = vec![Message::user("go")];
        for i in 0..n {
            v.push(call(&format!("c{i}")));
            v.push(result(&format!("c{i}"), size));
        }
        v
    }

    #[test]
    fn masks_oldest_large_outputs_and_keeps_them_masked() {
        let store = ObservationStore::new();
        let cfg = ContextSettings {
            mask_start_tokens: Some(5000),
            keep_recent_results: 2,
            ..Default::default()
        };
        let summarize = |c: &ToolCall| c.arguments["path"].as_str().unwrap_or("").to_string();
        let msgs = conv(10, 4000);
        let (v, newly) = view(&msgs, &store, &cfg, 200_000, 0, &summarize);
        assert!(newly >= 5, "{newly}");
        let texts: Vec<String> = v
            .iter()
            .filter_map(|m| match m {
                Message::ToolResult(r) => Some(r.text()),
                _ => None,
            })
            .collect();
        assert!(texts[0].starts_with("[Earlier output hidden to save context: read c0.rs — 4011 chars, starting \"fn c0() {}\". Call recall with id \"c0\""), "{}", texts[0]);
        assert!(
            !texts[9].starts_with("[Earlier") && !texts[8].starts_with("[Earlier"),
            "recent results stay"
        );
        let est: u64 = v.iter().map(estimate_message_tokens).sum();
        assert!(est <= 5000, "{est}");
        // Same input: same view, nothing newly masked (stable prefix).
        let (v2, again) = view(&msgs, &store, &cfg, 200_000, 0, &summarize);
        assert_eq!(again, 0);
        assert_eq!(v2.len(), v.len());
        assert!(store.lock().unwrap().saved_tokens > 0);
        // Small conversations are untouched.
        let small = ObservationStore::new();
        let short = conv(2, 100);
        let (v3, n3) = view(&short, &small, &cfg, 200_000, 0, &summarize);
        assert_eq!((n3, v3), (0, short));
        assert_eq!(store.lock().unwrap().get("c0").unwrap().2.len(), 4011);
        store.lock().unwrap().reset_visibility();
        assert_eq!(store.lock().unwrap().masked_count(), 0);
    }

    #[test]
    fn dedupe_points_at_visible_identical_outputs() {
        let mut st = ObservationStore::default();
        assert_eq!(st.dedupe("a", "git", "status", "M a.rs"), None);
        assert_eq!(
            st.dedupe("b", "git", "status", "M a.rs").as_deref(),
            Some("a")
        );
        assert_eq!(
            st.dedupe("c", "read", "x", "M a.rs"),
            None,
            "different tool"
        );
        st.masked.insert("a".into());
        st.seen.retain(|_, v| v != "a");
        assert_eq!(
            st.dedupe("d", "git", "status", "M a.rs"),
            None,
            "a masked output is not a target"
        );
        assert_eq!(st.search("a.rs", 10).len(), 4);
    }

    #[tokio::test]
    async fn recall_by_id_and_query() {
        let ws = crate::tools::testutil::TempWs::new("recall");
        let ctx = ws.ctx();
        ctx.observations
            .lock()
            .unwrap()
            .insert("c1", "read", "src/a.rs", "fn verify() {}");
        let out = crate::tools::testutil::run(&RecallTool, json!({"id": "c1"}), &ctx).await;
        assert_eq!(out.text_content(), "read src/a.rs:\nfn verify() {}");
        let q = crate::tools::testutil::run(&RecallTool, json!({"query": "verify"}), &ctx).await;
        assert!(q.text_content().contains("c1: read src/a.rs"));
        assert!(
            crate::tools::testutil::run(&RecallTool, json!({"id": "zz"}), &ctx)
                .await
                .is_error
        );
    }
}
