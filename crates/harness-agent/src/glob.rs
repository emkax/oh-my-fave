//! Glob patterns for `find`, `grep --glob`, gitignore rules and role write
//! scopes. Paths always use `/` separators.
//!
//! Supported: `*` (within one segment), `**` (any number of segments),
//! `?`, `[abc]`, `[!abc]`, `{a,b}` and `\` escapes.

use regex::Regex;

use crate::error::{AgentError, Result};

#[derive(Debug, Clone)]
pub struct Glob {
    pattern: String,
    re: Regex,
    /// True when the pattern has a `/`, so it matches whole relative paths
    /// rather than just the file name.
    has_slash: bool,
}

impl Glob {
    pub fn new(pattern: &str) -> Result<Self> {
        let re = Regex::new(&format!("^{}$", to_regex(pattern)))
            .map_err(|e| AgentError::Invalid(format!("invalid glob '{pattern}': {e}")))?;
        Ok(Self {
            pattern: pattern.to_string(),
            re,
            has_slash: pattern.contains('/'),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// Matches a relative path exactly.
    pub fn is_match(&self, path: &str) -> bool {
        self.re.is_match(path)
    }

    /// Matches like `find -name` when the pattern has no `/` (file name
    /// only), else the whole relative path.
    pub fn matches_path(&self, rel: &str) -> bool {
        if self.has_slash {
            self.re.is_match(rel)
        } else {
            self.re.is_match(rel.rsplit('/').next().unwrap_or(rel))
        }
    }
}

const META: &str = r".+()|^$#&-~";

pub fn to_regex(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() * 2);
    let mut i = 0;
    let mut brace_depth = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '*' if chars.get(i + 1) == Some(&'*') => {
                let at_start = i == 0 || chars[i - 1] == '/';
                if at_start && chars.get(i + 2) == Some(&'/') {
                    // `**/` matches zero or more whole directories.
                    out.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    out.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => {
                let mut j = i + 1;
                let negate = matches!(chars.get(j), Some('!') | Some('^'));
                if negate {
                    j += 1;
                }
                let start = j;
                if chars.get(j) == Some(&']') {
                    j += 1;
                }
                while j < chars.len() && chars[j] != ']' {
                    j += 1;
                }
                if j >= chars.len() {
                    out.push_str(r"\[");
                } else {
                    let body: String = chars[start..j]
                        .iter()
                        .map(|c| {
                            if *c == '\\' {
                                "\\\\".to_string()
                            } else {
                                c.to_string()
                            }
                        })
                        .collect();
                    out.push('[');
                    if negate {
                        out.push('^');
                    }
                    out.push_str(&body);
                    out.push(']');
                    i = j + 1;
                    continue;
                }
            }
            '{' => {
                brace_depth += 1;
                out.push_str("(?:");
            }
            '}' if brace_depth > 0 => {
                brace_depth -= 1;
                out.push(')');
            }
            ',' if brace_depth > 0 => out.push('|'),
            '\\' if i + 1 < chars.len() => {
                i += 1;
                push_literal(&mut out, chars[i]);
            }
            other => push_literal(&mut out, other),
        }
        i += 1;
    }
    for _ in 0..brace_depth {
        out.push(')');
    }
    out
}

fn push_literal(out: &mut String, c: char) {
    if META.contains(c) || matches!(c, '{' | '}' | '[' | ']' | '*' | '?' | '\\' | ',') {
        out.push('\\');
    }
    out.push(c);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_common_patterns() {
        let g = |p: &str| Glob::new(p).unwrap();
        assert!(g("*.rs").matches_path("src/main.rs"));
        assert!(!g("*.rs").is_match("src/main.rs"));
        assert!(g("src/**/*.rs").is_match("src/a/b/c.rs"));
        assert!(g("src/**/*.rs").is_match("src/c.rs"));
        assert!(!g("src/**/*.rs").is_match("lib/c.rs"));
        assert!(g("**/test_*.py").is_match("test_a.py"));
        assert!(g("**/test_*.py").is_match("x/y/test_a.py"));
        assert!(g("server/**").is_match("server/a/b.ts"));
        assert!(g("*.{ts,tsx}").matches_path("web/app.tsx"));
        assert!(!g("*.{ts,tsx}").matches_path("web/app.js"));
        assert!(g("file[0-9].txt").is_match("file7.txt"));
        assert!(g("file[!0-9].txt").is_match("fileA.txt"));
        assert!(g("a?c").is_match("abc"));
        assert!(!g("a?c").is_match("a/c"));
        assert!(g("weird (1).md").is_match("weird (1).md"));
        assert!(g(r"lit\*.txt").is_match("lit*.txt"));
        assert!(!g(r"lit\*.txt").is_match("litx.txt"));
        assert!(g(".env*").matches_path("cfg/.env.local"));
    }
}
