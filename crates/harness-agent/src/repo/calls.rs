//! References, callers and callees from the index.
//!
//! References are whole-word occurrences of a name in files that contain
//! that identifier. A call site is an occurrence followed by `(` (or `!(`
//! for Rust macros); its caller is the innermost symbol around the line.
//! Callees are the calls inside a symbol's body that resolve to indexed
//! definitions, preferring the same file, then files it imports. Names
//! shared by several definitions are reported as ambiguous rather than
//! guessed; a language server gives exact answers when configured.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use super::lang::{self, SymbolKind};
use super::{RepoIndex, SymRef};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reference {
    pub file: String,
    pub line: usize,
    pub text: String,
    /// Name of the enclosing symbol, if any.
    pub within: Option<String>,
    pub is_call: bool,
    pub is_definition: bool,
}

fn word_at(line: &str, name: &str) -> Vec<usize> {
    let b = line.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    line.match_indices(name)
        .map(|(i, _)| i)
        .filter(|&i| {
            (i == 0 || !ident(b[i - 1])) && b.get(i + name.len()).is_none_or(|&c| !ident(c))
        })
        .collect()
}

fn is_call_at(line: &str, at: usize, name: &str) -> bool {
    let rest = line[at + name.len()..].trim_start();
    rest.starts_with('(') || rest.starts_with("!(") || rest.starts_with("::<")
}

/// Whole-word occurrences of `name`. Limited to `limit` results.
pub fn references(idx: &RepoIndex, name: &str, limit: usize) -> (Vec<Reference>, bool) {
    let mut out = Vec::new();
    let defs: HashSet<(usize, usize)> = idx
        .definitions(name)
        .iter()
        .map(|&(f, s)| (f, idx.files[f].symbols[s].line))
        .collect();
    let mut files = idx.files_with_ident(name);
    files.sort_by(|a, b| idx.files[*a].rel.cmp(&idx.files[*b].rel));
    for fi in files {
        let Some(text) = idx.read_text(fi) else {
            continue;
        };
        for (li, line) in text.lines().enumerate() {
            if !line.contains(name) {
                continue;
            }
            let hits = word_at(line, name);
            if hits.is_empty() {
                continue;
            }
            if out.len() >= limit {
                return (out, true);
            }
            let ln = li + 1;
            out.push(Reference {
                file: idx.files[fi].rel.clone(),
                line: ln,
                text: line.trim().chars().take(200).collect(),
                within: idx
                    .enclosing(fi, ln)
                    .map(|s| idx.files[fi].symbols[s].name.clone()),
                is_call: hits.iter().any(|&h| is_call_at(line, h, name)),
                is_definition: defs.contains(&(fi, ln)),
            });
        }
    }
    (out, false)
}

/// One caller of a symbol: the enclosing definition and its call lines.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Caller {
    pub file: String,
    pub symbol: Option<String>,
    pub kind: Option<&'static str>,
    /// Range of the calling symbol (or the call line at file level).
    pub line: usize,
    pub end_line: usize,
    pub call_lines: Vec<usize>,
    /// Callers of this caller (call hierarchy), when depth > 1.
    pub callers: Vec<Caller>,
}

/// Who calls `name`, grouped by calling symbol, up to `depth` levels.
pub fn callers(idx: &RepoIndex, name: &str, depth: usize, limit: usize) -> Vec<Caller> {
    let mut visited = HashSet::new();
    visited.insert(name.to_string());
    callers_inner(idx, name, depth.clamp(1, 4), limit, &mut visited)
}

