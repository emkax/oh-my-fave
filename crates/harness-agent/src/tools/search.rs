//! `search`: one entry point for finding code.
//!
//! - `task`: describe the task; returns the relevant files with roles,
//!   reasons and line ranges to read, the tests that cover them, files that
//!   may be affected, and applicable AGENTS.md files.
//! - `symbol`: definitions by name (exact, prefix, substring, fuzzy).
//! - `semantic`: ranked code chunks for a concept ("retry backoff").
//! - `text`: literal or regex search, like grep.
//! - `files`: files by glob or name, like find.
//! - `auto` (default) picks one of these from the query's shape.

use serde_json::{Value, json};

use super::{
    Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool, arg_str, arg_u64, clip_line,
};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::repo::locate::{self, Options};
use crate::repo::search::{analyze, query_ids};

pub struct SearchTool;

/// Picks a mode for `auto` from the query's shape.
pub fn auto_mode(q: &str) -> &'static str {
    let t = q.trim();
    let words = t.split_whitespace().count();
    if words == 1 {
        if t.contains('*') || t.contains('?') || t.contains('/') || t.contains('\\') {
            return "files";
        }
        let known_ext = t.contains('.')
            && !t.contains("::")
            && crate::repo::lang::Lang::from_path(t) != crate::repo::lang::Lang::Other;
        if known_ext {
            return "files";
        }
        if t.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '$'))
            && t.chars().any(|c| c.is_alphabetic())
        {
            return "symbol";
        }
    }
    if t.starts_with('"') || t.starts_with('\'') || t.contains("\\b") || t.contains("(?") {
        return "text";
    }
    if words >= 3 { "task" } else { "semantic" }
}

