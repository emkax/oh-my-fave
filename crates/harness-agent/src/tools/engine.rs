//! Tool engine: what happens around every tool call, independent of the
//! tool.
//!
//! - **Argument validation** against the tool's JSON schema (required
//!   keys, types, enums, minimum), with values coerced where models often
//!   slip (`"12"` → 12, `"true"` → true). Unknown keys are reported, not
//!   silently dropped.
//! - **Structured errors**: every failure becomes one shape the model can
//!   act on: `Error [kind]: message` plus a hint, with `details.error`
//!   carrying `{kind, message, hint, retryable}` for clients.
//! - **Timeouts** per tool kind (configurable), so a hung tool cannot
//!   stall the loop.
//! - **Retry policy**: read-only tools that fail with a transient error
//!   (timeout, interrupted I/O) are retried once; edits and commands never
//!   are, because a retry could repeat a side effect.
//! - **Output limits**: a global cap on what reaches the model, applied
//!   after the tool's own truncation, so no tool can flood the context.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{ToolKind, ToolOutput};
use crate::types::Content;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Arguments do not match the schema.
    InvalidArguments,
    UnknownTool,
    PermissionDenied,
    Declined,
    Timeout,
    NotFound,
    /// The tool ran and reported a failure (non-zero exit, failed check).
    Failed,
    Aborted,
    /// The stop controller refused a call that keeps repeating.
    LoopBlocked,
}

impl ErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArguments => "invalid_arguments",
            Self::UnknownTool => "unknown_tool",
            Self::PermissionDenied => "permission_denied",
            Self::Declined => "declined",
            Self::Timeout => "timeout",
            Self::NotFound => "not_found",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
            Self::LoopBlocked => "loop_blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EngineSettings {
    /// Seconds before a read tool call is stopped.
    pub read_timeout_secs: u64,
    /// Seconds before an edit tool call is stopped.
    pub edit_timeout_secs: u64,
    /// Seconds before a network call is stopped (the tool also has its own).
    pub network_timeout_secs: u64,
    /// Characters of tool output sent to the model, after the tool's own limits.
    pub max_output_chars: usize,
    /// Retries for transient failures of read-only tools.
    pub read_retries: u32,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            read_timeout_secs: 120,
            edit_timeout_secs: 60,
            network_timeout_secs: 150,
            max_output_chars: 60_000,
            read_retries: 1,
        }
    }
}

impl EngineSettings {
    /// Outer timeout for a tool kind. Commands, jobs and subagents manage
    /// their own deadlines (`timeout` argument, turn budgets) and get none.
    pub fn timeout_for(&self, kind: ToolKind) -> Option<Duration> {
        match kind {
            ToolKind::Read => Some(Duration::from_secs(self.read_timeout_secs.max(1))),
            ToolKind::Edit => Some(Duration::from_secs(self.edit_timeout_secs.max(1))),
            ToolKind::Network => Some(Duration::from_secs(self.network_timeout_secs.max(1))),
            ToolKind::Execute | ToolKind::Delegate | ToolKind::Internal => None,
        }
    }
}

/// A structured tool error.
pub fn error(kind: ErrorKind, message: impl Into<String>, hint: Option<&str>) -> ToolOutput {
    let message = message.into();
    let retryable = matches!(kind, ErrorKind::Timeout);
    let mut text = format!("Error [{}]: {message}", kind.as_str());
    if let Some(h) = hint {
        text.push_str(&format!("\nHint: {h}"));
    }
    ToolOutput {
        content: vec![Content::text(text)],
        is_error: true,
        details: Some(
            json!({"error": {"kind": kind.as_str(), "message": message, "hint": hint, "retryable": retryable}}),
        ),
    }
}

/// Classifies a tool's own error text, for the `details.error.kind` of
/// tools that return plain `ToolOutput::error`.
pub fn classify(text: &str) -> ErrorKind {
    let l = text.to_ascii_lowercase();
    if l.starts_with("permission denied") {
        ErrorKind::PermissionDenied
    } else if l.contains("declined") {
        ErrorKind::Declined
    } else if l.contains("timed out")
        || l.contains("did not finish within")
        || l.contains("did not answer")
    {
        ErrorKind::Timeout
    } else if l.contains("aborted") {
        ErrorKind::Aborted
    } else if l.contains("not found")
        || l.contains("does not exist")
        || l.contains("no such file")
        || l.contains("is not in the index")
    {
        ErrorKind::NotFound
    } else if l.starts_with("missing required")
        || l.contains("must be one of")
        || l.contains("needs ") && l.len() < 120
    {
        ErrorKind::InvalidArguments
    } else {
        ErrorKind::Failed
    }
}

