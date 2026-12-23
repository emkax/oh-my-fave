//! Repository intelligence: a lazily built, incrementally refreshed index
//! of the workspace that lets the agent find the code a task is about
//! without reading the whole repository.
//!
//! - `lang`: language detection, symbol and import extraction.
//! - `graph`: import resolution into a file dependency graph.
//! - `calls`: references, callers and callees (call hierarchy).
//! - `search`: identifier-aware terms, concept expansion, BM25.
//! - `locate`: task → ranked files, line ranges, tests and impact.
//!
//! The index lives in memory for the session (`RepoCache` in the tool
//! context). It is refreshed on use when files changed on disk (mtime and
//! size) or were changed by the agent's own edit tools.

pub mod calls;
pub mod graph;
pub mod lang;
pub mod locate;
pub mod notes;
pub mod search;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::walk::{WalkOptions, walk};
use lang::{Lang, RawImport, RawSymbol, SymbolKind};
use search::{Bm25, Vocab, term_freqs};

/// Files above this size are listed but not parsed.
pub const MAX_PARSE_BYTES: u64 = 512 * 1024;
/// Stop indexing after this many files.
pub const MAX_FILES: usize = 20_000;
/// Lines of a symbol body that go into its search chunk.
const CHUNK_LINES: usize = 150;
/// Re-check the disk at most this often.
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Folders that are build output or caches in almost every project.
const SKIP_DIRS: &[&str] = &[
    "target",
    "dist",
    ".next",
    ".nuxt",
    "coverage",
    ".gradle",
    ".idea",
    ".turbo",
    ".cache",
    ".tox",
    ".eggs",
    "bower_components",
    ".terraform",
];
const LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
];
pub const GUIDE_NAMES: &[&str] = &["AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];

/// What a file is for, inferred from its path, name and symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Program entry, route table, controller or request handler.
    Entry,
    Middleware,
    /// Data model, schema, migration or repository.
    Model,
    Service,
    Test,
    Config,
    Docs,
    Ui,
    Util,
    Source,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Entry => "entry point",
            Role::Middleware => "middleware",
            Role::Model => "data model",
            Role::Service => "service",
            Role::Test => "test",
            Role::Config => "config",
            Role::Docs => "docs",
            Role::Ui => "ui",
            Role::Util => "utility",
            Role::Source => "source",
        }
    }
}

/// One search chunk: a symbol body or a file header.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Index into the file's symbols, or `None` for the file header.
    pub symbol: Option<usize>,
    pub start: usize,
    pub end: usize,
    pub tf: Vec<(u32, u16)>,
    pub len: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    /// Path relative to the root with `/` separators.
    pub rel: String,
    pub lang: Lang,
    pub bytes: u64,
    pub lines: usize,
    pub stamp: (i128, u64),
    pub role: Role,
    /// Source file with inline tests (`#[cfg(test)]`, doctest blocks).
    pub has_tests: bool,
    pub symbols: Vec<RawSymbol>,
    pub imports: Vec<RawImport>,
    pub chunks: Vec<Chunk>,
    /// Sorted, deduplicated identifier ids (case-sensitive).
    pub idents: Vec<u32>,
    /// `false` when the file was too large, binary or minified to parse.
    pub parsed: bool,
}

impl FileEntry {
    pub fn tokens_estimate(&self) -> usize {
        (self.bytes as usize).div_ceil(4)
    }
}

/// A symbol by position: (file index, symbol index within the file).
pub type SymRef = (usize, usize);

/// An `AGENTS.md` / `CLAUDE.md` below the root.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Guide {
    /// Folder the guide applies to ("" for the root).
    pub dir: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct RepoIndex {
    pub root: PathBuf,
    pub files: Vec<FileEntry>,
    by_path: HashMap<String, usize>,
    /// Exact symbol name → definitions.
    by_name: HashMap<String, Vec<SymRef>>,
    /// Lower-case symbol name → definitions.
    by_lower: HashMap<String, Vec<SymRef>>,
    /// Identifier id → files that contain it.
    ident_files: HashMap<u32, Vec<usize>>,
    pub vocab: Vocab,
    pub bm25: Bm25,
    /// BM25 chunk id → (file, chunk index in the file).
    pub chunk_of: Vec<(usize, usize)>,
    pub graph: graph::Graph,
    pub guides: Vec<Guide>,
    /// The file limit was reached; the index is partial.
    pub truncated: bool,
    pub build_ms: u128,
    /// Files parsed in this build (the rest were reused from the previous one).
    pub reparsed: usize,
}

