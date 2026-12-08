use serde_json::Value;

/// Deterministic secret redactor for logs, tool event summaries, and audit exports.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    registered_secrets: Vec<String>,
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_secret(&mut self, secret: impl Into<String>) {
        let s = secret.into();
        if s.len() >= 4 && !self.registered_secrets.contains(&s) {
            self.registered_secrets.push(s);
        }
    }

    pub fn redact_str(&self, input: &str) -> String {
        let mut out = input.to_string();
        for sec in &self.registered_secrets {
            if !sec.is_empty() {
                out = out.replace(sec, "[REDACTED]");
            }
        }
        for prefix in [
            "sk-ant-",
            "sk-proj-",
            "sk-",
            "ghp_",
            "gho_",
            "ghu_",
            "ghs_",
            "github_pat_",
            "AIza",
            "xoxb-",
            "AKIA",
        ] {
            out = scrub_token_prefix(&out, prefix);
        }
        out = scrub_key_value(&out, "Bearer ");
        out = scrub_key_value(&out, "ANTHROPIC_API_KEY=");
        out = scrub_key_value(&out, "OPENAI_API_KEY=");
        out = scrub_key_value(&out, "GEMINI_API_KEY=");
        out = scrub_key_value(&out, "GITHUB_TOKEN=");
        out = scrub_key_value(&out, "GH_TOKEN=");
        out
    }

    pub fn redact_json(&self, val: &Value) -> Value {
        match val {
            Value::String(s) => Value::String(self.redact_str(s)),
            Value::Array(arr) => Value::Array(arr.iter().map(|v| self.redact_json(v)).collect()),
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (k, v) in map {
                    let kl = k.to_ascii_lowercase();
                    if kl.contains("token")
                        || kl.contains("secret")
                        || kl.contains("api_key")
                        || kl.contains("password")
                        || kl.contains("authorization")
                    {
                        out.insert(k.clone(), Value::String("[REDACTED]".into()));
                    } else {
                        out.insert(k.clone(), self.redact_json(v));
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=')
}

fn scrub_token_prefix(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        result.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + prefix.len()..];
        let token_len = after_prefix
            .chars()
            .take_while(|c| is_token_char(*c))
            .map(char::len_utf8)
            .sum::<usize>();
        if token_len >= 6 {
            result.push_str("[REDACTED]");
            rest = &after_prefix[token_len..];
        } else {
            result.push_str(prefix);
            rest = after_prefix;
        }
    }
    result.push_str(rest);
    result
}

fn scrub_key_value(input: &str, marker: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(marker) {
        result.push_str(&rest[..idx + marker.len()]);
        let after = &rest[idx + marker.len()..];
        let val_len = after
            .chars()
            .take_while(|c| is_token_char(*c))
            .map(char::len_utf8)
            .sum::<usize>();
        if val_len > 0 {
            result.push_str("[REDACTED]");
            rest = &after[val_len..];
        } else {
            rest = after;
        }
    }
    result.push_str(rest);
    result
}