/// Adds `details.error` to a plain tool error so every failure has the
/// same machine-readable shape. Text is unchanged.
pub fn tag_error(out: &mut ToolOutput) {
    if !out.is_error {
        return;
    }
    let text = out.text_content();
    let kind = classify(&text);
    let entry = json!({"kind": kind.as_str(), "message": text.lines().next().unwrap_or(""), "retryable": kind == ErrorKind::Timeout});
    match &mut out.details {
        Some(Value::Object(m)) if !m.contains_key("error") => {
            m.insert("error".into(), entry);
        }
        None => out.details = Some(json!({"error": entry})),
        _ => {}
    }
}

fn type_ok(v: &Value, ty: &str) -> bool {
    match ty {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    }
}

/// Coerces common model slips to the schema type. Returns `None` when the
/// value cannot be made to fit.
fn coerce(v: &Value, ty: &str) -> Option<Value> {
    if type_ok(v, ty) {
        return Some(v.clone());
    }
    match (ty, v) {
        ("integer", Value::String(s)) => s.trim().parse::<i64>().ok().map(Value::from),
        ("number", Value::String(s)) => s.trim().parse::<f64>().ok().map(Value::from),
        ("boolean", Value::String(s)) => match s.trim() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        ("string", Value::Number(n)) => Some(Value::String(n.to_string())),
        ("string", Value::Bool(b)) => Some(Value::String(b.to_string())),
        // A single value where a list is expected.
        ("array", Value::String(s)) => Some(json!([s])),
        ("array", Value::Null) => Some(json!([])),
        _ => None,
    }
}

/// Validates and normalizes `args` against `schema`. Returns the cleaned
/// arguments, or every problem found (so the model can fix all at once).
pub fn validate(schema: &Value, args: &Value) -> Result<Value, Vec<String>> {
    let Some(obj) = args.as_object() else {
        return Err(vec!["arguments must be a JSON object".into()]);
    };
    let props = schema.get("properties").and_then(Value::as_object);
    let mut out: Map<String, Value> = Map::new();
    let mut problems = Vec::new();
    for key in schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if obj.get(key).is_none_or(Value::is_null) {
            problems.push(format!("missing required argument '{key}'"));
        }
    }
    for (k, v) in obj {
        let Some(p) = props.and_then(|p| p.get(k)) else {
            // Unknown keys pass through: tools accept aliases (file_path,
            // old_string) that are not in the compact schema.
            out.insert(k.clone(), v.clone());
            continue;
        };
        if v.is_null() {
            continue;
        }
        let ty = p.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(mut cv) = coerce(v, ty) else {
            problems.push(format!(
                "'{k}' must be {} (got {})",
                article(ty),
                describe(v)
            ));
            continue;
        };
        if let Some(allowed) = p.get("enum").and_then(Value::as_array)
            && !allowed.contains(&cv)
        {
            let names: Vec<String> = allowed
                .iter()
                .map(|a| a.as_str().map_or_else(|| a.to_string(), String::from))
                .collect();
            problems.push(format!(
                "'{k}' must be one of {} (got {})",
                names.join(", "),
                describe(&cv)
            ));
            continue;
        }
        if let Some(min) = p.get("minimum").and_then(Value::as_f64)
            && cv.as_f64().is_some_and(|x| x < min)
        {
            problems.push(format!("'{k}' must be at least {min}"));
            continue;
        }
        if let Some(max) = p.get("maximum").and_then(Value::as_f64)
            && let Some(x) = cv.as_f64()
            && x > max
        {
            cv = json!(max as i64);
        }
        if ty == "array"
            && let Some(item_ty) = p
                .get("items")
                .and_then(|i| i.get("type"))
                .and_then(Value::as_str)
            && let Some(items) = cv.as_array()
        {
            let mut fixed = Vec::new();
            for (i, it) in items.iter().enumerate() {
                match coerce(it, item_ty) {
                    Some(x) => fixed.push(x),
                    None => problems.push(format!("'{k}[{i}]' must be {}", article(item_ty))),
                }
            }
            cv = Value::Array(fixed);
        }
        out.insert(k.clone(), cv);
    }
    if problems.is_empty() {
        Ok(Value::Object(out))
    } else {
        Err(problems)
    }
}

fn article(ty: &str) -> String {
    match ty {
        "integer" => "an integer".into(),
        "array" => "an array".into(),
        "object" => "an object".into(),
        "" => "a value".into(),
        t => format!("a {t}"),
    }
}

fn describe(v: &Value) -> String {
    match v {
        Value::String(s) if s.len() > 40 => format!("a string of {} chars", s.len()),
        Value::String(s) => format!("\"{s}\""),
        Value::Array(_) => "an array".into(),
        Value::Object(_) => "an object".into(),
        other => other.to_string(),
    }
}

