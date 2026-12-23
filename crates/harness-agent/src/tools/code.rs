//! `code`: navigate code structure from the repository index.
//!
//! Actions: `definition`, `references`, `callers` (call hierarchy up to
//! depth 4), `callees`, `outline` (symbols of a file), `deps` (imports and
//! importers of a file), `impact` (what a change to a file or symbol may
//! affect, and which tests cover it) and `map` (an overview of the
//! repository). Results come from the regex-based index; `definition` and
//! `references` use a language server instead when one is running for the
//! file (see `diagnostics`).

use std::collections::HashSet;

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_str, arg_u64};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::repo::calls::{self, Caller};
use crate::repo::graph::tests_for;
use crate::repo::{RepoIndex, Role, SymRef};

pub struct CodeTool;

const ACTIONS: &[&str] = &[
    "definition",
    "references",
    "callers",
    "callees",
    "outline",
    "deps",
    "impact",
    "map",
];

fn render_callers(c: &[Caller], depth: usize, out: &mut String) {
    for x in c {
        let pad = "  ".repeat(depth);
        let lines: Vec<String> = x.call_lines.iter().take(6).map(|l| l.to_string()).collect();
        match &x.symbol {
            Some(s) => out.push_str(&format!(
                "{pad}← {} {s} — {}:{}-{} (calls at {})\n",
                x.kind.unwrap_or("symbol"),
                x.file,
                x.line,
                x.end_line,
                lines.join(", ")
            )),
            None => out.push_str(&format!(
                "{pad}← (top level) {}:{}\n",
                x.file,
                lines.join(", ")
            )),
        }
        render_callers(&x.callers, depth + 1, out);
    }
}

fn pick_defs(idx: &RepoIndex, symbol: &str, path: Option<&str>) -> Vec<SymRef> {
    let mut defs = idx.find_symbols(symbol, 50);
    let exact: Vec<SymRef> = defs
        .iter()
        .copied()
        .filter(|r| {
            let name = symbol
                .rsplit("::")
                .next()
                .unwrap_or(symbol)
                .rsplit('.')
                .next()
                .unwrap_or(symbol);
            idx.symbol(*r).name == name
        })
        .collect();
    if !exact.is_empty() {
        defs = exact;
    }
    if let Some(p) = path {
        let inside: Vec<SymRef> = defs
            .iter()
            .copied()
            .filter(|r| idx.files[r.0].rel == p)
            .collect();
        if !inside.is_empty() {
            return inside;
        }
    }
    defs
}

fn file_arg(idx: &RepoIndex, ctx: &ToolContext, args: &Value) -> Result<usize, String> {
    let raw = arg_str(args, "path").ok_or("this action needs path")?;
    let rel = ctx.display(&ctx.resolve(raw));
    idx.file_index(&rel).ok_or_else(|| {
        format!("{rel} is not in the index (missing, ignored by .gitignore, or not a text file)")
    })
}

fn outline(idx: &RepoIndex, fi: usize) -> String {
    let f = &idx.files[fi];
    let mut s = format!(
        "{} [{}] {} lines, {}\n",
        f.rel,
        f.role.as_str(),
        f.lines,
        f.lang.as_str()
    );
    for sym in &f.symbols {
        let pad = if sym.container.is_some() {
            "    "
        } else {
            "  "
        };
        s.push_str(&format!(
            "{pad}{} {} {}-{}\n",
            sym.kind.as_str(),
            sym.name,
            sym.line,
            sym.end_line
        ));
    }
    if f.symbols.is_empty() {
        s.push_str("  (no symbols found)\n");
    }
    s
}

fn deps(idx: &RepoIndex, fi: usize) -> String {
    let f = &idx.files[fi];
    let mut s = format!("{} [{}]\n", f.rel, f.role.as_str());
    let list = |v: &[usize]| -> String {
        if v.is_empty() {
            "  (none)\n".into()
        } else {
            v.iter()
                .map(|&i| format!("  {} [{}]\n", idx.files[i].rel, idx.files[i].role.as_str()))
                .collect()
        }
    };
    s.push_str("Imports:\n");
    s.push_str(&list(&idx.graph.deps[fi]));
    if !idx.graph.externals[fi].is_empty() {
        s.push_str(&format!(
            "External: {}\n",
            idx.graph.externals[fi].join(", ")
        ));
    }
    s.push_str("Imported by:\n");
    s.push_str(&list(&idx.graph.rdeps[fi]));
    let tests = tests_for(&idx.files, &idx.graph, fi);
    if !tests.is_empty() {
        s.push_str("Tests:\n");
        for (t, why) in tests {
            s.push_str(&format!("  {} ({why})\n", idx.files[t].rel));
        }
    }
    s
}

