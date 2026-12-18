//! Conversation types. The JSON shape matches Pi's `AgentMessage` so
//! sessions and RPC payloads are interchangeable with Pi clients.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::model::ModelInfo;

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Content {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        redacted: bool,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    ToolCall(ToolCall),
}

impl Content {
    pub fn text(s: impl Into<String>) -> Self {
        Self::Text { text: s.into() }
    }
}

/// Accepts either a plain string or an array of content blocks.
fn string_or_blocks<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Content>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Str(String),
        Blocks(Vec<Content>),
    }
    Ok(match Either::deserialize(d)? {
        Either::Str(s) => vec![Content::Text { text: s }],
        Either::Blocks(b) => b,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    #[default]
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Cost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total_tokens: u64,
    pub cost: Cost,
}

impl Usage {
    /// Fills `total_tokens` and `cost` from token counts and the model's per-million prices.
    pub fn finalize(&mut self, model: &ModelInfo) {
        self.total_tokens = self.input + self.output + self.cache_read + self.cache_write;
        let m = 1_000_000.0;
        self.cost.input = self.input as f64 * model.cost.input / m;
        self.cost.output = self.output as f64 * model.cost.output / m;
        self.cost.cache_read = self.cache_read as f64 * model.cost.cache_read / m;
        self.cost.cache_write = self.cache_write as f64 * model.cost.cache_write / m;
        self.cost.total =
            self.cost.input + self.cost.output + self.cost.cache_read + self.cost.cache_write;
    }

    pub fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.total_tokens += other.total_tokens;
        self.cost.input += other.cost.input;
        self.cost.output += other.cost.output;
        self.cost.cache_read += other.cost.cache_read;
        self.cost.cache_write += other.cost.cache_write;
        self.cost.total += other.cost.total;
    }

    /// Tokens that occupied the context window for this request.
    pub fn context_tokens(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.output
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    #[serde(deserialize_with = "string_or_blocks")]
    pub content: Vec<Content>,
    #[serde(default = "now_ms")]
    pub timestamp: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    pub content: Vec<Content>,
    #[serde(default)]
    pub api: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub stop_reason: StopReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default = "now_ms")]
    pub timestamp: i64,
}

impl AssistantMessage {
    pub fn empty(model: &ModelInfo) -> Self {
        Self {
            content: Vec::new(),
            api: model.api.as_str().to_string(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_ms(),
        }
    }

    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn tool_calls(&self) -> Vec<&ToolCall> {
        self.content
            .iter()
            .filter_map(|c| match c {
                Content::ToolCall(tc) => Some(tc),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(deserialize_with = "string_or_blocks")]
    pub content: Vec<Content>,
    #[serde(default)]
    pub is_error: bool,
    /// UI-only data such as diffs. Never sent to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default = "now_ms")]
    pub timestamp: i64,
}

impl ToolResultMessage {
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role")]
pub enum Message {
    #[serde(rename = "user")]
    User(UserMessage),
    #[serde(rename = "assistant")]
    Assistant(AssistantMessage),
    #[serde(rename = "toolResult")]
    ToolResult(ToolResultMessage),
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self::User(UserMessage {
            content: vec![Content::text(text)],
            timestamp: now_ms(),
        })
    }

    pub fn role(&self) -> &'static str {
        match self {
            Self::User(_) => "user",
            Self::Assistant(_) => "assistant",
            Self::ToolResult(_) => "toolResult",
        }
    }

    /// All text in the message, for previews, search and token estimates.
    pub fn plain_text(&self) -> String {
        match self {
            Self::User(u) => u
                .content
                .iter()
                .filter_map(|c| match c {
                    Content::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Self::Assistant(a) => a.text(),
            Self::ToolResult(t) => t.text(),
        }
    }
}

/// A tool declaration sent to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// Rough token estimate: about 4 characters per token, plus a small per-message overhead.
pub fn estimate_tokens(messages: &[Message]) -> u64 {
    messages.iter().map(estimate_message_tokens).sum()
}

pub fn estimate_message_tokens(m: &Message) -> u64 {
    let chars: usize = match m {
        Message::User(u) => u.content.iter().map(content_chars).sum(),
        Message::Assistant(a) => a.content.iter().map(content_chars).sum(),
        Message::ToolResult(t) => t.content.iter().map(content_chars).sum(),
    };
    (chars as u64).div_ceil(4) + 4
}

fn content_chars(c: &Content) -> usize {
    match c {
        Content::Text { text } => text.len(),
        Content::Thinking { thinking, .. } => thinking.len(),
        // Images are billed by size; ~1.5k tokens is typical for screenshots.
        Content::Image { .. } => 6000,
        Content::ToolCall(tc) => tc.name.len() + tc.arguments.to_string().len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn messages_roundtrip_in_pi_json_shape() {
        let raw = json!([
            {"role":"user","content":"Hello","timestamp":1},
            {"role":"assistant","content":[{"type":"text","text":"Hi"},{"type":"toolCall","id":"c1","name":"read","arguments":{"path":"a.rs"}}],"api":"anthropic-messages","provider":"anthropic","model":"m","usage":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":3,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"toolUse","timestamp":2},
            {"role":"toolResult","toolCallId":"c1","toolName":"read","content":[{"type":"text","text":"fn main(){}"}],"isError":false,"timestamp":3}
        ]);
        let msgs: Vec<Message> = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(msgs.len(), 3);
        match &msgs[1] {
            Message::Assistant(a) => {
                assert_eq!(a.stop_reason, StopReason::ToolUse);
                assert_eq!(a.tool_calls()[0].name, "read");
                assert_eq!(a.text(), "Hi");
            }
            other => panic!("unexpected {other:?}"),
        }
        let back = serde_json::to_value(&msgs).unwrap();
        assert_eq!(back[1]["stopReason"], "toolUse");
        assert_eq!(back[1]["content"][1]["type"], "toolCall");
        assert_eq!(back[2]["toolCallId"], "c1");
        assert_eq!(back[0]["content"][0]["text"], "Hello");
    }

    #[test]
    fn token_estimate_is_monotonic_in_text_size() {
        let small = estimate_tokens(&[Message::user("abcd")]);
        let big = estimate_tokens(&[Message::user("abcd".repeat(1000))]);
        assert!(big > small * 100);
    }
}
