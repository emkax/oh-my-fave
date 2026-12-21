//! Secret redaction for tool output before it reaches the model, the
//! session file or the screen.

const TOKEN_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-or-",
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "ASIA",
    "AIza",
    "gsk_",
    "xai-",
    "oc_sk_",
    "cmd_",
    "hf_",
    "nvapi-",
    "pplx-",
    "fw_",
    "csk-",
    "tgp_v1_",
    "vck_",
];
const KEY_MARKERS: &[&str] = &[
    "API_KEY=",
    "_TOKEN=",
    "SECRET=",
    "PASSWORD=",
    "Authorization: Bearer ",
    "authorization: bearer ",
    "x-api-key: ",
];
const MASK: &str = "[REDACTED]";

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=')
}

#[derive(Debug, Clone, Default)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    /// Redacts known token shapes plus the current values of the given env vars.
    pub fn from_env(names: &[String]) -> Self {
        let mut r = Self::default();
        for n in names {
            if let Ok(v) = std::env::var(n) {
                r.add_secret(v);
            }
        }
        r
    }

    pub fn add_secret(&mut self, secret: impl Into<String>) {
        let s = secret.into();
        if s.len() >= 8 && !self.secrets.contains(&s) {
            self.secrets.push(s);
        }
    }

    pub fn redact(&self, input: &str) -> String {
        let mut out = input.to_string();
        for s in &self.secrets {
            if out.contains(s.as_str()) {
                out = out.replace(s.as_str(), MASK);
            }
        }
        for p in TOKEN_PREFIXES {
            if out.contains(p) {
                out = scrub_prefixed(&out, p);
            }
        }
        for m in KEY_MARKERS {
            if out.contains(m) {
                out = scrub_after(&out, m);
            }
        }
        if out.contains("-----BEGIN") && out.contains("PRIVATE KEY-----") {
            out = scrub_pem(&out);
        }
        out
    }
}

fn scrub_prefixed(input: &str, prefix: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        // Only match at a token boundary so words like "task-" are left alone.
        let boundary = rest[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !is_token_char(c));
        result.push_str(&rest[..idx]);
        let after = &rest[idx + prefix.len()..];
        let len: usize = after
            .chars()
            .take_while(|c| is_token_char(*c))
            .map(char::len_utf8)
            .sum();
        if boundary && len >= 12 {
            result.push_str(MASK);
            rest = &after[len..];
        } else {
            result.push_str(prefix);
            rest = after;
        }
    }
    result.push_str(rest);
    result
}

fn scrub_after(input: &str, marker: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(marker) {
        result.push_str(&rest[..idx + marker.len()]);
        let after = &rest[idx + marker.len()..];
        let after_q = after
            .strip_prefix('"')
            .or_else(|| after.strip_prefix('\''))
            .unwrap_or(after);
        let skipped = after.len() - after_q.len();
        let len: usize = after_q
            .chars()
            .take_while(|c| is_token_char(*c))
            .map(char::len_utf8)
            .sum();
        if len >= 4 {
            result.push_str(&after[..skipped]);
            result.push_str(MASK);
            rest = &after_q[len..];
        } else {
            rest = after;
        }
    }
    result.push_str(rest);
    result
}

fn scrub_pem(input: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in input.split_inclusive('\n') {
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY-----") {
            inside = true;
            out.push_str(line);
            out.push_str(MASK);
            out.push('\n');
            continue;
        }
        if inside && line.contains("-----END") {
            inside = false;
        }
        if !inside {
            out.push_str(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_markers_registered_values_and_pem_blocks() {
        let mut r = Redactor::default();
        r.add_secret("hunter2hunter2");
        let text = "key sk-ant-api03-abcdefghijklmnop and ghp_ABCDEFGHIJKLMNOP1234\n\
                    OPENAI_API_KEY=\"abc123xyz\" pw hunter2hunter2\n\
                    Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.x.y\n\
                    -----BEGIN RSA PRIVATE KEY-----\nMIIEow\nAAAA\n-----END RSA PRIVATE KEY-----\nafter";
        let out = r.redact(text);
        for leaked in [
            "abcdefghijklmnop",
            "ABCDEFGHIJKLMNOP1234",
            "abc123xyz",
            "hunter2hunter2",
            "eyJhbGci",
            "MIIEow",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked} in {out}");
        }
        assert!(out.contains("OPENAI_API_KEY=\"[REDACTED]"));
        assert!(out.ends_with("after"));
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        let r = Redactor::default();
        let text = "task-list ask-me sk- short AKIA";
        assert_eq!(r.redact(text), text);
    }
}