fn impact(idx: &RepoIndex, files: &[usize], symbol: Option<&str>) -> String {
    let mut s = String::new();
    let names: Vec<&str> = files.iter().map(|&f| idx.files[f].rel.as_str()).collect();
    s.push_str(&format!(
        "Change to {}{}:\n",
        symbol.map(|x| format!("{x} in ")).unwrap_or_default(),
        names.join(", ")
    ));
    let dependents = idx.graph.dependents(files, 3);
    let direct = dependents.iter().filter(|d| d.1 == 1).count();
    s.push_str(&format!(
        "- {direct} file(s) import it directly, {} within 3 hops\n",
        dependents.len()
    ));
    for (f, d, via) in dependents
        .iter()
        .filter(|x| idx.files[x.0].role != Role::Test)
        .take(10)
    {
        s.push_str(&format!(
            "    {} [{}] {}\n",
            idx.files[*f].rel,
            idx.files[*f].role.as_str(),
            if *d == 1 {
                String::new()
            } else {
                format!("via {} ({d} hops)", idx.files[*via].rel)
            }
        ));
    }
    if let Some(sym) = symbol {
        let c = calls::callers(idx, sym, 2, 12);
        if !c.is_empty() {
            s.push_str(&format!("- {} caller(s) of {sym}:\n", c.len()));
            let mut t = String::new();
            render_callers(&c, 2, &mut t);
            s.push_str(&t);
        }
    }
    let mut tests: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for &f in files
        .iter()
        .chain(dependents.iter().filter(|d| d.1 == 1).map(|d| &d.0))
    {
        for (t, _) in tests_for(&idx.files, &idx.graph, f) {
            if seen.insert(t) {
                tests.push(idx.files[t].rel.clone());
            }
        }
    }
    if tests.is_empty() {
        s.push_str("- No tests found that import or are named after it; consider adding one.\n");
    } else {
        s.push_str(&format!(
            "- Tests to run: {}\n",
            tests
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut guides: Vec<String> = Vec::new();
    for &f in files {
        for g in idx.guides_for(&idx.files[f].rel) {
            if !guides.contains(&g.path) {
                guides.push(g.path.clone());
            }
        }
    }
    if !guides.is_empty() {
        s.push_str(&format!(
            "- Instructions that apply: {}\n",
            guides.join(", ")
        ));
    }
    s
}

/// Repository overview within roughly `budget` tokens.
pub fn repo_map(idx: &RepoIndex, budget: usize) -> String {
    let mut s = String::new();
    let langs: Vec<String> = idx
        .languages()
        .iter()
        .take(6)
        .map(|(l, n)| format!("{} {n}", l.as_str()))
        .collect();
    s.push_str(&format!(
        "{} files ({}), {} symbols, ~{} tokens of text{}\n",
        idx.files.len(),
        langs.join(", "),
        idx.symbol_count(),
        idx.total_tokens(),
        if idx.truncated {
            ", index truncated"
        } else {
            ""
        }
    ));
    let mut ranked: Vec<usize> = (0..idx.files.len())
        .filter(|&i| idx.files[i].lang.is_code())
        .collect();
    // Most-imported first; entry points always make the list.
    ranked.sort_by(|&a, &b| {
        let score = |i: usize| {
            idx.graph.rdeps[i].len() * 2
                + usize::from(idx.files[i].role == Role::Entry) * 3
                + idx.files[i].symbols.len().min(20) / 5
        };
        score(b)
            .cmp(&score(a))
            .then(idx.files[a].rel.cmp(&idx.files[b].rel))
    });
    let mut used = s.len() / 4;
    s.push_str("Key files (most imported first):\n");
    for i in ranked {
        let f = &idx.files[i];
        if f.role == Role::Test {
            continue;
        }
        let top: Vec<String> = f
            .symbols
            .iter()
            .filter(|x| x.container.is_none() && x.kind.as_str() != "impl")
            .take(6)
            .map(|x| x.name.clone())
            .collect();
        let line = format!(
            "  {} [{}] ← {} · {}\n",
            f.rel,
            f.role.as_str(),
            idx.graph.rdeps[i].len(),
            top.join(", ")
        );
        used += line.len() / 4;
        if used > budget {
            break;
        }
        s.push_str(&line);
    }
    if !idx.guides.is_empty() {
        let g: Vec<&str> = idx.guides.iter().map(|g| g.path.as_str()).collect();
        s.push_str(&format!("Instruction files: {}\n", g.join(", ")));
    }
    s
}

/// Exact definition or references from a language server, when one is
/// installed for the symbol's language. `None` falls back to the index.
async fn lsp_lookup(
    idx: &RepoIndex,
    ctx: &ToolContext,
    args: &Value,
    action: &str,
    limit: usize,
) -> Option<String> {
    let symbol = arg_str(args, "symbol")?.trim();
    let path = arg_str(args, "path").map(|p| ctx.display(&ctx.resolve(p)));
    let r = *pick_defs(idx, symbol, path.as_deref()).first()?;
    let f = &idx.files[r.0];
    let lang = f.lang.as_str();
    if !ctx.lsp.available_for(lang) {
        return None;
    }
    let sym = idx.symbol(r);
    // Column of the name on its definition line.
    let text = idx.read_text(r.0)?;
    let line_text = text.lines().nth(sym.line - 1)?;
    let col = line_text.find(sym.name.as_str())? + 1;
    let server = ctx.lsp.server(lang).await.ok()?;
    let abs = ctx.cwd.join(&f.rel);
    let locs = if action == "definition" {
        // Ask from a reference site when there is one, so the server
        // resolves through imports; else from the definition itself.
        server.definition(&abs, sym.line, col).await.ok()?
    } else {
        server.references(&abs, sym.line, col).await.ok()?
    };
    if locs.is_empty() {
        return None;
    }
    let mut s = format!("{} of {} ({}):\n", action, sym.name, server.name);
    let mut last = String::new();
    for l in locs.iter().take(limit) {
        let line = std::fs::read_to_string(ctx.cwd.join(&l.path))
            .ok()
            .and_then(|t| {
                t.lines()
                    .nth(l.line - 1)
                    .map(|x| x.trim().chars().take(160).collect::<String>())
            })
            .unwrap_or_default();
        if l.path != last {
            s.push_str(&format!("{}:\n", l.path));
            last = l.path.clone();
        }
        s.push_str(&format!("  {}:{} {line}\n", l.line, l.column));
    }
    if locs.len() > limit {
        s.push_str(&format!("[{} more]\n", locs.len() - limit));
    }
    Some(s.trim_end().to_string())
}

impl Tool for CodeTool {
    fn name(&self) -> &'static str {
        "code"
    }

    fn description(&self) -> String {
        "Navigate code structure. action definition (symbol, optional path): where it is defined. references: every use. \
         callers: who calls it, as a call hierarchy (depth 1-4). callees: what it calls. outline (path): symbols with line \
         ranges. deps (path): imports, importers and tests. impact (path and/or symbol): files and callers a change may affect \
         and the tests to run. map: repository overview. Use impact before changing shared code."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ACTIONS},
                "symbol": {"type": "string", "description": "Name, or Type::method"},
                "path": {"type": "string", "description": "File (outline, deps, impact) or file to prefer for symbol"},
                "depth": {"type": "integer", "minimum": 1, "maximum": 4, "description": "callers: hierarchy depth (default 2)"},
                "limit": {"type": "integer", "minimum": 1}
            },
            "required": ["action"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        let a = arg_str(args, "action").unwrap_or("?");
        let target = arg_str(args, "symbol")
            .or_else(|| arg_str(args, "path"))
            .unwrap_or("");
        format!("{a} {target}").trim().to_string()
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
            let action = arg_str(&args, "action").unwrap_or("");
            if !ACTIONS.contains(&action) {
                return ToolOutput::error(format!("action must be one of: {}", ACTIONS.join(", ")));
            }
            let idx = ctx.repo.get_async().await;
            let limit = arg_u64(&args, "limit").map_or(50, |l| l.clamp(1, 500) as usize);
            if matches!(action, "definition" | "references")
                && let Some(text) = lsp_lookup(&idx, ctx, &args, action, limit).await
            {
                return ToolOutput::text(ctx.redactor.redact(&text))
                    .with_details(json!({"action": action, "source": "lsp"}));
            }
            let symbol = arg_str(&args, "symbol")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let path_rel = arg_str(&args, "path").map(|p| ctx.display(&ctx.resolve(p)));
            let need_symbol = || symbol.ok_or_else(|| format!("{action} needs symbol"));
            let result: Result<String, String> = (|| match action {
                "definition" => {
                    let sym = need_symbol()?;
                    let defs = pick_defs(&idx, sym, path_rel.as_deref());
                    if defs.is_empty() {
                        return Err(format!(
                            "no definition of '{sym}' in the index; try search mode semantic or text"
                        ));
                    }
                    let mut s = String::new();
                    for r in defs.iter().take(limit.min(20)) {
                        let d = idx.symbol(*r);
                        let container = d
                            .container
                            .as_ref()
                            .map(|c| format!(" in {c}"))
                            .unwrap_or_default();
                        s.push_str(&format!(
                            "{} {}{container} — {}:{}-{}\n    {}\n",
                            d.kind.as_str(),
                            d.name,
                            idx.files[r.0].rel,
                            d.line,
                            d.end_line,
                            d.signature
                        ));
                    }
                    if defs.len() > 1 {
                        s.push_str(&format!(
                            "{} definitions; pass path to choose one.\n",
                            defs.len()
                        ));
                    }
                    Ok(s)
                }
                "references" => {
                    let sym = need_symbol()?;
                    let name = sym.rsplit("::").next().unwrap_or(sym);
                    let (refs, cut) = calls::references(&idx, name, limit);
                    if refs.is_empty() {
                        return Err(format!("'{name}' does not occur in the indexed files"));
                    }
                    let mut s = String::new();
                    let mut last = String::new();
                    for r in &refs {
                        if r.file != last {
                            s.push_str(&format!("{}:\n", r.file));
                            last = r.file.clone();
                        }
                        let tag = if r.is_definition {
                            " (definition)"
                        } else if r.is_call {
                            " (call)"
                        } else {
                            ""
                        };
                        let within = r
                            .within
                            .as_ref()
                            .map(|w| format!(" in {w}"))
                            .unwrap_or_default();
                        s.push_str(&format!("  {}{tag}{within}: {}\n", r.line, r.text));
                    }
                    if cut {
                        s.push_str(&format!(
                            "[showing the first {limit}; raise limit or narrow the name]\n"
                        ));
                    }
                    Ok(s)
                }
                "callers" => {
                    let sym = need_symbol()?;
                    let name = sym.rsplit("::").next().unwrap_or(sym);
                    let depth = arg_u64(&args, "depth").unwrap_or(2) as usize;
                    let c = calls::callers(&idx, name, depth, limit.min(40));
                    if c.is_empty() {
                        return Ok(format!(
                            "No call sites of {name} found (it may be called dynamically, through a trait object, or only from outside the repository)."
                        ));
                    }
                    let mut s = format!("Callers of {name}:\n");
                    render_callers(&c, 1, &mut s);
                    Ok(s)
                }
                "callees" => {
                    let sym = need_symbol()?;
                    let defs = pick_defs(&idx, sym, path_rel.as_deref());
                    let Some(&r) = defs.first() else {
                        return Err(format!("no definition of '{sym}' in the index"));
                    };
                    let d = idx.symbol(r);
                    let cs = calls::callees(&idx, r);
                    let mut s = format!(
                        "{} {} ({}:{}-{}) calls:\n",
                        d.kind.as_str(),
                        d.name,
                        idx.files[r.0].rel,
                        d.line,
                        d.end_line
                    );
                    if cs.is_empty() {
                        s.push_str("  nothing defined in this repository\n");
                    }
                    for c in cs.iter().take(limit) {
                        let lines: Vec<String> =
                            c.call_lines.iter().map(|l| l.to_string()).collect();
                        let amb = if c.defined_at.len() > 1 {
                            " (ambiguous)"
                        } else {
                            ""
                        };
                        s.push_str(&format!(
                            "  → {} at line {} — {}{amb}\n",
                            c.name,
                            lines.join(", "),
                            c.defined_at.join(", ")
                        ));
                    }
                    Ok(s)
                }
                "outline" => Ok(outline(&idx, file_arg(&idx, ctx, &args)?)),
                "deps" => Ok(deps(&idx, file_arg(&idx, ctx, &args)?)),
                "impact" => {
                    let files: Vec<usize> = match (&path_rel, symbol) {
                        (Some(_), _) => vec![file_arg(&idx, ctx, &args)?],
                        (None, Some(sym)) => {
                            let mut v: Vec<usize> =
                                pick_defs(&idx, sym, None).iter().map(|r| r.0).collect();
                            v.dedup();
                            if v.is_empty() {
                                return Err(format!("no definition of '{sym}' in the index"));
                            }
                            v
                        }
                        (None, None) => return Err("impact needs path or symbol".into()),
                    };
                    Ok(impact(
                        &idx,
                        &files,
                        symbol.map(|s| s.rsplit("::").next().unwrap_or(s)),
                    ))
                }
                _ => Ok(repo_map(&idx, limit.max(50) * 40)),
            })();
            match result {
                Ok(s) => ToolOutput::text(ctx.redactor.redact(s.trim_end()))
                    .with_details(json!({"action": action})),
                Err(e) => ToolOutput::error(e),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn actions_answer_structure_questions() {
        let ws = TempWs::new("code");
        ws.write("src/token.ts", "export function verifyToken(t) {\n  return decode(t);\n}\nfunction decode(t) { return t; }\n");
        ws.write("src/auth.ts", "import { verifyToken } from './token';\nexport function requireAuth(req) {\n  return verifyToken(req.token);\n}\n");
        ws.write("src/routes.ts", "import { requireAuth } from './auth';\nexport function profile(req) {\n  requireAuth(req);\n}\n");
        ws.write(
            "tests/token.test.ts",
            "import { verifyToken } from '../src/token';\n",
        );
        let ctx = ws.ctx();
        let c = |a: Value| run(&CodeTool, a, &ctx);
        let d = c(json!({"action": "definition", "symbol": "verifyToken"})).await;
        assert!(
            d.text_content()
                .starts_with("function verifyToken — src/token.ts:1-3"),
            "{}",
            d.text_content()
        );
        let r = c(json!({"action": "references", "symbol": "verifyToken"}))
            .await
            .text_content();
        assert!(
            r.contains("src/auth.ts:\n  1:") && r.contains("3 (call) in requireAuth"),
            "{r}"
        );
        let h = c(json!({"action": "callers", "symbol": "verifyToken", "depth": 2}))
            .await
            .text_content();
        assert!(
            h.contains("← function requireAuth — src/auth.ts:2-4 (calls at 3)"),
            "{h}"
        );
        assert!(
            h.contains("    ← function profile — src/routes.ts:2-4"),
            "{h}"
        );
        let e = c(json!({"action": "callees", "symbol": "verifyToken"}))
            .await
            .text_content();
        assert!(e.contains("→ decode at line 2 — src/token.ts:4"), "{e}");
        let o = c(json!({"action": "outline", "path": "src/token.ts"}))
            .await
            .text_content();
        assert!(
            o.contains("function verifyToken 1-3") && o.contains("function decode 4-4"),
            "{o}"
        );
        let dp = c(json!({"action": "deps", "path": "src/auth.ts"}))
            .await
            .text_content();
        assert!(
            dp.contains("Imports:\n  src/token.ts") && dp.contains("Imported by:\n  src/routes.ts"),
            "{dp}"
        );
        let im = c(json!({"action": "impact", "path": "src/token.ts"}))
            .await
            .text_content();
        assert!(im.contains("2 file(s) import it directly"), "{im}");
        assert!(
            im.contains("src/routes.ts [entry point] via src/auth.ts (2 hops)"),
            "{im}"
        );
        assert!(im.contains("Tests to run: tests/token.test.ts"), "{im}");
        let m = c(json!({"action": "map"})).await.text_content();
        assert!(m.contains("Key files") && m.contains("src/token.ts"), "{m}");
        assert!(
            c(json!({"action": "outline", "path": "nope.ts"}))
                .await
                .is_error
        );
        assert!(
            c(json!({"action": "definition"}))
                .await
                .text_content()
                .contains("needs symbol")
        );
    }
}
