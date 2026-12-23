//! Task-based context retrieval.
//!
//! Given a task description ("users get logged out after a token
//! refresh"), returns the files and line ranges worth reading first, what
//! each file is (entry point, middleware, model, test, …), why it was
//! chosen, the tests that cover it and the files that may be affected by a
//! change, all within a token budget.
//!
//! Relevance score of a file (normalized so the best file is 1.0):
//!
//! 1. Lexical: BM25 over symbol and header chunks with the expanded query.
//!    The file takes its best chunk plus a quarter of its next two.
//! 2. Path and name: query terms in the path, and symbols the task names
//!    exactly (`verifyToken`, `src/auth.ts`), add a bonus.
//! 3. Graph: the top lexical files pass part of their score to files they
//!    import (0.40) and files that import them (0.30). Code that is
//!    connected to the matches ranks above code that only shares words.
//! 4. Tests are listed separately, from imports and naming, not mixed
//!    into the main ranking.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use super::graph::tests_for;
use super::lang::SymbolKind;
use super::search::{self, Query, query_ids};
use super::{RepoIndex, Role};

#[derive(Debug, Clone)]
pub struct Options {
    pub max_files: usize,
    pub max_tests: usize,
    /// Token budget for the suggested read ranges.
    pub budget_tokens: usize,
    /// Only files under this folder (relative to the root).
    pub under: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_files: 8,
            max_tests: 4,
            budget_tokens: 8000,
            under: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolHit {
    pub name: String,
    pub kind: &'static str,
    pub line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileHit {
    pub path: String,
    pub role: Role,
    pub score: f32,
    pub reasons: Vec<String>,
    pub symbols: Vec<SymbolHit>,
    /// Line ranges to read (1-based, inclusive).
    pub ranges: Vec<(usize, usize)>,
    pub tokens: usize,
    pub lines: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Located {
    pub terms: Vec<String>,
    pub expanded: Vec<String>,
    pub files: Vec<FileHit>,
    pub tests: Vec<FileHit>,
    /// Files that import the top results and may break when they change.
    pub impacted: Vec<(String, String)>,
    /// AGENTS.md / CLAUDE.md files that apply to the results.
    pub guides: Vec<String>,
    pub indexed_files: usize,
    pub repo_tokens: usize,
    /// Tokens of the suggested ranges (files and tests).
    pub read_tokens: usize,
    /// Tokens if every listed file were read whole.
    pub whole_tokens: usize,
}

/// Explicit mentions in a task: paths and identifiers.
fn mentions(task: &str) -> (Vec<String>, Vec<String>) {
    static PATH: OnceLock<Regex> = OnceLock::new();
    static IDENT: OnceLock<Regex> = OnceLock::new();
    let path_re = PATH.get_or_init(|| {
        Regex::new(r"[\w.\-/]+\.[A-Za-z]{1,5}\b|[\w\-]+/[\w.\-/]+").expect("path pattern")
    });
    let ident_re = IDENT.get_or_init(|| {
        Regex::new(r"`([^`\s]+)`|\b(\w+::\w+(?:::\w+)*|[a-z]+[A-Z]\w*|[A-Z][a-z0-9]+[A-Z]\w*|[a-z0-9]+(?:_[a-z0-9]+)+)\b")
            .expect("identifier pattern")
    });
    let paths: Vec<String> = path_re
        .find_iter(task)
        .map(|m| m.as_str().trim_matches(['.', '/']).to_string())
        .filter(|p| p.contains('/') || p.contains('.'))
        .collect();
    let idents: Vec<String> = ident_re
        .captures_iter(task)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().trim_end_matches("()").to_string())
        .map(|s| s.rsplit("::").next().unwrap_or(&s).to_string())
        .filter(|s| s.len() >= 3)
        .collect();
    (paths, idents)
}

/// Ranks the repository's files for a task.
pub fn locate(idx: &RepoIndex, task: &str, opt: &Options) -> Located {
    let q: Query = search::analyze(task);
    let qids = query_ids(&idx.vocab, &q);
    let (paths, idents) = mentions(task);
    let in_scope = |rel: &str| {
        opt.under.as_deref().is_none_or(|u| {
            u.is_empty() || rel == u || rel.starts_with(&format!("{}/", u.trim_end_matches('/')))
        })
    };

    // 1. Lexical scores per file: best chunk + a quarter of the next two.
    let mut chunk_scores: HashMap<usize, Vec<(f32, usize, Vec<u32>)>> = HashMap::new();
    for (cid, s, matched) in idx.bm25.search(&qids) {
        let (fi, ci) = idx.chunk_of[cid as usize];
        chunk_scores.entry(fi).or_default().push((s, ci, matched));
    }
    let mut score: HashMap<usize, f32> = HashMap::new();
    let mut reasons: HashMap<usize, Vec<String>> = HashMap::new();
    // File → indices of its best-matching symbols.
    let mut best_syms: HashMap<usize, Vec<usize>> = HashMap::new();
    for (fi, mut v) in chunk_scores {
        v.sort_by(|a, b| b.0.total_cmp(&a.0));
        let s = v[0].0 + v.iter().skip(1).take(2).map(|x| x.0 * 0.25).sum::<f32>();
        score.insert(fi, s);
        let mut words: Vec<&str> = v
            .iter()
            .take(3)
            .flat_map(|x| x.2.iter().map(|&t| idx.vocab.word(t)))
            .collect();
        words.sort_by_key(|w| std::cmp::Reverse(q.weight(w).map_or(0, |x| (x * 100.0) as i32)));
        let mut seen = HashSet::new();
        words.retain(|w| seen.insert(*w));
        if !words.is_empty() {
            reasons.entry(fi).or_default().push(format!(
                "matches {}",
                words.iter().take(5).copied().collect::<Vec<_>>().join(", ")
            ));
        }
        let f = &idx.files[fi];
        best_syms.insert(
            fi,
            v.iter()
                .take(3)
                .filter_map(|x| f.chunks[x.1].symbol)
                .collect(),
        );
    }

    // 2. Path terms and explicit mentions.
    let top_lex = score.values().cloned().fold(0.0f32, f32::max).max(1.0);
    for (fi, f) in idx.files.iter().enumerate() {
        let path_terms: HashSet<String> = search::terms(&f.rel).into_iter().collect();
        let hit: f32 = q
            .terms
            .iter()
            .filter(|(t, _)| path_terms.contains(t))
            .map(|(_, w)| *w)
            .sum();
        if hit > 0.0 {
            *score.entry(fi).or_default() += 0.15 * top_lex * hit.min(3.0);
        }
        if paths.iter().any(|p| {
            f.rel == *p
                || f.rel.ends_with(&format!("/{p}"))
                || (p.len() > 4 && f.rel.ends_with(p.as_str()))
        }) {
            *score.entry(fi).or_default() += 2.0 * top_lex;
            reasons
                .entry(fi)
                .or_default()
                .push("named in the task".into());
        }
    }
    for name in &idents {
        for r in idx.definitions(name) {
            *score.entry(r.0).or_default() += 1.5 * top_lex;
            reasons
                .entry(r.0)
                .or_default()
                .push(format!("defines {name}"));
            best_syms.entry(r.0).or_default().insert(0, r.1);
        }
    }

    // 3. Graph propagation from the best lexical files.
    let mut ranked: Vec<(usize, f32)> = score.iter().map(|(f, s)| (*f, *s)).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let seeds: Vec<(usize, f32)> = ranked
        .iter()
        .filter(|(f, _)| idx.files[*f].role != Role::Test && idx.files[*f].lang.is_code())
        .take(6)
        .copied()
        .collect();
    let mut graph_bonus: HashMap<usize, (f32, String)> = HashMap::new();
    for &(s, sv) in &seeds {
        let name = idx.files[s]
            .rel
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string();
        for &d in &idx.graph.deps[s] {
            let b = sv * 0.40;
            let e = graph_bonus.entry(d).or_insert((0.0, String::new()));
            if b > e.0 {
                *e = (b, format!("imported by {name}"));
            }
        }
        for &u in &idx.graph.rdeps[s] {
            let b = sv * 0.30;
            let e = graph_bonus.entry(u).or_insert((0.0, String::new()));
            if b > e.0 {
                *e = (b, format!("imports {name}"));
            }
        }
    }
    for (f, (b, why)) in graph_bonus {
        // Pure graph neighbors (no lexical match) count less.
        let lexical = score.get(&f).copied().unwrap_or(0.0);
        let add = if lexical > 0.0 { b } else { b * 0.6 };
        *score.entry(f).or_default() += add;
        reasons.entry(f).or_default().push(why);
    }

    // Rank, normalize, split tests from the rest.
    let mut ranked: Vec<(usize, f32)> = score
        .into_iter()
        .filter(|(f, s)| *s > 0.0 && in_scope(&idx.files[*f].rel))
        .collect();
    ranked.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then(idx.files[a.0].rel.cmp(&idx.files[b.0].rel))
    });
    let top = ranked.first().map_or(1.0, |r| r.1).max(f32::EPSILON);
    let main: Vec<(usize, f32)> = ranked
        .iter()
        .filter(|(f, s)| {
            let file = &idx.files[*f];
            file.role != Role::Test && *s / top >= 0.12 && (file.lang.is_code() || *s / top >= 0.5)
        })
        .take(opt.max_files)
        .copied()
        .collect();