fn stamp_of(meta: &std::fs::Metadata) -> (i128, u64) {
    let m = crate::tools::stamp(meta);
    (m.mtime_ms, m.len)
}

fn is_test_path(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let dirs: Vec<&str> = lower.split('/').collect();
    dirs[..dirs.len() - 1].iter().any(|d| {
        matches!(
            *d,
            "test" | "tests" | "__tests__" | "spec" | "specs" | "e2e" | "testing"
        )
    }) || name.starts_with("test_")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains("_test.")
        || name.contains("_spec.")
        || name.ends_with("tests.rs")
        || name.ends_with("test.java")
        || name.ends_with("tests.cs")
        || name.ends_with("test.kt")
}

fn classify(rel: &str, lang: Lang, symbols: &[RawSymbol]) -> Role {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let name = *parts.last().unwrap_or(&"");
    let stem = name.split('.').next().unwrap_or(name);
    let ext = name.rsplit('.').next().unwrap_or("");
    let dirs = &parts[..parts.len() - 1];
    let in_dir = |words: &[&str]| dirs.iter().any(|d| words.contains(d));
    // Matches a folder, the file stem, `x_word`/`x-word` stems and `.word.` infixes.
    let has = |words: &[&str]| {
        in_dir(words)
            || words.iter().any(|w| {
                stem == *w
                    || stem.ends_with(&format!("_{w}"))
                    || stem.ends_with(&format!("-{w}"))
                    || name.contains(&format!(".{w}."))
            })
    };
    if is_test_path(rel) {
        return Role::Test;
    }
    if lang == Lang::Markdown {
        return Role::Docs;
    }
    if has(&[
        "middleware",
        "middlewares",
        "interceptor",
        "interceptors",
        "guard",
        "guards",
    ]) {
        return Role::Middleware;
    }
    if has(&[
        "model",
        "models",
        "entity",
        "entities",
        "schema",
        "schemas",
        "migration",
        "migrations",
        "repository",
        "repositories",
        "dao",
        "db",
        "database",
    ]) || ext == "sql"
    {
        return Role::Model;
    }
    if lang == Lang::Config
        || has(&["config", "configs", "settings", "env"])
            && !symbols.iter().any(|s| s.kind.is_callable())
    {
        return Role::Config;
    }
    let ui_ext = matches!(
        ext,
        "tsx" | "jsx" | "vue" | "svelte" | "css" | "scss" | "html"
    );
    let entry_names = [
        "main", "index", "app", "server", "cli", "lib", "routes", "router", "urls", "wsgi", "asgi",
        "program", "startup",
    ];
    if has(&[
        "route",
        "routes",
        "router",
        "routers",
        "controller",
        "controllers",
        "handler",
        "handlers",
        "api",
        "apis",
        "endpoint",
        "endpoints",
        "views",
        "resolvers",
    ]) || in_dir(&["bin", "cmd", "commands"])
        || entry_names.contains(&stem)
        || symbols.iter().any(|s| s.kind == SymbolKind::Route)
    {
        if ui_ext && !has(&["api", "routes", "route"]) {
            return Role::Ui;
        }
        return Role::Entry;
    }
    if in_dir(&[
        "components",
        "component",
        "pages",
        "ui",
        "widgets",
        "layouts",
        "styles",
        "web",
        "frontend",
    ]) || ui_ext
    {
        return Role::Ui;
    }
    if has(&[
        "service",
        "services",
        "core",
        "domain",
        "usecase",
        "usecases",
        "provider",
        "providers",
    ]) {
        return Role::Service;
    }
    if has(&[
        "util", "utils", "helper", "helpers", "common", "shared", "support",
    ]) {
        return Role::Util;
    }
    Role::Source
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8192)].contains(&0)
}