impl Tool for SearchTool {
    fn name(&self) -> &'static str {
        "search"
    }

    fn description(&self) -> String {
        "Find code in the repository. Start every change here: mode task with the task description returns the relevant files \
         (entry points, middleware, services, models), why each matches, the line ranges to read, the tests that cover them, \
         files a change may affect, and AGENTS.md files that apply. Then read only those ranges. Other modes: symbol (definitions \
         by name, fuzzy), semantic (ranked code chunks for a concept), text (literal or regex, like grep), files (glob, like \
         find). mode auto (default) picks one from the query."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Task description, symbol name, concept, text/regex or glob"},
                "mode": {"type": "string", "enum": ["auto", "task", "symbol", "semantic", "text", "files"]},
                "path": {"type": "string", "description": "Only search under this folder"},
                "glob": {"type": "string", "description": "text mode: only files matching this glob"},
                "regex": {"type": "boolean", "description": "text mode: treat query as a regular expression"},
                "limit": {"type": "integer", "minimum": 1}
            },
            "required": ["query"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        let q = arg_str(args, "query").unwrap_or("?");
        let mode = arg_str(args, "mode")
            .filter(|m| *m != "auto")
            .unwrap_or_else(|| auto_mode(q));
        format!("{mode}: {}", clip_line(q, 100))
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let query = match arg_str(&args, "query").map(str::trim) {
                Some(q) if !q.is_empty() => q.to_string(),
                _ => return ToolOutput::error("missing required string argument 'query'"),
            };
            let mode = arg_str(&args, "mode")
                .filter(|m| *m != "auto")
                .unwrap_or_else(|| auto_mode(&query));
            let limit = arg_u64(&args, "limit").map(|l| l.clamp(1, 200) as usize);
            let under = arg_str(&args, "path")
                .map(|p| ctx.display(&ctx.resolve(p)))
                .filter(|p| p != ".");
            match mode {
                "text" => {
                    let mut a = json!({"pattern": query.trim_matches(['"', '\'']), "literal": !arg_bool(&args, "regex").unwrap_or(false), "context": 1});
                    if let Some(p) = arg_str(&args, "path") {
                        a["path"] = json!(p);
                    }
                    if let Some(g) = arg_str(&args, "glob") {
                        a["glob"] = json!(g);
                    }
                    a["limit"] = json!(limit.unwrap_or(100));
                    return super::grep::GrepTool.execute(a, ctx, abort, progress).await;
                }
                "files" => {
                    let mut a = json!({"pattern": query});
                    if let Some(p) = arg_str(&args, "path") {
                        a["path"] = json!(p);
                    }
                    a["limit"] = json!(limit.unwrap_or(200));
                    return super::find::FindTool.execute(a, ctx, abort, progress).await;
                }
                "task" | "symbol" | "semantic" => {}
                other => {
                    return ToolOutput::error(format!(
                        "unknown mode '{other}' (auto, task, symbol, semantic, text, files)"
                    ));
                }
            }
            let idx = ctx.repo.get_async().await;
            let in_scope = |rel: &str| {
                under
                    .as_deref()
                    .is_none_or(|u| rel.starts_with(&format!("{u}/")) || rel == u)
            };
            let note = if idx.truncated {
                format!(
                    "\n[The index stopped at {} files; narrow with path for the rest.]",
                    idx.files.len()
                )
            } else {
                String::new()
            };
            match mode {
                "task" => {
                    let l = locate::locate(
                        &idx,
                        &query,
                        &Options {
                            max_files: limit.unwrap_or(8),
                            under: under.clone(),
                            ..Default::default()
                        },
                    );
                    let text = locate::render(&l);
                    ToolOutput::text(ctx.redactor.redact(&format!("{text}{note}")))
                        .with_details(json!({"mode": "task", "located": l}))
                }
                "symbol" => {
                    let hits: Vec<_> = idx
                        .find_symbols(&query, limit.unwrap_or(20) * 3)
                        .into_iter()
                        .filter(|r| in_scope(&idx.files[r.0].rel))
                        .take(limit.unwrap_or(20))
                        .collect();
                    if hits.is_empty() {
                        // Fall back to ranked chunks so a near miss still finds something.
                        return semantic(
                            &idx,
                            &query,
                            limit.unwrap_or(10),
                            &in_scope,
                            ctx,
                            &format!("No symbol named '{query}'. Closest code:\n"),
                        );
                    }
                    let mut s = String::new();
                    for r in &hits {
                        let sym = idx.symbol(*r);
                        let f = &idx.files[r.0];
                        let container = sym
                            .container
                            .as_ref()
                            .map(|c| format!("{c}::"))
                            .unwrap_or_default();
                        s.push_str(&format!(
                            "{} {container}{} — {}:{}-{} [{}]\n    {}\n",
                            sym.kind.as_str(),
                            sym.name,
                            f.rel,
                            sym.line,
                            sym.end_line,
                            f.role.as_str(),
                            sym.signature
                        ));
                    }
                    ToolOutput::text(ctx.redactor.redact(&format!("{}{note}", s.trim_end())))
                        .with_details(json!({"mode": "symbol", "count": hits.len()}))
                }
                _ => semantic(&idx, &query, limit.unwrap_or(12), &in_scope, ctx, ""),
            }
        })
    }
}