    let mut tests: Vec<(usize, f32, String)> = Vec::new();
    for &(f, s) in &main {
        for (t, why) in tests_for(&idx.files, &idx.graph, f) {
            if t == f {
                continue;
            }
            let name = idx.files[f]
                .rel
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string();
            let v = s * if why == "imports a dependent" {
                0.5
            } else {
                1.0
            };
            match tests.iter_mut().find(|x| x.0 == t) {
                Some(x) => x.1 += v * 0.3,
                None => tests.push((t, v, format!("{why}: {name}"))),
            }
        }
    }
    // Tests that match the task by words also count.
    for &(f, s) in ranked
        .iter()
        .filter(|(f, _)| idx.files[*f].role == Role::Test)
        .take(6)
    {
        match tests.iter_mut().find(|x| x.0 == f) {
            Some(x) => x.1 += s * 0.5,
            None if s / top >= 0.2 => tests.push((f, s * 0.5, "matches the task".into())),
            None => {}
        }
    }
    tests.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    tests.truncate(opt.max_tests);

    // Ranges within the budget.
    let mut budget = opt.budget_tokens;
    let make_hit = |fi: usize, s: f32, extra: Option<String>, budget: &mut usize| -> FileHit {
        let f = &idx.files[fi];
        let mut seen = HashSet::new();
        let mut syms: Vec<usize> = best_syms
            .get(&fi)
            .map(|v| v.iter().copied().filter(|s| seen.insert(*s)).collect())
            .unwrap_or_default();
        if syms.is_empty() {
            // Graph neighbors: show their main definitions.
            syms = f
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, s)| s.container.is_none() && s.kind != SymbolKind::Impl)
                .take(3)
                .map(|(i, _)| i)
                .collect();
        }
        let symbols: Vec<SymbolHit> = syms
            .iter()
            .take(4)
            .map(|&si| {
                let s = &f.symbols[si];
                SymbolHit {
                    name: s
                        .container
                        .as_ref()
                        .map_or(s.name.clone(), |c| format!("{c}::{}", s.name)),
                    kind: s.kind.as_str(),
                    line: s.line,
                    end_line: s.end_line,
                }
            })
            .collect();
        let avg_line = (f.bytes as usize / f.lines.max(1)).max(1);
        let mut ranges: Vec<(usize, usize)> = if f.lines <= 120 || symbols.is_empty() {
            vec![(1, f.lines.clamp(1, 200))]
        } else {
            let mut r: Vec<(usize, usize)> = symbols
                .iter()
                .map(|s| {
                    (
                        s.line.saturating_sub(2).max(1),
                        (s.end_line + 1).min(f.lines).min(s.line + 120),
                    )
                })
                .collect();
            r.sort_unstable();
            merge(r)
        };
        let mut tokens: usize = ranges.iter().map(|(a, b)| (b - a + 1) * avg_line / 4).sum();
        if tokens > *budget {
            // Keep the first range and shrink it to what is left.
            let keep = (*budget * 4 / avg_line).max(20);
            ranges.truncate(1);
            ranges[0].1 = ranges[0].1.min(ranges[0].0 + keep);
            tokens = (ranges[0].1 - ranges[0].0 + 1) * avg_line / 4;
        }
        *budget = budget.saturating_sub(tokens);
        let mut why = reasons.get(&fi).cloned().unwrap_or_default();
        why.dedup();
        if let Some(e) = extra {
            why.insert(0, e);
        }
        FileHit {
            path: f.rel.clone(),
            role: f.role,
            score: (s / top).min(1.0),
            reasons: why,
            symbols,
            ranges,
            tokens,
            lines: f.lines,
        }
    };
    let files: Vec<FileHit> = main
        .iter()
        .map(|&(f, s)| make_hit(f, s, None, &mut budget))
        .collect();
    let test_hits: Vec<FileHit> = tests
        .iter()
        .map(|(f, s, why)| make_hit(*f, *s, Some(why.clone()), &mut budget))
        .collect();

    let listed: HashSet<usize> = main
        .iter()
        .map(|x| x.0)
        .chain(tests.iter().map(|x| x.0))
        .collect();
    let seed_files: Vec<usize> = main.iter().take(3).map(|x| x.0).collect();
    let impacted: Vec<(String, String)> = idx
        .graph
        .dependents(&seed_files, 2)
        .into_iter()
        .filter(|(f, _, _)| !listed.contains(f) && idx.files[*f].role != Role::Test)
        .take(6)
        .map(|(f, d, via)| {
            let via_name = idx.files[via]
                .rel
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string();
            (
                idx.files[f].rel.clone(),
                if d == 1 {
                    format!("imports {via_name}")
                } else {
                    format!("imports {via_name} ({d} hops)")
                },
            )
        })
        .collect();
    let mut guides: Vec<String> = Vec::new();
    for h in files.iter().chain(test_hits.iter()) {
        for g in idx.guides_for(&h.path) {
            if !guides.contains(&g.path) {
                guides.push(g.path.clone());
            }
        }
    }
    let read_tokens = files.iter().chain(test_hits.iter()).map(|h| h.tokens).sum();
    let whole_tokens = files
        .iter()
        .chain(test_hits.iter())
        .filter_map(|h| idx.file(&h.path))
        .map(|f| f.tokens_estimate())
        .sum();
    Located {
        terms: q.primary().iter().map(|s| s.to_string()).collect(),
        expanded: q
            .expanded()
            .iter()
            .take(12)
            .map(|s| s.to_string())
            .collect(),
        files,
        tests: test_hits,
        impacted,
        guides,
        indexed_files: idx.files.len(),
        repo_tokens: idx.total_tokens(),
        read_tokens,
        whole_tokens,
    }
}