fn parse_file(
    rel: &str,
    text: &str,
    vocab: &mut Vocab,
) -> (Vec<RawSymbol>, Vec<RawImport>, Vec<Chunk>, Vec<u32>, bool) {
    let lang = Lang::from_path(rel);
    let ex = lang::extract(lang, text);
    let lines: Vec<&str> = text.lines().collect();
    let mut chunks = Vec::new();
    let name_list: String = ex
        .symbols
        .iter()
        .map(|s| s.name.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let head: String = lines
        .iter()
        .take(30)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let imports: String = ex
        .imports
        .iter()
        .map(|i| i.spec.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let (tf, len) = term_freqs(
        vocab,
        &[(rel, 4), (&name_list, 1), (&imports, 1), (&head, 1)],
    );
    chunks.push(Chunk {
        symbol: None,
        start: 1,
        end: lines.len().max(1),
        tf,
        len,
    });
    for (si, s) in ex.symbols.iter().enumerate() {
        if matches!(s.kind, SymbolKind::Const | SymbolKind::Macro) && s.end_line == s.line {
            continue;
        }
        let start = s.line.saturating_sub(1);
        let body: String = if s.kind.is_container() {
            // Methods have their own chunks; keep the container small.
            let methods: Vec<&str> = ex
                .symbols
                .iter()
                .filter(|m| m.container.as_deref() == Some(s.name.as_str()))
                .map(|m| m.name.as_str())
                .collect();
            format!("{} {}", s.signature, methods.join(" "))
        } else {
            lines
                .iter()
                .skip(start)
                .take((s.end_line - s.line + 1).min(CHUNK_LINES))
                .copied()
                .collect::<Vec<_>>()
                .join("\n")
        };
        let container = s.container.as_deref().unwrap_or("");
        let (tf, len) = term_freqs(vocab, &[(&s.name, 3), (container, 1), (rel, 1), (&body, 1)]);
        chunks.push(Chunk {
            symbol: Some(si),
            start: s.line,
            end: s.end_line,
            tf,
            len,
        });
    }
    if ex.symbols.is_empty() && lines.len() > 30 {
        // Docs and config: windows of 60 lines, at most 12.
        for (w, block) in lines.chunks(60).enumerate().skip(1).take(11) {
            let (tf, len) = term_freqs(vocab, &[(rel, 1), (&block.join("\n"), 1)]);
            chunks.push(Chunk {
                symbol: None,
                start: w * 60 + 1,
                end: w * 60 + block.len(),
                tf,
                len,
            });
        }
    }
    let mut idents: Vec<u32> = lang::identifiers(text).map(|w| vocab.id(w)).collect();
    idents.sort_unstable();
    idents.dedup();
    let has_tests = match lang {
        Lang::Rust => text.contains("#[cfg(test)]"),
        _ => ex.symbols.iter().any(|s| s.kind == SymbolKind::Test),
    };
    (ex.symbols, ex.imports, chunks, idents, has_tests)
}

impl RepoIndex {
    /// Builds an index of `root`. `prev` lets unchanged files (same mtime
    /// and size) be reused; paths in `force` are parsed again regardless.
    pub fn build(root: &Path, prev: Option<&RepoIndex>, force: &HashSet<String>) -> RepoIndex {
        let started = Instant::now();
        let mut vocab = prev.map(|p| p.vocab.clone()).unwrap_or_default();
        let mut files: Vec<FileEntry> = Vec::new();
        let mut guides: Vec<Guide> = Vec::new();
        let mut truncated = false;
        let mut reparsed = 0usize;
        let opts = WalkOptions::default();
        let mut paths: Vec<(String, PathBuf)> = Vec::new();
        walk(root, &opts, |e| {
            if e.is_dir {
                return true;
            }
            if e.is_symlink {
                return true;
            }
            if e.rel.split('/').any(|seg| SKIP_DIRS.contains(&seg)) {
                return true;
            }
            if paths.len() >= MAX_FILES {
                truncated = true;
                return false;
            }
            paths.push((e.rel.clone(), e.abs.clone()));
            true
        });
        for (rel, abs) in paths {
            let Ok(meta) = std::fs::metadata(&abs) else {
                continue;
            };
            let stamp = stamp_of(&meta);
            let name = rel.rsplit('/').next().unwrap_or(&rel);
            if GUIDE_NAMES.contains(&name) {
                let dir = rel
                    .rsplit_once('/')
                    .map_or(String::new(), |(d, _)| d.to_string());
                if !guides.iter().any(|g| g.dir == dir) {
                    guides.push(Guide {
                        dir,
                        path: rel.clone(),
                    });
                }
            }
            if let Some(p) = prev.and_then(|p| p.file(&rel))
                && p.stamp == stamp
                && !force.contains(&rel)
            {
                files.push(p.clone());
                continue;
            }
            let lang = Lang::from_path(&rel);
            let mut entry = FileEntry {
                rel: rel.clone(),
                lang,
                bytes: meta.len(),
                lines: 0,
                stamp,
                role: Role::Source,
                has_tests: false,
                symbols: Vec::new(),
                imports: Vec::new(),
                chunks: Vec::new(),
                idents: Vec::new(),
                parsed: false,
            };
            let parse =
                meta.len() <= MAX_PARSE_BYTES && !LOCKFILES.contains(&name) && lang != Lang::Other;
            let text = if parse {
                std::fs::read(&abs)
                    .ok()
                    .filter(|b| !is_binary(b))
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            } else {
                None
            };
            if let Some(text) = text {
                entry.lines = text.lines().count();
                let minified = text.lines().take(50).any(|l| l.len() > 3000);
                if !minified {
                    let (symbols, imports, chunks, idents, has_tests) =
                        parse_file(&rel, &text, &mut vocab);
                    entry.symbols = symbols;
                    entry.imports = imports;
                    entry.chunks = chunks;
                    entry.idents = idents;
                    entry.has_tests = has_tests;
                    entry.parsed = true;
                    reparsed += 1;
                }
            }
            if entry.chunks.is_empty() {
                // Unparsed files can still be found by path.
                let (tf, len) = term_freqs(&mut vocab, &[(&rel, 2)]);
                entry.chunks.push(Chunk {
                    symbol: None,
                    start: 1,
                    end: 1,
                    tf,
                    len,
                });
            }
            entry.role = classify(&rel, lang, &entry.symbols);
            files.push(entry);
        }
        guides.sort_by(|a, b| a.dir.len().cmp(&b.dir.len()).then(a.dir.cmp(&b.dir)));
        let mut idx = RepoIndex {
            root: root.to_path_buf(),
            files,
            by_path: HashMap::new(),
            by_name: HashMap::new(),
            by_lower: HashMap::new(),
            ident_files: HashMap::new(),
            vocab,
            bm25: Bm25::default(),
            chunk_of: Vec::new(),
            graph: graph::Graph::default(),
            guides,
            truncated,
            build_ms: 0,
            reparsed,
        };
        idx.derive();
        idx.build_ms = started.elapsed().as_millis();
        idx
    }

    /// Rebuilds lookup tables, the search index and the graph from `files`.
    fn derive(&mut self) {
        for (fi, f) in self.files.iter().enumerate() {
            self.by_path.insert(f.rel.clone(), fi);
            for (si, s) in f.symbols.iter().enumerate() {
                self.by_name
                    .entry(s.name.clone())
                    .or_default()
                    .push((fi, si));
                self.by_lower
                    .entry(s.name.to_ascii_lowercase())
                    .or_default()
                    .push((fi, si));
            }
            for &id in &f.idents {
                self.ident_files.entry(id).or_default().push(fi);
            }
            for (ci, c) in f.chunks.iter().enumerate() {
                self.bm25.add(&c.tf, c.len);
                self.chunk_of.push((fi, ci));
            }
        }
        self.graph = graph::Graph::build(&self.root, &self.files, &self.by_path);
    }

    pub fn file(&self, rel: &str) -> Option<&FileEntry> {
        self.by_path.get(rel).map(|&i| &self.files[i])
    }

    pub fn file_index(&self, rel: &str) -> Option<usize> {
        self.by_path.get(rel).copied()
    }

    pub fn symbol(&self, r: SymRef) -> &RawSymbol {
        &self.files[r.0].symbols[r.1]
    }

    /// Definitions named exactly `name`.
    pub fn definitions(&self, name: &str) -> Vec<SymRef> {
        self.by_name.get(name).cloned().unwrap_or_default()
    }

    /// Definitions whose name matches `query` case-insensitively, by
    /// quality: exact, prefix, substring, then subsequence. `Type::method`
    /// and `Type.method` restrict to methods of `Type`.
    pub fn find_symbols(&self, query: &str, limit: usize) -> Vec<SymRef> {
        let (container, name) = match query.rsplit_once("::").or_else(|| query.rsplit_once('.')) {
            Some((c, n)) if !c.is_empty() && !n.is_empty() => {
                (Some(c.rsplit("::").next().unwrap_or(c)), n)
            }
            _ => (None, query),
        };
        let q = name.to_ascii_lowercase();
        let in_container = |r: &SymRef| {
            container.is_none_or(|c| {
                self.symbol(*r)
                    .container
                    .as_deref()
                    .is_some_and(|x| x.eq_ignore_ascii_case(c))
            })
        };
        let mut out: Vec<(u8, SymRef)> = Vec::new();
        if let Some(v) = self.by_name.get(name) {
            out.extend(v.iter().filter(|r| in_container(r)).map(|r| (0, *r)));
        }
        if let Some(v) = self.by_lower.get(&q) {
            out.extend(v.iter().filter(|r| in_container(r)).map(|r| (1, *r)));
        }
        if out.len() < limit {
            for (lname, refs) in &self.by_lower {
                let rank = if lname.starts_with(&q) {
                    2
                } else if lname.contains(&q) {
                    3
                } else if q.len() >= 3 && subsequence(&q, lname) {
                    4
                } else {
                    continue;
                };
                out.extend(refs.iter().filter(|r| in_container(r)).map(|r| (rank, *r)));
            }
        }
        out.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| {
                    kind_rank(self.symbol(a.1).kind).cmp(&kind_rank(self.symbol(b.1).kind))
                })
                .then_with(|| {
                    self.symbol(a.1)
                        .name
                        .len()
                        .cmp(&self.symbol(b.1).name.len())
                })
                .then_with(|| self.files[a.1.0].rel.cmp(&self.files[b.1.0].rel))
                .then(a.1.1.cmp(&b.1.1))
        });
        let mut seen = HashSet::new();
        out.into_iter()
            .map(|(_, r)| r)
            .filter(|r| seen.insert(*r))
            .take(limit)
            .collect()
    }

    /// Files that contain the identifier `name` (exact case).
    pub fn files_with_ident(&self, name: &str) -> Vec<usize> {
        self.vocab
            .get(name)
            .and_then(|id| self.ident_files.get(&id))
            .cloned()
            .unwrap_or_default()
    }

    /// The innermost symbol of `file` that spans `line`.
    pub fn enclosing(&self, file: usize, line: usize) -> Option<usize> {
        self.files[file]
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| s.line <= line && line <= s.end_line && s.kind != SymbolKind::Route)
            .min_by_key(|(_, s)| s.end_line - s.line)
            .map(|(i, _)| i)
    }

    /// Guides (AGENTS.md / CLAUDE.md) that apply to `rel`, outermost first.
    pub fn guides_for(&self, rel: &str) -> Vec<&Guide> {
        self.guides
            .iter()
            .filter(|g| g.dir.is_empty() || rel == g.dir || rel.starts_with(&format!("{}/", g.dir)))
            .collect()
    }

    pub fn total_tokens(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.parsed)
            .map(FileEntry::tokens_estimate)
            .sum()
    }

    pub fn symbol_count(&self) -> usize {
        self.files.iter().map(|f| f.symbols.len()).sum()
    }

    /// Path relative to the root for an absolute path inside it.
    pub fn rel_of(&self, abs: &Path) -> Option<String> {
        abs.strip_prefix(&self.root)
            .ok()
            .map(|r| r.to_string_lossy().replace('\\', "/"))
    }

    /// Languages by number of parsed files, most common first.
    pub fn languages(&self) -> Vec<(Lang, usize)> {
        let mut m: HashMap<Lang, usize> = HashMap::new();
        for f in self.files.iter().filter(|f| f.lang.is_code()) {
            *m.entry(f.lang).or_default() += 1;
        }
        let mut v: Vec<(Lang, usize)> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.as_str().cmp(b.0.as_str())));
        v
    }

    /// Reads a file's text (for references and snippets).
    pub fn read_text(&self, file: usize) -> Option<String> {
        let f = &self.files[file];
        if !f.parsed {
            return None;
        }
        std::fs::read(self.root.join(&f.rel))
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

fn kind_rank(k: SymbolKind) -> u8 {
    match k {
        SymbolKind::Function | SymbolKind::Method => 0,
        SymbolKind::Struct
        | SymbolKind::Class
        | SymbolKind::Interface
        | SymbolKind::Trait
        | SymbolKind::Enum => 1,
        SymbolKind::Type | SymbolKind::Const | SymbolKind::Macro | SymbolKind::Module => 2,
        SymbolKind::Route => 3,
        SymbolKind::Impl => 4,
        SymbolKind::Test => 5,
    }
}

fn subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

/// The session's index, built on first use and refreshed when files change.
#[derive(Debug)]
pub struct RepoCache {
    root: PathBuf,
    state: Mutex<CacheState>,
}

#[derive(Debug, Default)]
struct CacheState {
    index: Option<Arc<RepoIndex>>,
    dirty: HashSet<String>,
    checked: Option<Instant>,
}

impl RepoCache {
    pub fn new(root: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            root: root.into(),
            state: Mutex::new(CacheState::default()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Marks files the agent changed, so the next use re-parses them.
    pub fn mark_dirty(&self, abs_paths: &[PathBuf]) {
        if let Ok(mut s) = self.state.lock() {
            for p in abs_paths {
                if let Ok(rel) = p.strip_prefix(&self.root) {
                    s.dirty.insert(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }

    /// The index if it was already built, without touching the disk.
    pub fn peek(&self) -> Option<Arc<RepoIndex>> {
        self.state.lock().ok().and_then(|s| s.index.clone())
    }

    /// The current index, building or refreshing it if needed. Blocking;
    /// async callers use `get_async`.
    pub fn get(&self) -> Arc<RepoIndex> {
        let (prev, dirty, stale) = {
            let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let stale = s.checked.is_none_or(|t| t.elapsed() >= REFRESH_INTERVAL);
            (s.index.clone(), s.dirty.clone(), stale)
        };
        if let Some(p) = &prev
            && dirty.is_empty()
            && !stale
        {
            return p.clone();
        }
        if let Some(p) = &prev
            && dirty.is_empty()
            && !changed_on_disk(p)
        {
            if let Ok(mut s) = self.state.lock() {
                s.checked = Some(Instant::now());
            }
            return p.clone();
        }
        let built = Arc::new(RepoIndex::build(&self.root, prev.as_deref(), &dirty));
        if let Ok(mut s) = self.state.lock() {
            s.index = Some(built.clone());
            for d in &dirty {
                s.dirty.remove(d);
            }
            s.checked = Some(Instant::now());
        }
        built
    }

    pub async fn get_async(self: &Arc<Self>) -> Arc<RepoIndex> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.get())
            .await
            .unwrap_or_else(|_| Arc::new(RepoIndex::build(&self.root, None, &HashSet::new())))
    }
}

/// Whether any indexed file changed, appeared or disappeared since `idx` was built.
fn changed_on_disk(idx: &RepoIndex) -> bool {
    let mut seen = 0usize;
    let mut changed = false;
    walk(&idx.root, &WalkOptions::default(), |e| {
        if e.is_dir || e.is_symlink || e.rel.split('/').any(|s| SKIP_DIRS.contains(&s)) {
            return true;
        }
        seen += 1;
        match (idx.file(&e.rel), std::fs::metadata(&e.abs)) {
            (Some(f), Ok(m)) if f.stamp == stamp_of(&m) => true,
            (None, _) if seen > MAX_FILES => true,
            _ => {
                changed = true;
                false
            }
        }
    });
    changed || seen.min(MAX_FILES) != idx.files.len()
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::PathBuf;

    pub struct Repo {
        pub root: PathBuf,
    }

    impl Repo {
        pub fn new(files: &[(&str, &str)]) -> Self {
            let root = std::env::temp_dir()
                .join(format!("ohmyfave-repo-{}", uuid::Uuid::new_v4().simple()));
            for (rel, text) in files {
                let p = root.join(rel);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, text).unwrap();
            }
            std::fs::create_dir_all(&root).unwrap();
            Self {
                root: crate::tools::strip_verbatim_prefix(std::fs::canonicalize(root).unwrap()),
            }
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::Repo;
    use super::*;

    #[test]
    fn classifies_roles_and_tests() {
        let r = |p: &str| classify(p, Lang::from_path(p), &[]);
        assert_eq!(r("src/middleware/authenticate.ts"), Role::Middleware);
        assert_eq!(r("src/models/user.model.ts"), Role::Model);
        assert_eq!(r("src/routes/auth.routes.ts"), Role::Entry);
        assert_eq!(r("src/controllers/auth.controller.ts"), Role::Entry);
        assert_eq!(r("src/services/token.service.ts"), Role::Service);
        assert_eq!(r("tests/auth.test.ts"), Role::Test);
        assert_eq!(r("app/tests/test_orders.py"), Role::Test);
        assert_eq!(r("pkg/auth/jwt_test.go"), Role::Test);
        assert_eq!(r("src/main.rs"), Role::Entry);
        assert_eq!(r("migrations/001_init.sql"), Role::Model);
        assert_eq!(r("docs/setup.md"), Role::Docs);
        assert_eq!(r("Cargo.toml"), Role::Config);
        assert_eq!(r("web/components/LoginForm.tsx"), Role::Ui);
        assert_eq!(r("src/utils/logger.ts"), Role::Util);
    }

    #[test]
    fn builds_finds_symbols_guides_and_refreshes_incrementally() {
        let repo = Repo::new(&[
            (
                "src/auth.rs",
                "pub fn verify_token(t: &str) -> bool {\n    !t.is_empty()\n}\n",
            ),
            (
                "src/lib.rs",
                "mod auth;\npub fn run() { auth::verify_token(\"x\"); }\n",
            ),
            ("src/db/AGENTS.md", "Never drop tables.\n"),
            ("AGENTS.md", "Root rules.\n"),
            ("target/debug/junk.rs", "fn junk() {}\n"),
            ("big.bin", "\0\0\0"),
        ]);
        let idx = RepoIndex::build(&repo.root, None, &HashSet::new());
        assert!(idx.file("src/auth.rs").is_some());
        assert!(
            idx.file("target/debug/junk.rs").is_none(),
            "build output skipped"
        );
        let d = idx.definitions("verify_token");
        assert_eq!(d.len(), 1);
        assert_eq!(idx.symbol(d[0]).line, 1);
        assert_eq!(
            idx.find_symbols("VerifyTok", 5).len(),
            1,
            "prefix, case-insensitive"
        );
        assert_eq!(idx.find_symbols("vrfytkn", 5).len(), 1, "subsequence");
        assert_eq!(idx.files_with_ident("verify_token").len(), 2);
        let guides: Vec<&str> = idx
            .guides_for("src/db/user.rs")
            .iter()
            .map(|g| g.path.as_str())
            .collect();
        assert_eq!(guides, ["AGENTS.md", "src/db/AGENTS.md"]);
        assert_eq!(idx.reparsed, 4);

        let cache = RepoCache::new(&repo.root);
        let first = cache.get();
        assert!(
            Arc::ptr_eq(&first, &cache.get()),
            "no disk check within the interval"
        );
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(
            repo.root.join("src/auth.rs"),
            "pub fn verify_token(t: &str) -> bool { true }\npub fn sign_token() {}\n",
        )
        .unwrap();
        cache.mark_dirty(&[repo.root.join("src/auth.rs")]);
        let second = cache.get();
        assert_eq!(second.reparsed, 1, "only the changed file is parsed again");
        assert_eq!(second.definitions("sign_token").len(), 1);
        assert_eq!(
            second.definitions("run").len(),
            1,
            "unchanged files are reused"
        );
    }
}