fn callers_inner(
    idx: &RepoIndex,
    name: &str,
    depth: usize,
    limit: usize,
    visited: &mut HashSet<String>,
) -> Vec<Caller> {
    let (refs, _) = references(idx, name, 2000);
    let mut groups: Vec<Caller> = Vec::new();
    let mut slot: HashMap<(String, Option<usize>), usize> = HashMap::new();
    for r in refs.iter().filter(|r| r.is_call && !r.is_definition) {
        let Some(fi) = idx.file_index(&r.file) else {
            continue;
        };
        let sym = idx.enclosing(fi, r.line);
        let key = (r.file.clone(), sym);
        if let Some(&g) = slot.get(&key) {
            groups[g].call_lines.push(r.line);
            continue;
        }
        if groups.len() >= limit {
            continue;
        }
        let s = sym.map(|s| &idx.files[fi].symbols[s]);
        slot.insert(key, groups.len());
        groups.push(Caller {
            file: r.file.clone(),
            symbol: s.map(|s| s.name.clone()),
            kind: s.map(|s| s.kind.as_str()),
            line: s.map_or(r.line, |s| s.line),
            end_line: s.map_or(r.line, |s| s.end_line),
            call_lines: vec![r.line],
            callers: Vec::new(),
        });
    }
    if depth > 1 {
        for g in &mut groups {
            if let Some(n) = g.symbol.clone()
                && g.kind.is_some_and(|k| k != "test")
                && visited.insert(n.clone())
            {
                g.callers = callers_inner(idx, &n, depth - 1, limit.min(8), visited);
            }
        }
    }
    groups
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Callee {
    pub name: String,
    pub call_lines: Vec<usize>,
    /// Resolved definitions (`file:line`). Several means ambiguous.
    pub defined_at: Vec<String>,
}

/// Calls made inside the symbol `r`, resolved to indexed definitions.
/// Calls that resolve to nothing in the repository (library calls) are
/// left out.
pub fn callees(idx: &RepoIndex, r: SymRef) -> Vec<Callee> {
    let (fi, si) = r;
    let s = &idx.files[fi].symbols[si];
    let Some(text) = idx.read_text(fi) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut order: Vec<String> = Vec::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for ln in s.line..=s.end_line.min(lines.len()) {
        let line = lines[ln - 1];
        for (name, _) in lang::calls_on_line(line) {
            if name == s.name && ln == s.line {
                continue;
            }
            let e = by_name.entry(name.clone()).or_default();
            if e.is_empty() {
                order.push(name);
            }
            if e.last() != Some(&ln) {
                e.push(ln);
            }
        }
    }
    let imported: HashSet<usize> = idx.graph.deps[fi].iter().copied().collect();
    let mut out = Vec::new();
    for name in order {
        let defs: Vec<SymRef> = idx
            .definitions(&name)
            .into_iter()
            .filter(|d| {
                idx.symbol(*d).kind.is_callable()
                    || idx.symbol(*d).kind == SymbolKind::Macro
                    || idx.symbol(*d).kind.is_container()
            })
            .collect();
        if defs.is_empty() {
            continue;
        }
        let same: Vec<SymRef> = defs.iter().copied().filter(|d| d.0 == fi).collect();
        let via: Vec<SymRef> = defs
            .iter()
            .copied()
            .filter(|d| imported.contains(&d.0))
            .collect();
        let best = if !same.is_empty() {
            same
        } else if !via.is_empty() {
            via
        } else {
            defs
        };
        out.push(Callee {
            defined_at: best
                .iter()
                .take(5)
                .map(|d| format!("{}:{}", idx.files[d.0].rel, idx.symbol(*d).line))
                .collect(),
            call_lines: by_name.remove(&name).unwrap_or_default(),
            name,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::testutil::Repo;
    use super::*;

    fn repo() -> Repo {
        Repo::new(&[
            (
                "src/token.ts",
                "export function verifyToken(t: string) {\n  return decode(t) !== null;\n}\nfunction decode(t: string) {\n  return t;\n}\n",
            ),
            (
                "src/auth.ts",
                "import { verifyToken } from './token';\nexport function requireAuth(req) {\n  if (!verifyToken(req.token)) { throw new Error('no'); }\n  return verifyToken(req.token);\n}\n",
            ),
            (
                "src/routes.ts",
                "import { requireAuth } from './auth';\nexport function profile(req) {\n  requireAuth(req);\n}\n// verifyToken is mentioned here\n",
            ),
        ])
    }

    #[test]
    fn references_callers_hierarchy_and_callees() {
        let r = repo();
        let idx = super::super::RepoIndex::build(&r.root, None, &HashSet::new());
        let (refs, cut) = references(&idx, "verifyToken", 100);
        assert!(!cut);
        let where_: Vec<(String, usize, bool, bool)> = refs
            .iter()
            .map(|x| (x.file.clone(), x.line, x.is_call, x.is_definition))
            .collect();
        assert!(
            where_.contains(&("src/token.ts".into(), 1, true, true)),
            "{where_:?}"
        );
        assert!(
            where_.contains(&("src/auth.ts".into(), 3, true, false)),
            "{where_:?}"
        );
        assert!(
            where_.contains(&("src/routes.ts".into(), 5, false, false)),
            "{where_:?}"
        );

        let c = callers(&idx, "verifyToken", 2, 10);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].symbol.as_deref(), Some("requireAuth"));
        assert_eq!(c[0].call_lines, [3, 4]);
        assert_eq!(
            c[0].callers[0].symbol.as_deref(),
            Some("profile"),
            "second level of the hierarchy"
        );

        let vt = idx.definitions("verifyToken")[0];
        let callees_: Vec<(String, Vec<String>)> = callees(&idx, vt)
            .into_iter()
            .map(|c| (c.name, c.defined_at))
            .collect();
        assert_eq!(
            callees_,
            [("decode".to_string(), vec!["src/token.ts:4".to_string()])]
        );
        let ra = idx.definitions("requireAuth")[0];
        let names: Vec<String> = callees(&idx, ra).into_iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            ["verifyToken"],
            "Error is not in the repository and is left out"
        );
    }
}