fn merge(mut r: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    r.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (a, b) in r {
        match out.last_mut() {
            Some(last) if a <= last.1 + 3 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn ranges_text(r: &[(usize, usize)]) -> String {
    r.iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Compact text for the model.
pub fn render(l: &Located) -> String {
    let mut s = String::new();
    if l.files.is_empty() && l.tests.is_empty() {
        s.push_str(&format!(
            "No file in the index ({} files) matches the task terms: {}. Try different words, a symbol name, or search mode text.",
            l.indexed_files,
            l.terms.join(", ")
        ));
        return s;
    }
    s.push_str(&format!("Terms: {}", l.terms.join(", ")));
    if !l.expanded.is_empty() {
        s.push_str(&format!(" (related: {})", l.expanded.join(", ")));
    }
    s.push_str(&format!(
        "\nRead these ranges first: ~{} tokens, instead of ~{} for the whole files or ~{} for the indexed repository ({} files).\n",
        l.read_tokens, l.whole_tokens, l.repo_tokens, l.indexed_files
    ));
    let line = |h: &FileHit, n: usize, s: &mut String| {
        s.push_str(&format!(
            "{n:>2}. {} [{}] {:.2} — {}\n",
            h.path,
            h.role.as_str(),
            h.score,
            h.reasons
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
        if !h.symbols.is_empty() {
            let syms: Vec<String> = h
                .symbols
                .iter()
                .map(|x| format!("{} {} {}-{}", x.kind, x.name, x.line, x.end_line))
                .collect();
            s.push_str(&format!("    {}\n", syms.join(" · ")));
        }
        s.push_str(&format!(
            "    read lines {} of {}\n",
            ranges_text(&h.ranges),
            h.lines
        ));
    };
    for (i, h) in l.files.iter().enumerate() {
        line(h, i + 1, &mut s);
    }
    if !l.tests.is_empty() {
        s.push_str("Tests:\n");
        for (i, h) in l.tests.iter().enumerate() {
            line(h, i + 1, &mut s);
        }
    }
    if !l.impacted.is_empty() {
        s.push_str("May be affected by changes here:\n");
        for (p, why) in &l.impacted {
            s.push_str(&format!("  - {p} ({why})\n"));
        }
    }
    if !l.guides.is_empty() {
        s.push_str(&format!(
            "Instructions that apply: {}\n",
            l.guides.join(", ")
        ));
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::super::testutil::Repo;
    use super::*;

    #[test]
    fn mentions_find_paths_and_identifiers() {
        let (p, i) = mentions(
            "fix `verify_token` in src/auth/jwt.rs and the AuthGuard::check, plus getUser()",
        );
        assert_eq!(p, ["src/auth/jwt.rs"]);
        assert_eq!(i, ["verify_token", "check", "getUser"]);
    }

    #[test]
    fn locates_auth_flow_with_roles_tests_and_impact() {
        let r = Repo::new(&[
            (
                "src/server.ts",
                "import { router } from './routes/auth.routes';\nimport { payments } from './routes/payment.routes';\nexport const app = createApp(router, payments);\n",
            ),
            (
                "src/routes/auth.routes.ts",
                "import { login, refresh } from '../controllers/auth.controller';\nrouter.post('/login', login);\nrouter.post('/refresh', refresh);\n",
            ),
            (
                "src/routes/payment.routes.ts",
                "import { requireAuth } from '../middleware/authenticate';\nimport { charge } from '../services/payment.service';\nrouter.post('/charge', requireAuth, charge);\n",
            ),
            (
                "src/controllers/auth.controller.ts",
                "import { signToken, verifyToken } from '../services/token.service';\nimport { findUserByEmail } from '../models/user.model';\nexport async function login(req, res) {\n  const user = await findUserByEmail(req.body.email);\n  return res.json({ token: signToken(user) });\n}\nexport async function refresh(req, res) {\n  const claims = verifyToken(req.body.refreshToken);\n  return res.json({ token: signToken(claims) });\n}\n",
            ),
            (
                "src/middleware/authenticate.ts",
                "import { verifyToken } from '../services/token.service';\nexport function requireAuth(req, res, next) {\n  const bearer = req.headers.authorization;\n  if (!verifyToken(bearer)) return res.status(401).end();\n  next();\n}\n",
            ),
            (
                "src/services/token.service.ts",
                "import jwt from 'jsonwebtoken';\nexport function signToken(user) {\n  return jwt.sign({ sub: user.id }, SECRET, { expiresIn: '15m' });\n}\nexport function verifyToken(token) {\n  try { return jwt.verify(token, SECRET); } catch { return null; }\n}\n",
            ),
            (
                "src/services/payment.service.ts",
                "export function charge(req, res) {\n  const amount = Math.round(req.body.amount * 100);\n  return res.json({ amount });\n}\n",
            ),
            (
                "src/models/user.model.ts",
                "export interface User { id: string; email: string; passwordHash: string }\nexport async function findUserByEmail(email) {\n  return db.users.findOne({ email });\n}\n",
            ),
            (
                "src/utils/logger.ts",
                "export function log(msg) { console.log(msg); }\n",
            ),
            (
                "tests/token.service.test.ts",
                "import { verifyToken, signToken } from '../src/services/token.service';\ntest('expired token is rejected', () => {});\n",
            ),
            (
                "tests/payment.test.ts",
                "import { charge } from '../src/services/payment.service';\ntest('charges cents', () => {});\n",
            ),
            (
                "src/models/AGENTS.md",
                "Never change column types without a migration.\n",
            ),
        ]);
        let idx = super::super::RepoIndex::build(&r.root, None, &HashSet::new());
        let l = locate(
            &idx,
            "Users are logged out after a token refresh: verifyToken rejects valid refresh tokens",
            &Options::default(),
        );
        let paths: Vec<&str> = l.files.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths[0], "src/services/token.service.ts", "{}", render(&l));
        for want in [
            "src/controllers/auth.controller.ts",
            "src/middleware/authenticate.ts",
        ] {
            assert!(
                paths[..4].contains(&want),
                "{want} in top 4: {}",
                render(&l)
            );
        }
        assert!(!paths[..4].contains(&"src/utils/logger.ts"));
        let tests: Vec<&str> = l.tests.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(tests[0], "tests/token.service.test.ts", "{}", render(&l));
        let roles: HashMap<&str, Role> =
            l.files.iter().map(|h| (h.path.as_str(), h.role)).collect();
        assert_eq!(roles["src/middleware/authenticate.ts"], Role::Middleware);
        assert_eq!(roles["src/services/token.service.ts"], Role::Service);
        assert!(l.files[0].symbols.iter().any(|s| s.name == "verifyToken"));
        assert!(
            l.read_tokens <= l.whole_tokens && l.whole_tokens < l.repo_tokens,
            "{l:?}"
        );
        let text = render(&l);
        assert!(text.contains("Read these ranges first"), "{text}");

        // Indonesian task, database model expected.
        let l = locate(
            &idx,
            "perbaiki bug autentikasi: login gagal karena pengguna tidak ditemukan berdasarkan email",
            &Options::default(),
        );
        let paths: Vec<&str> = l.files.iter().map(|h| h.path.as_str()).collect();
        assert!(
            paths[..3].contains(&"src/controllers/auth.controller.ts"),
            "{}",
            render(&l)
        );
        assert!(
            paths[..4].contains(&"src/models/user.model.ts"),
            "{}",
            render(&l)
        );
        assert!(
            l.guides.contains(&"src/models/AGENTS.md".to_string()),
            "{}",
            render(&l)
        );

        // Impact: changing the middleware affects the payment routes.
        let l = locate(
            &idx,
            "requireAuth middleware should accept lowercase bearer prefix",
            &Options {
                max_files: 1,
                ..Default::default()
            },
        );
        assert_eq!(l.files[0].path, "src/middleware/authenticate.ts");
        assert!(
            l.impacted
                .iter()
                .any(|(p, _)| p == "src/routes/payment.routes.ts"),
            "{}",
            render(&l)
        );

        let none = locate(&idx, "kubernetes helm chart", &Options::default());
        assert!(none.files.is_empty());
        assert!(render(&none).starts_with("No file in the index"));
    }
}
