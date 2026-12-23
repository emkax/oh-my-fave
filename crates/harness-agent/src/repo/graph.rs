//! File dependency graph from imports.
//!
//! Each language's import specifiers are resolved to files of the index:
//! Rust `mod`/`use` paths (crate, super, self and workspace crates),
//! JS/TS relative specifiers (with extension, `index` and `.js`→`.ts`
//! rules and `@/`/`~/` aliases), Python relative and dotted modules, Go
//! packages through `go.mod`, Java/Kotlin packages, C/C++ quoted includes,
//! Ruby `require_relative` and PHP includes. Anything that does not
//! resolve to a workspace file is recorded as an external dependency.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use super::lang::Lang;
use super::{FileEntry, Role};

#[derive(Debug, Clone, Default)]
pub struct Graph {
    /// file → files it imports.
    pub deps: Vec<Vec<usize>>,
    /// file → files that import it.
    pub rdeps: Vec<Vec<usize>>,
    /// file → external packages or modules it imports.
    pub externals: Vec<Vec<String>>,
}

fn normalize(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

fn dir_of(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() {
        normalize(rest)
    } else {
        normalize(&format!("{dir}/{rest}"))
    }
}

struct RustCrate {
    /// Folder of the crate's Cargo.toml (relative to the root).
    dir: String,
    /// Folder of the crate's `src` (relative to the root).
    src: String,
    /// Crate name with `-` replaced by `_`.
    ident: String,
}

struct Resolver<'a> {
    files: &'a [FileEntry],
    by_path: &'a HashMap<String, usize>,
    crates: Vec<RustCrate>,
    /// Go module path → folder of its go.mod.
    go_modules: Vec<(String, String)>,
    /// Python dotted module suffix → files.
    py_modules: HashMap<String, Vec<usize>>,
    /// Folder → files directly in it.
    dir_files: HashMap<String, Vec<usize>>,
    /// File name stem → files (Java/Kotlin/C# classes, C headers).
    by_stem: HashMap<String, Vec<usize>>,
}