fn semantic(
    idx: &crate::repo::RepoIndex,
    query: &str,
    limit: usize,
    in_scope: &dyn Fn(&str) -> bool,
    ctx: &ToolContext,
    prefix: &str,
) -> ToolOutput {
    let q = analyze(query);
    let hits = idx.bm25.search(&query_ids(&idx.vocab, &q));
    let mut s = String::from(prefix);
    let mut n = 0;
    for (cid, score, matched) in hits {
        let (fi, ci) = idx.chunk_of[cid as usize];
        let f = &idx.files[fi];
        if !in_scope(&f.rel) {
            continue;
        }
        let c = &f.chunks[ci];
        let label = c
            .symbol
            .map(|si| {
                let sym = &f.symbols[si];
                format!("{} {}", sym.kind.as_str(), sym.name)
            })
            .unwrap_or_else(|| "file".into());
        let words: Vec<&str> = matched.iter().map(|&t| idx.vocab.word(t)).take(5).collect();
        s.push_str(&format!(
            "{}:{}-{} {label} [{}] {score:.1} — {}\n",
            f.rel,
            c.start,
            c.end,
            f.role.as_str(),
            words.join(", ")
        ));
        n += 1;
        if n >= limit {
            break;
        }
    }
    if n == 0 {
        return ToolOutput::text(format!(
            "{prefix}No indexed code matches '{query}' ({} files indexed). Try mode text for exact strings.",
            idx.files.len()
        ));
    }
    ToolOutput::text(ctx.redactor.redact(s.trim_end()))
        .with_details(json!({"mode": "semantic", "count": n}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[test]
    fn auto_mode_by_query_shape() {
        assert_eq!(auto_mode("verifyToken"), "symbol");
        assert_eq!(auto_mode("Gate::check"), "symbol");
        assert_eq!(auto_mode("*.test.ts"), "files");
        assert_eq!(auto_mode("src/auth.rs"), "files");
        assert_eq!(auto_mode("\"missing bearer\""), "text");
        assert_eq!(auto_mode("retry backoff"), "semantic");
        assert_eq!(auto_mode("Order.save"), "symbol");
        assert_eq!(auto_mode("users are logged out after refresh"), "task");
    }

    #[tokio::test]
    async fn modes_return_ranked_results() {
        let ws = TempWs::new("search");
        ws.write(
            "src/token.ts",
            "export function verifyToken(t) {\n  return jwt.verify(t);\n}\n",
        );
        ws.write("src/auth.ts", "import { verifyToken } from './token';\nexport function requireAuth(req) {\n  return verifyToken(req.headers.authorization);\n}\n");
        ws.write("tests/token.test.ts", "import { verifyToken } from '../src/token';\ntest('rejects expired tokens', () => {});\n");
        ws.write(
            "src/other/pay.ts",
            "export function charge() { return 1; }\n",
        );
        let ctx = ws.ctx();
        let t = run(
            &SearchTool,
            json!({"query": "expired jwt token is accepted by the auth check"}),
            &ctx,
        )
        .await;
        let text = t.text_content();
        let top2: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with(" 1. ") || l.starts_with(" 2. "))
            .take(2)
            .collect();
        assert!(top2.iter().any(|l| l.contains("src/token.ts")), "{text}");
        assert!(!text.contains("pay.ts"), "{text}");
        assert!(
            text.contains("matches jwt, token,") || text.contains("matches token, jwt"),
            "terms listed once: {text}"
        );
        assert!(
            text.contains("Tests:") && text.contains("tests/token.test.ts"),
            "{text}"
        );
        let s = run(&SearchTool, json!({"query": "verifytok"}), &ctx).await;
        assert!(
            s.text_content()
                .starts_with("function verifyToken — src/token.ts:1-3"),
            "{}",
            s.text_content()
        );
        let sem = run(
            &SearchTool,
            json!({"query": "jwt verify", "mode": "semantic"}),
            &ctx,
        )
        .await;
        assert!(
            sem.text_content()
                .starts_with("src/token.ts:1-3 function verifyToken"),
            "{}",
            sem.text_content()
        );
        let txt = run(&SearchTool, json!({"query": "\"authorization\""}), &ctx).await;
        assert!(
            txt.text_content().contains("src/auth.ts:3:"),
            "{}",
            txt.text_content()
        );
        let files = run(&SearchTool, json!({"query": "*.test.ts"}), &ctx).await;
        assert!(files.text_content().contains("tests/token.test.ts"));
        let scoped = run(
            &SearchTool,
            json!({"query": "charge", "mode": "symbol", "path": "src/other"}),
            &ctx,
        )
        .await;
        assert!(scoped.text_content().contains("src/other/pay.ts"));
        let none = run(
            &SearchTool,
            json!({"query": "charge", "mode": "symbol", "path": "tests"}),
            &ctx,
        )
        .await;
        assert!(
            none.text_content().contains("No symbol named"),
            "{}",
            none.text_content()
        );
        assert!(
            run(&SearchTool, json!({"query": "x", "mode": "bogus"}), &ctx)
                .await
                .is_error
        );
    }
}