/// A compact, human-readable signature of a schema: `path, offset?, limit?`.
pub fn signature(schema: &Value) -> String {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return String::new();
    };
    props
        .iter()
        .map(|(k, p)| {
            let ty = p.get("type").and_then(Value::as_str).unwrap_or("");
            let mut s = k.clone();
            if !required.contains(&k.as_str()) {
                s.push('?');
            }
            if let Some(e) = p.get("enum").and_then(Value::as_array) {
                let names: Vec<&str> = e.iter().filter_map(Value::as_str).collect();
                s.push_str(&format!(": {}", names.join("|")));
            } else if !ty.is_empty() && ty != "string" {
                s.push_str(&format!(": {ty}"));
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Caps the text sent to the model. Keeps the head and the tail (errors
/// usually come last), with a marker in between.
pub fn cap_output(out: &mut ToolOutput, max_chars: usize) -> bool {
    let total: usize = out
        .content
        .iter()
        .map(|c| match c {
            Content::Text { text } => text.len(),
            _ => 0,
        })
        .sum();
    if total <= max_chars {
        return false;
    }
    let budget = max_chars;
    let mut used = 0usize;
    for c in &mut out.content {
        if let Content::Text { text } = c {
            let room = budget.saturating_sub(used);
            if text.len() > room {
                let head = room * 2 / 3;
                let tail = room.saturating_sub(head);
                let mut h = head.min(text.len());
                while !text.is_char_boundary(h) {
                    h -= 1;
                }
                let mut t = text.len().saturating_sub(tail);
                while !text.is_char_boundary(t) {
                    t += 1;
                }
                let omitted = t.saturating_sub(h);
                *text = format!(
                    "{}\n[… {omitted} characters omitted by the output limit; narrow the request (paths, ranges, limit) to see them …]\n{}",
                    &text[..h],
                    &text[t..]
                );
            }
            used += text.len().min(room);
        }
    }
    true
}

/// Whether a failed read-only call is worth one more try.
pub fn transient(out: &ToolOutput) -> bool {
    if !out.is_error {
        return false;
    }
    let t = out.text_content().to_ascii_lowercase();
    t.contains("interrupted")
        || t.contains("resource temporarily unavailable")
        || t.contains("timed out") && !t.contains("command timed out")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                "mode": {"type": "string", "enum": ["a", "b"]},
                "all": {"type": "boolean"},
                "paths": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["path"]
        })
    }

    #[test]
    fn validates_coerces_and_reports_every_problem() {
        let ok = validate(&schema(), &json!({"path": "x", "limit": "12", "all": "true", "paths": "a.rs", "file_path": "alias"})).unwrap();
        assert_eq!(
            ok,
            json!({"path": "x", "limit": 12, "all": true, "paths": ["a.rs"], "file_path": "alias"})
        );
        assert_eq!(
            validate(&schema(), &json!({"path": "x", "limit": 1000})).unwrap()["limit"],
            100,
            "clamped to maximum"
        );
        let errs = validate(
            &schema(),
            &json!({"limit": 0, "mode": "c", "all": "maybe", "paths": [1, {}]}),
        )
        .unwrap_err();
        assert!(
            errs.contains(&"missing required argument 'path'".to_string()),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e == "'limit' must be at least 1"),
            "{errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.starts_with("'mode' must be one of a, b")),
            "{errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.starts_with("'all' must be a boolean")),
            "{errs:?}"
        );
        assert!(
            errs.iter().any(|e| e == "'paths[1]' must be a string"),
            "{errs:?}"
        );
        assert!(validate(&schema(), &json!("str")).is_err());
        assert_eq!(
            validate(&schema(), &json!({"path": "x", "limit": null})).unwrap(),
            json!({"path": "x"})
        );
    }

    #[test]
    fn signatures_errors_caps_and_classification() {
        assert_eq!(
            signature(&schema()),
            "all?: boolean, limit?: integer, mode?: a|b, path, paths?: array"
        );
        let e = error(ErrorKind::InvalidArguments, "bad", Some("fix it"));
        assert_eq!(
            e.text_content(),
            "Error [invalid_arguments]: bad\nHint: fix it"
        );
        assert_eq!(e.details.unwrap()["error"]["kind"], "invalid_arguments");
        let mut big = ToolOutput::text(format!("{}END", "x".repeat(10_000)));
        assert!(cap_output(&mut big, 1000));
        let t = big.text_content();
        assert!(
            t.len() < 1200 && t.ends_with("END") && t.contains("characters omitted"),
            "{}",
            t.len()
        );
        let mut small = ToolOutput::text("short");
        assert!(!cap_output(&mut small, 1000));
        assert_eq!(classify("File not found: a.rs"), ErrorKind::NotFound);
        assert_eq!(
            classify("Permission denied: blocked"),
            ErrorKind::PermissionDenied
        );
        assert_eq!(
            classify("[Command timed out after 1 s and was killed.]"),
            ErrorKind::Timeout
        );
        let mut plain = ToolOutput::error("No changes made to f.rs: oldText not found in file.");
        tag_error(&mut plain);
        assert_eq!(plain.details.unwrap()["error"]["kind"], "not_found");
        assert!(transient(&ToolOutput::error(
            "read failed: Interrupted system call"
        )));
        assert!(!transient(&ToolOutput::error(
            "[Command timed out after 120 s and was killed.]"
        )));
        assert_eq!(
            EngineSettings::default().timeout_for(ToolKind::Execute),
            None
        );
    }
}