impl<'a> Resolver<'a> {
    fn new(root: &Path, files: &'a [FileEntry], by_path: &'a HashMap<String, usize>) -> Self {
        let mut crates = Vec::new();
        let mut go_modules = Vec::new();
        let mut py_modules: HashMap<String, Vec<usize>> = HashMap::new();
        let mut dir_files: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_stem: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            let name = f.rel.rsplit('/').next().unwrap_or(&f.rel);
            dir_files
                .entry(dir_of(&f.rel).to_string())
                .or_default()
                .push(i);
            if let Some(stem) = name.split('.').next() {
                by_stem.entry(stem.to_string()).or_default().push(i);
            }
            if name == "Cargo.toml"
                && let Ok(text) = std::fs::read_to_string(root.join(&f.rel))
                && let Some(pkg) = cargo_package_name(&text)
            {
                let dir = dir_of(&f.rel);
                crates.push(RustCrate {
                    dir: dir.to_string(),
                    src: join(dir, "src"),
                    ident: pkg.replace('-', "_"),
                });
            }
            if name == "go.mod"
                && let Ok(text) = std::fs::read_to_string(root.join(&f.rel))
                && let Some(m) = text.lines().find_map(|l| l.trim().strip_prefix("module "))
            {
                go_modules.push((m.trim().to_string(), dir_of(&f.rel).to_string()));
            }
            if f.lang == Lang::Python {
                let no_ext = f.rel.trim_end_matches(".pyi").trim_end_matches(".py");
                let no_ext = no_ext.trim_end_matches("/__init__");
                let parts: Vec<&str> = no_ext.split('/').collect();
                for k in 0..parts.len() {
                    py_modules.entry(parts[k..].join(".")).or_default().push(i);
                }
            }
        }
        // Longest src first so nested crates win.
        crates.sort_by_key(|c| std::cmp::Reverse(c.src.len()));
        Self {
            files,
            by_path,
            crates,
            go_modules,
            py_modules,
            dir_files,
            by_stem,
        }
    }

    fn exists(&self, rel: &str) -> Option<usize> {
        self.by_path.get(rel).copied()
    }

    fn first(&self, candidates: impl IntoIterator<Item = String>) -> Option<usize> {
        candidates.into_iter().find_map(|c| self.exists(&c))
    }

    fn resolve(&self, file: usize, spec: &str) -> Result<Vec<usize>, String> {
        let f = &self.files[file];
        let found = match f.lang {
            Lang::Rust => self.rust(f, spec),
            Lang::TypeScript | Lang::JavaScript => self.js(f, spec),
            Lang::Python => self.python(f, spec),
            Lang::Go => self.go(spec),
            Lang::Java | Lang::Kotlin => self.jvm(spec),
            Lang::C | Lang::Cpp => self.include(f, spec),
            Lang::Ruby => self
                .first([
                    join(dir_of(&f.rel), &format!("{spec}.rb")),
                    format!("{spec}.rb"),
                    format!("lib/{spec}.rb"),
                ])
                .into_iter()
                .collect(),
            Lang::Php => self
                .first([join(dir_of(&f.rel), spec), normalize(spec)])
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        if found.is_empty() {
            Err(external_name(f.lang, spec))
        } else {
            Ok(found)
        }
    }

    /// The crate a file belongs to: its `src`, or its `tests`, `benches`,
    /// `examples` and build script (which see the crate's library by name).
    fn rust_crate_of(&self, rel: &str) -> Option<&RustCrate> {
        self.crates
            .iter()
            .filter(|c| c.dir.is_empty() || rel.starts_with(&format!("{}/", c.dir)))
            .max_by_key(|c| c.dir.len())
    }

    /// Module path of a Rust file inside its crate: `src/tools/bash.rs` → [tools, bash].
    fn rust_module(&self, rel: &str, krate: &RustCrate) -> Vec<String> {
        let Some(inner) = rel.strip_prefix(&format!("{}/", krate.src)) else {
            // Integration tests, benches and examples are crate roots of their own.
            return Vec::new();
        };
        let inner = inner.trim_end_matches(".rs");
        let mut segs: Vec<String> = inner.split('/').map(String::from).collect();
        if matches!(
            segs.last().map(String::as_str),
            Some("mod" | "lib" | "main")
        ) {
            segs.pop();
        }
        if segs.first().map(String::as_str) == Some("bin") {
            segs.clear();
        }
        segs
    }

    /// The deepest module file for `segs` under `src`.
    fn rust_path(&self, src: &str, segs: &[String]) -> Option<usize> {
        for k in (1..=segs.len()).rev() {
            let p = format!("{src}/{}", segs[..k].join("/"));
            if let Some(i) = self.first([format!("{p}.rs"), format!("{p}/mod.rs")]) {
                return Some(i);
            }
        }
        None
    }

    fn rust(&self, f: &FileEntry, spec: &str) -> Vec<usize> {
        let Some(krate) = self.rust_crate_of(&f.rel) else {
            return Vec::new();
        };
        let here = self.rust_module(&f.rel, krate);
        let segs: Vec<String> = spec.split("::").map(|s| s.trim().to_string()).collect();
        if segs.len() == 1 && !spec.contains("::") {
            // `mod x;`: a child of this module.
            let mut child = here.clone();
            child.push(segs[0].clone());
            let p = format!("{}/{}", krate.src, child.join("/"));
            return self
                .first([format!("{p}.rs"), format!("{p}/mod.rs")])
                .into_iter()
                .collect();
        }
        let (src, path): (String, Vec<String>) = match segs[0].as_str() {
            "crate" => (krate.src.clone(), segs[1..].to_vec()),
            "self" => (
                krate.src.clone(),
                here.iter()
                    .cloned()
                    .chain(segs[1..].iter().cloned())
                    .collect(),
            ),
            "super" => {
                let mut base = here.clone();
                let mut rest = &segs[..];
                while rest.first().map(String::as_str) == Some("super") {
                    base.pop();
                    rest = &rest[1..];
                }
                (
                    krate.src.clone(),
                    base.into_iter().chain(rest.iter().cloned()).collect(),
                )
            }
            first => match self.crates.iter().find(|c| c.ident == first) {
                Some(other) => (other.src.clone(), segs[1..].to_vec()),
                None => {
                    // Uniform paths: a module of this crate in scope.
                    let mut local = here.clone();
                    local.extend(segs.iter().cloned());
                    if let Some(i) = self
                        .rust_path(&krate.src, &local)
                        .filter(|_| !local.is_empty())
                    {
                        return vec![i];
                    }
                    return self.rust_path(&krate.src, &segs).into_iter().collect();
                }
            },
        };
        if path.is_empty() {
            return self
                .first([format!("{src}/lib.rs"), format!("{src}/main.rs")])
                .into_iter()
                .collect();
        }
        match self.rust_path(&src, &path) {
            Some(i) => vec![i],
            // `crate::Item` re-exported from the crate root.
            None => self
                .first([format!("{src}/lib.rs"), format!("{src}/main.rs")])
                .filter(|_| path.len() == 1)
                .into_iter()
                .collect(),
        }
    }

    fn js(&self, f: &FileEntry, spec: &str) -> Vec<usize> {
        let base = if spec.starts_with('.') {
            join(dir_of(&f.rel), spec)
        } else if let Some(rest) = spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
            // The alias points at the project's `src`: the nearest `src`
            // folder above the importer, then `src/` at the root.
            let mut cand = Vec::new();
            let parts: Vec<&str> = f.rel.split('/').collect();
            if let Some(k) = parts.iter().rposition(|p| *p == "src") {
                cand.push(join(&parts[..=k].join("/"), rest));
            }
            cand.extend([join("src", rest), normalize(rest)]);
            return cand
                .iter()
                .find_map(|c| self.js_candidates(c))
                .into_iter()
                .collect();
        } else if spec.starts_with('/') {
            normalize(spec)
        } else {
            return Vec::new();
        };
        self.js_candidates(&base).into_iter().collect()
    }

    fn js_candidates(&self, base: &str) -> Option<usize> {
        const EXTS: &[&str] = &[
            ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".d.ts", ".vue",
            ".svelte",
        ];
        let mut cands = vec![base.to_string()];
        cands.extend(EXTS.iter().map(|e| format!("{base}{e}")));
        for e in [".js", ".jsx", ".mjs", ".cjs"] {
            if let Some(stem) = base.strip_suffix(e) {
                cands.extend(
                    [".ts", ".tsx", ".mts", ".cts"]
                        .iter()
                        .map(|t| format!("{stem}{t}")),
                );
            }
        }
        cands.extend(
            [
                "index.ts",
                "index.tsx",
                "index.js",
                "index.jsx",
                "index.mjs",
            ]
            .iter()
            .map(|i| format!("{base}/{i}")),
        );
        self.first(cands)
    }

    fn python(&self, f: &FileEntry, spec: &str) -> Vec<usize> {
        let dots = spec.chars().take_while(|c| *c == '.').count();
        if dots > 0 {
            let mut dir = dir_of(&f.rel).to_string();
            for _ in 1..dots {
                dir = dir_of(&dir).to_string();
            }
            let rest = spec[dots..].replace('.', "/");
            // `from .a.b import c`: try a/b/c, then a/b.
            let mut tries = vec![rest.clone()];
            if let Some((parent, _)) = rest.rsplit_once('/') {
                tries.push(parent.to_string());
            } else if !rest.is_empty() {
                tries.push(String::new());
            }
            for t in tries {
                let p = if t.is_empty() {
                    dir.clone()
                } else {
                    join(&dir, &t)
                };
                if let Some(i) = self.first([
                    format!("{p}.py"),
                    format!("{p}/__init__.py"),
                    format!("{p}.pyi"),
                ]) {
                    return vec![i];
                }
            }
            return Vec::new();
        }
        let pick = |key: &str| -> Option<usize> {
            let v = self.py_modules.get(key)?;
            // Prefer the candidate closest to the importer.
            v.iter()
                .copied()
                .max_by_key(|&i| common_prefix(&self.files[i].rel, &f.rel))
        };
        if let Some(i) = pick(spec) {
            return vec![i];
        }
        // `from a.b import c` where c is a name defined in a/b.py.
        spec.rsplit_once('.')
            .and_then(|(m, _)| pick(m))
            .into_iter()
            .collect()
    }

    fn go(&self, spec: &str) -> Vec<usize> {
        for (module, dir) in &self.go_modules {
            if let Some(rest) = spec.strip_prefix(module.as_str()) {
                let d = join(dir, rest.trim_start_matches('/'));
                return self
                    .dir_files
                    .get(&d)
                    .map(|v| {
                        v.iter()
                            .copied()
                            .filter(|&i| {
                                self.files[i].lang == Lang::Go
                                    && !self.files[i].rel.ends_with("_test.go")
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
        }
        Vec::new()
    }

    fn jvm(&self, spec: &str) -> Vec<usize> {
        let path = spec.trim_end_matches(".*").replace('.', "/");
        if spec.ends_with(".*") {
            return self
                .dir_files
                .iter()
                .filter(|(d, _)| d.ends_with(&path))
                .flat_map(|(_, v)| v.iter().copied())
                .filter(|&i| matches!(self.files[i].lang, Lang::Java | Lang::Kotlin))
                .collect();
        }
        let class = path.rsplit('/').next().unwrap_or(&path);
        self.by_stem
            .get(class)
            .map(|v| {
                v.iter()
                    .copied()
                    .filter(|&i| {
                        let r = &self.files[i].rel;
                        r.ends_with(&format!("{path}.java")) || r.ends_with(&format!("{path}.kt"))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn include(&self, f: &FileEntry, spec: &str) -> Vec<usize> {
        if let Some(i) = self.first([
            join(dir_of(&f.rel), spec),
            normalize(spec),
            join("include", spec),
            join("src", spec),
        ]) {
            return vec![i];
        }
        let name = spec.rsplit('/').next().unwrap_or(spec);
        let stem = name.split('.').next().unwrap_or(name);
        let hits: Vec<usize> = self
            .by_stem
            .get(stem)
            .map(|v| {
                v.iter()
                    .copied()
                    .filter(|&i| self.files[i].rel.ends_with(spec))
                    .collect()
            })
            .unwrap_or_default();
        if hits.len() == 1 { hits } else { Vec::new() }
    }
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.split('/')
        .zip(b.split('/'))
        .take_while(|(x, y)| x == y)
        .count()
}

fn cargo_package_name(toml: &str) -> Option<String> {
    let mut in_package = false;
    for line in toml.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == "[package]";
            continue;
        }
        if in_package
            && let Some(rest) = t.strip_prefix("name")
            && let Some(v) = rest.trim_start().strip_prefix('=')
        {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn external_name(lang: Lang, spec: &str) -> String {
    match lang {
        Lang::Rust => spec.split("::").next().unwrap_or(spec).to_string(),
        Lang::TypeScript | Lang::JavaScript => {
            let mut parts = spec.split('/');
            match parts.next() {
                Some(s) if s.starts_with('@') => format!("{s}/{}", parts.next().unwrap_or("")),
                Some(s) => s.to_string(),
                None => spec.to_string(),
            }
        }
        Lang::Python => spec.split('.').next().unwrap_or(spec).to_string(),
        _ => spec.to_string(),
    }
}

impl Graph {
    pub fn build(root: &Path, files: &[FileEntry], by_path: &HashMap<String, usize>) -> Graph {
        let r = Resolver::new(root, files, by_path);
        let n = files.len();
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut externals: Vec<Vec<String>> = vec![Vec::new(); n];
        for (i, f) in files.iter().enumerate() {
            let mut seen = HashSet::new();
            let mut ext = HashSet::new();
            for imp in &f.imports {
                match r.resolve(i, &imp.spec) {
                    Ok(targets) => {
                        for t in targets {
                            if t != i && seen.insert(t) {
                                deps[i].push(t);
                            }
                        }
                    }
                    Err(name) => {
                        let local = name.starts_with('.')
                            || matches!(name.as_str(), "crate" | "super" | "self");
                        if !local && !name.is_empty() && ext.insert(name.clone()) {
                            externals[i].push(name);
                        }
                    }
                }
            }
            externals[i].sort();
        }
        let mut rdeps: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, d) in deps.iter().enumerate() {
            for &t in d {
                rdeps[t].push(i);
            }
        }
        Graph {
            deps,
            rdeps,
            externals,
        }
    }

    /// Files that (transitively, up to `depth`) import `start`, with their
    /// distance and the file they reach `start` through.
    pub fn dependents(&self, start: &[usize], depth: usize) -> Vec<(usize, usize, usize)> {
        let mut dist: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut q: VecDeque<(usize, usize)> = start.iter().map(|&s| (s, 0)).collect();
        let starts: HashSet<usize> = start.iter().copied().collect();
        while let Some((f, d)) = q.pop_front() {
            if d >= depth {
                continue;
            }
            for &up in &self.rdeps[f] {
                if starts.contains(&up) || dist.contains_key(&up) {
                    continue;
                }
                dist.insert(up, (d + 1, f));
                q.push_back((up, d + 1));
            }
        }
        let mut out: Vec<(usize, usize, usize)> =
            dist.into_iter().map(|(f, (d, via))| (f, d, via)).collect();
        out.sort_by_key(|&(f, d, _)| (d, f));
        out
    }

    /// Files `start` depends on (transitively, up to `depth`).
    pub fn dependencies(&self, start: usize, depth: usize) -> Vec<(usize, usize)> {
        let mut dist: HashMap<usize, usize> = HashMap::new();
        let mut q: VecDeque<(usize, usize)> = VecDeque::from([(start, 0)]);
        while let Some((f, d)) = q.pop_front() {
            if d >= depth {
                continue;
            }
            for &down in &self.deps[f] {
                if down == start || dist.contains_key(&down) {
                    continue;
                }
                dist.insert(down, d + 1);
                q.push_back((down, d + 1));
            }
        }
        let mut out: Vec<(usize, usize)> = dist.into_iter().collect();
        out.sort_by_key(|&(f, d)| (d, f));
        out
    }
}

/// Test files for `file`: tests that import it (directly or through one
/// other file) and tests named after it (`x.test.ts`, `test_x.py`,
/// `x_test.go`, `tests/x.rs`). The file itself when it has inline tests.
pub fn tests_for(files: &[FileEntry], g: &Graph, file: usize) -> Vec<(usize, &'static str)> {
    let mut out: Vec<(usize, &'static str)> = Vec::new();
    let push = |i: usize, why: &'static str, out: &mut Vec<(usize, &'static str)>| {
        if !out.iter().any(|(x, _)| *x == i) {
            out.push((i, why));
        }
    };
    if files[file].has_tests {
        push(file, "inline tests", &mut out);
    }
    for &up in &g.rdeps[file] {
        if files[up].role == Role::Test {
            push(up, "imports it", &mut out);
        }
    }
    for &up in &g.rdeps[file] {
        for &up2 in &g.rdeps[up] {
            if files[up2].role == Role::Test {
                push(up2, "imports a dependent", &mut out);
            }
        }
    }
    let base = |rel: &str| -> String {
        let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
        let mut stem = name
            .rsplit_once('.')
            .map_or(name.clone(), |(s, _)| s.to_string());
        for pat in [".test", ".spec", "_test", "_spec", "test_", "tests"] {
            stem = stem.replace(pat, "");
        }
        stem.trim_matches(['_', '-', '.']).to_string()
    };
    let target = super::search::stem(&base(&files[file].rel));
    if target.len() >= 3 {
        for (i, f) in files.iter().enumerate() {
            if i != file
                && f.role == Role::Test
                && f.lang.is_code()
                && super::search::stem(&base(&f.rel)) == target
            {
                push(i, "named after it", &mut out);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::RepoIndex;
    use super::super::testutil::Repo;
    use super::*;

    fn deps_of(idx: &RepoIndex, rel: &str) -> Vec<String> {
        let i = idx.file_index(rel).unwrap();
        let mut v: Vec<String> = idx.graph.deps[i]
            .iter()
            .map(|&d| idx.files[d].rel.clone())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn resolves_imports_across_languages() {
        let repo = Repo::new(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"core\", \"app\"]\n"),
            ("core/Cargo.toml", "[package]\nname = \"my-core\"\n"),
            ("core/src/lib.rs", "pub mod gate;\npub mod tools;\n"),
            (
                "core/src/gate.rs",
                "use crate::tools::bash::run;\nuse super::tools;\npub fn check() {}\n",
            ),
            ("core/src/tools/mod.rs", "pub mod bash;\n"),
            (
                "core/src/tools/bash.rs",
                "use super::super::gate::check;\npub fn run() { crate::gate::check(); }\n",
            ),
            (
                "core/tests/flow.rs",
                "use my_core::gate::check;\n#[test] fn t() { check(); }\n",
            ),
            ("app/Cargo.toml", "[package]\nname = \"app\"\n"),
            (
                "app/src/main.rs",
                "use my_core::gate::check;\nuse serde::Serialize;\nfn main() {}\n",
            ),
            (
                "web/src/api/client.ts",
                "import { x } from './util.js';\nimport y from '@/lib/z';\nimport 'react';\n",
            ),
            ("web/src/api/util.ts", "export const x = 1;\n"),
            ("web/src/lib/z/index.ts", "export default 1;\n"),
            ("py/app/__init__.py", ""),
            (
                "py/app/api/orders.py",
                "from ..models.order import Order\nfrom app.services import pricing\nimport os\n",
            ),
            ("py/app/models/order.py", "class Order: pass\n"),
            ("py/app/services/pricing.py", "def total(): pass\n"),
            ("go.mod", "module example.com/shop\n"),
            (
                "cmd/main.go",
                "package main\nimport \"example.com/shop/pkg/auth\"\n",
            ),
            ("pkg/auth/jwt.go", "package auth\n"),
            ("pkg/auth/jwt_test.go", "package auth\n"),
            ("c/src/a.c", "#include \"a.h\"\n#include <stdio.h>\n"),
            ("c/src/a.h", "int a(void);\n"),
        ]);
        let idx = RepoIndex::build(&repo.root, None, &HashSet::new());
        assert_eq!(
            deps_of(&idx, "core/src/gate.rs"),
            ["core/src/tools/bash.rs", "core/src/tools/mod.rs"]
        );
        assert_eq!(
            deps_of(&idx, "core/src/tools/bash.rs"),
            ["core/src/gate.rs"]
        );
        assert_eq!(
            deps_of(&idx, "core/src/lib.rs"),
            ["core/src/gate.rs", "core/src/tools/mod.rs"]
        );
        assert_eq!(deps_of(&idx, "app/src/main.rs"), ["core/src/gate.rs"]);
        assert_eq!(
            deps_of(&idx, "core/tests/flow.rs"),
            ["core/src/gate.rs"],
            "integration tests see the crate by name"
        );
        let main = idx.file_index("app/src/main.rs").unwrap();
        assert_eq!(idx.graph.externals[main], ["serde"]);
        assert_eq!(
            deps_of(&idx, "web/src/api/client.ts"),
            ["web/src/api/util.ts", "web/src/lib/z/index.ts"]
        );
        assert_eq!(
            deps_of(&idx, "py/app/api/orders.py"),
            ["py/app/models/order.py", "py/app/services/pricing.py"]
        );
        assert_eq!(deps_of(&idx, "cmd/main.go"), ["pkg/auth/jwt.go"]);
        assert_eq!(deps_of(&idx, "c/src/a.c"), ["c/src/a.h"]);
        let gate = idx.file_index("core/src/gate.rs").unwrap();
        let up: Vec<&str> = idx
            .graph
            .dependents(&[gate], 2)
            .iter()
            .map(|(f, _, _)| idx.files[*f].rel.as_str())
            .collect();
        assert!(
            up.contains(&"app/src/main.rs") && up.contains(&"core/src/lib.rs"),
            "{up:?}"
        );
        let jwt = idx.file_index("pkg/auth/jwt.go").unwrap();
        let tests: Vec<&str> = tests_for(&idx.files, &idx.graph, jwt)
            .iter()
            .map(|(f, _)| idx.files[*f].rel.as_str())
            .collect();
        assert_eq!(tests, ["pkg/auth/jwt_test.go"]);
    }
}
