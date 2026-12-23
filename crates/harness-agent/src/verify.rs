//! Verification engine: decides whether a change is actually done.
//!
//! For the files a task changed, in order, stopping early on failure:
//!
//! 1. **Patch validation**: conflict markers, invalid JSON, mixed line
//!    endings, and unexpectedly large rewrites.
//! 2. **Diagnostics**: the project's compiler or type checker (and linters
//!    with `lint`) for the changed files.
//! 3. **Targeted tests**: tests selected from the changed files through the
//!    repository index: tests that import them or a direct dependent,
//!    tests named after them, and inline tests (Rust module filters).
//! 4. **Regression run**: the affected projects' full test suites, when
//!    targeted tests pass. Failures are compared with the baseline
//!    (failures seen before any edit, or on HEAD in a temporary worktree
//!    with `baseline`) to separate regressions from pre-existing failures.
//! 5. **Acceptance**: criteria from the plan that are not yet verified.
//!
//! Every command is a fixed argv profile chosen here (never model text),
//! run without a shell, and checked by the permission gate before the
//! `verify` tool runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::abort::AbortSignal;
use crate::checks::{self, Check, CheckRun, Project, ProjectKind, tail_lines};
use crate::lsp::which;
use crate::repo::graph::tests_for;
use crate::repo::{RepoIndex, Role};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FullSuite {
    /// Run when targeted tests pass and at most two projects are affected.
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VerifySettings {
    /// Before finishing a run that changed files, verify the change.
    pub gate: bool,
    /// The harness runs verification itself (`false`: it only tells the
    /// model to verify).
    pub auto: bool,
    /// Rounds of verify → repair before giving up and reporting failure.
    pub max_repair_rounds: u32,
    pub full_suite: FullSuite,
    pub lint: bool,
    /// Open acceptance criteria block completion.
    pub require_acceptance: bool,
    pub test_timeout_secs: u64,
}

impl Default for VerifySettings {
    fn default() -> Self {
        Self {
            gate: true,
            auto: true,
            max_repair_rounds: 3,
            full_suite: FullSuite::Auto,
            lint: false,
            require_acceptance: true,
            test_timeout_secs: 900,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Runner {
    Cargo,
    NodeTest,
    Jest,
    Vitest,
    Mocha,
    Npm,
    Pytest,
    Unittest,
    Go,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Targeted,
    Full,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestCmd {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    /// Workspace-relative folder to run in.
    pub dir: String,
    pub runner: Runner,
    pub scope: Scope,
    /// Test files or filters this run covers.
    pub targets: Vec<String>,
    pub timeout_secs: u64,
}

impl TestCmd {
    pub fn command_line(&self) -> String {
        let prog = Path::new(&self.program)
            .file_name()
            .map_or(self.program.clone(), |n| n.to_string_lossy().into_owned());
        let mut s = prog;
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }
}

/// What verification would run for a set of changed files.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VerifyPlan {
    pub changed: Vec<String>,
    pub checks: Vec<Check>,
    pub targeted: Vec<TestCmd>,
    pub full: Vec<TestCmd>,
    /// Changed source files no selected test covers.
    pub uncovered: Vec<String>,
}

impl VerifyPlan {
    /// Every command, for the permission gate.
    pub fn command_lines(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .checks
            .iter()
            .map(|c| {
                let p = Path::new(&c.program)
                    .file_name()
                    .map_or(c.program.clone(), |n| n.to_string_lossy().into_owned());
                std::iter::once(p)
                    .chain(c.args.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        v.extend(
            self.targeted
                .iter()
                .chain(self.full.iter())
                .map(TestCmd::command_line),
        );
        v
    }
}

fn pytest_available(py: &str) -> bool {
    static CACHE: OnceLock<std::sync::Mutex<BTreeMap<String, bool>>> = OnceLock::new();
    let m = CACHE.get_or_init(Default::default);
    if let Some(v) = m.lock().ok().and_then(|c| c.get(py).copied()) {
        return v;
    }
    let ok = std::process::Command::new(py)
        .args(["-c", "import pytest"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if let Ok(mut c) = m.lock() {
        c.insert(py.to_string(), ok);
    }
    ok
}

fn node_bin(root: &Path, dir: &str, name: &str) -> Option<String> {
    let mut d = Some(root.join(dir));
    while let Some(x) = d {
        let p = x.join("node_modules/.bin").join(name);
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
        if x == root {
            break;
        }
        d = x.parent().map(Path::to_path_buf);
    }
    None
}

fn node_runner(root: &Path, p: &Project) -> (Runner, Option<String>) {
    let pkg: serde_json::Value = std::fs::read_to_string(root.join(&p.dir).join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let test = pkg["scripts"]["test"].as_str().unwrap_or("");
    for (word, runner, bin) in [
        ("vitest", Runner::Vitest, "vitest"),
        ("jest", Runner::Jest, "jest"),
        ("mocha", Runner::Mocha, "mocha"),
    ] {
        if test.contains(word) {
            return (runner, node_bin(root, &p.dir, bin));
        }
    }
    if test.contains("node --test") || test.is_empty() {
        return (
            Runner::NodeTest,
            which("node").map(|n| n.to_string_lossy().into_owned()),
        );
    }
    (
        Runner::Npm,
        which("npm").map(|n| n.to_string_lossy().into_owned()),
    )
}

fn rel_to(dir: &str, path: &str) -> String {
    if dir.is_empty() {
        path.to_string()
    } else {
        path.strip_prefix(&format!("{dir}/"))
            .unwrap_or(path)
            .to_string()
    }
}

/// Rust module path of a source file inside its crate (`src/a/b.rs` → `a::b`).
fn rust_module(crate_dir: &str, rel: &str) -> Option<String> {
    let inner = rel_to(crate_dir, rel);
    let inner = inner.strip_prefix("src/")?.strip_suffix(".rs")?;
    if inner.starts_with("bin/") {
        return None;
    }
    let mut segs: Vec<&str> = inner.split('/').collect();
    if matches!(segs.last(), Some(&("mod" | "lib" | "main"))) {
        segs.pop();
    }
    Some(segs.join("::"))
}

fn kind_of(rel: &str) -> Option<ProjectKind> {
    use crate::repo::lang::Lang;
    Some(match Lang::from_path(rel) {
        Lang::Rust => ProjectKind::Rust,
        Lang::TypeScript | Lang::JavaScript => ProjectKind::Node,
        Lang::Python => ProjectKind::Python,
        Lang::Go => ProjectKind::Go,
        _ => return None,
    })
}

/// Selects tests and checks for changed files.
pub fn plan(
    root: &Path,
    idx: &RepoIndex,
    changed: &[String],
    s: &VerifySettings,
    lint: bool,
) -> VerifyPlan {
    let projects = checks::detect(root, 4);
    let existing: Vec<String> = changed
        .iter()
        .filter(|c| root.join(c).is_file())
        .cloned()
        .collect();
    // Diagnostics for code files.
    let code: Vec<String> = existing
        .iter()
        .filter(|c| crate::repo::lang::Lang::from_path(c).is_code())
        .cloned()
        .collect();
    let mut checks_v: Vec<Check> = Vec::new();
    for rel in &code {
        let Some(kind) = kind_of(rel) else { continue };
        let proj = checks::owner(&projects, rel, kind).cloned().or_else(|| {
            (kind == ProjectKind::Python).then(|| Project {
                kind,
                dir: String::new(),
                name: None,
                typescript: false,
                scripts: Vec::new(),
                workspace: false,
            })
        });
        if let Some(p) = proj {
            for c in checks::checks_for(root, &p, &code, lint) {
                if !checks_v
                    .iter()
                    .any(|x| x.program == c.program && x.args == c.args && x.dir == c.dir)
                {
                    checks_v.push(c);
                }
            }
        }
    }

    // Test files and inline-test modules.
    let mut test_files: BTreeSet<String> = BTreeSet::new();
    let mut inline: BTreeSet<String> = BTreeSet::new();
    let mut uncovered = Vec::new();
    for rel in &existing {
        let Some(fi) = idx.file_index(rel) else {
            continue;
        };
        let f = &idx.files[fi];
        if f.role == Role::Test {
            test_files.insert(rel.clone());
            continue;
        }
        if !f.lang.is_code() {
            continue;
        }
        let mut found = false;
        let add = |i: usize, test_files: &mut BTreeSet<String>, inline: &mut BTreeSet<String>| {
            let t = &idx.files[i];
            if t.role == Role::Test {
                test_files.insert(t.rel.clone());
            } else if t.has_tests {
                inline.insert(t.rel.clone());
            }
        };
        for (t, _) in tests_for(&idx.files, &idx.graph, fi) {
            add(t, &mut test_files, &mut inline);
            found = true;
        }
        for &dep in idx.graph.rdeps[fi].iter().take(10) {
            if idx.files[dep].role == Role::Test {
                continue;
            }
            for (t, _) in tests_for(&idx.files, &idx.graph, dep).into_iter().take(4) {
                add(t, &mut test_files, &mut inline);
                found = true;
            }
        }
        if !found {
            uncovered.push(rel.clone());
        }
    }

    let mut targeted: Vec<TestCmd> = Vec::new();
    let mut full: Vec<TestCmd> = Vec::new();
    let mut affected: Vec<Project> = Vec::new();
    let mk = |label: String,
              program: String,
              args: Vec<String>,
              dir: &str,
              runner: Runner,
              scope: Scope,
              targets: Vec<String>| TestCmd {
        label,
        program,
        args,
        dir: dir.to_string(),
        runner,
        scope,
        targets,
        timeout_secs: s.test_timeout_secs,
    };
    let offline = |p: &Project| {
        root.join(&p.dir).join("Cargo.lock").is_file() || root.join("Cargo.lock").is_file()
    };

    // Rust: per crate, one lib run with module filters and one run for integration tests.
    let mut rust_lib: BTreeMap<String, (Project, Vec<String>)> = BTreeMap::new();
    let mut rust_int: BTreeMap<String, (Project, Vec<String>)> = BTreeMap::new();
    let mut node: BTreeMap<String, (Project, Vec<String>)> = BTreeMap::new();
    let mut py: BTreeMap<String, (Project, Vec<String>)> = BTreeMap::new();
    let mut go: BTreeMap<String, (Project, BTreeSet<String>)> = BTreeMap::new();
    let all_targets: Vec<(String, bool)> = test_files
        .iter()
        .map(|t| (t.clone(), false))
        .chain(inline.iter().map(|t| (t.clone(), true)))
        .collect();
    for (t, is_inline) in &all_targets {
        match crate::repo::lang::Lang::from_path(t) {
            crate::repo::lang::Lang::Rust => {
                let Some(p) = checks::owner(&projects, t, ProjectKind::Rust)
                    .filter(|p| p.name.is_some())
                    .cloned()
                else {
                    continue;
                };
                let key = p.name.clone().unwrap_or_default();
                let inner = rel_to(&p.dir, t);
                if *is_inline || inner.starts_with("src/") {
                    if let Some(m) = rust_module(&p.dir, t) {
                        rust_lib
                            .entry(key)
                            .or_insert_with(|| (p.clone(), Vec::new()))
                            .1
                            .push(m);
                    }
                } else if let Some(rest) = inner.strip_prefix("tests/") {
                    let name = rest
                        .split('/')
                        .next()
                        .unwrap_or(rest)
                        .trim_end_matches(".rs")
                        .to_string();
                    if !rest.contains('/') || rest.ends_with("/main.rs") {
                        rust_int
                            .entry(key)
                            .or_insert_with(|| (p.clone(), Vec::new()))
                            .1
                            .push(name);
                    }
                }
            }
            crate::repo::lang::Lang::TypeScript | crate::repo::lang::Lang::JavaScript => {
                if let Some(p) = checks::owner(&projects, t, ProjectKind::Node).cloned() {
                    node.entry(p.dir.clone())
                        .or_insert_with(|| (p.clone(), Vec::new()))
                        .1
                        .push(rel_to(&p.dir, t));
                }
            }
            crate::repo::lang::Lang::Python => {
                let p = checks::owner(&projects, t, ProjectKind::Python)
                    .cloned()
                    .unwrap_or(Project {
                        kind: ProjectKind::Python,
                        dir: String::new(),
                        name: None,
                        typescript: false,
                        scripts: Vec::new(),
                        workspace: false,
                    });
                py.entry(p.dir.clone())
                    .or_insert_with(|| (p.clone(), Vec::new()))
                    .1
                    .push(rel_to(&p.dir, t));
            }
            crate::repo::lang::Lang::Go => {
                if let Some(p) = checks::owner(&projects, t, ProjectKind::Go).cloned() {
                    let d = rel_to(&p.dir, t)
                        .rsplit_once('/')
                        .map_or(".".to_string(), |(d, _)| format!("./{d}"));
                    go.entry(p.dir.clone())
                        .or_insert_with(|| (p.clone(), BTreeSet::new()))
                        .1
                        .insert(d);
                }
            }
            _ => {}
        }
    }
    for (name, (p, mut mods)) in rust_lib {
        mods.sort();
        mods.dedup();
        // A filter for the crate root (`lib.rs`) is empty: run all lib tests.
        let mut args = vec![
            "test".to_string(),
            "-p".into(),
            name.clone(),
            "--lib".into(),
            "--message-format".into(),
            "short".into(),
        ];
        if offline(&p) {
            args.push("--offline".into());
        }
        if !mods.iter().any(String::is_empty) {
            args.push("--".into());
            args.extend(mods.iter().cloned());
        }
        targeted.push(mk(
            format!("cargo test {name} (lib)"),
            "cargo".into(),
            args,
            &p.dir,
            Runner::Cargo,
            Scope::Targeted,
            mods,
        ));
        if !affected.contains(&p) {
            affected.push(p);
        }
    }
    for (name, (p, mut tests)) in rust_int {
        tests.sort();
        tests.dedup();
        let mut args = vec![
            "test".to_string(),
            "-p".into(),
            name.clone(),
            "--message-format".into(),
            "short".into(),
        ];
        if offline(&p) {
            args.push("--offline".into());
        }
        for t in &tests {
            args.extend(["--test".into(), t.clone()]);
        }
        targeted.push(mk(
            format!("cargo test {name} (integration)"),
            "cargo".into(),
            args,
            &p.dir,
            Runner::Cargo,
            Scope::Targeted,
            tests,
        ));
        if !affected.contains(&p) {
            affected.push(p);
        }
    }
    for (_, (p, mut files)) in node {
        files.sort();
        files.dedup();
        let (runner, bin) = node_runner(root, &p);
        let Some(bin) = bin else { continue };
        let args: Vec<String> = match runner {
            Runner::NodeTest => ["--test".to_string(), "--test-reporter=tap".into()]
                .into_iter()
                .chain(files.iter().cloned())
                .collect(),
            Runner::Vitest => ["run".to_string()]
                .into_iter()
                .chain(files.iter().cloned())
                .collect(),
            Runner::Jest | Runner::Mocha => files.clone(),
            _ => vec!["test".into()],
        };
        targeted.push(mk(
            format!("{runner:?} {}", if p.dir.is_empty() { "." } else { &p.dir }).to_lowercase(),
            bin,
            args,
            &p.dir,
            runner,
            Scope::Targeted,
            files,
        ));
        if !affected.contains(&p) {
            affected.push(p);
        }
    }
    let python = which("python3")
        .or_else(|| which("python"))
        .map(|p| p.to_string_lossy().into_owned());
    for (_, (p, mut files)) in py {
        let Some(py_bin) = python.clone() else {
            continue;
        };
        files.sort();
        files.dedup();
        let (runner, args) = if pytest_available(&py_bin) {
            (
                Runner::Pytest,
                ["-m", "pytest", "-q", "-rfE", "-p", "no:cacheprovider"]
                    .iter()
                    .map(|s| s.to_string())
                    .chain(files.iter().cloned())
                    .collect(),
            )
        } else {
            let mods: Vec<String> = files
                .iter()
                .map(|f| f.trim_end_matches(".py").replace('/', "."))
                .collect();
            (
                Runner::Unittest,
                ["-m".to_string(), "unittest".into(), "-v".into()]
                    .into_iter()
                    .chain(mods)
                    .collect(),
            )
        };
        targeted.push(mk(
            format!(
                "python tests {}",
                if p.dir.is_empty() { "." } else { &p.dir }
            ),
            py_bin,
            args,
            &p.dir,
            runner,
            Scope::Targeted,
            files,
        ));
        if !affected.contains(&p) {
            affected.push(p);
        }
    }
    for (_, (p, dirs)) in go {
        if which("go").is_none() {
            continue;
        }
        let dirs: Vec<String> = dirs.into_iter().collect();
        let args: Vec<String> = ["test".to_string()]
            .into_iter()
            .chain(dirs.iter().cloned())
            .collect();
        targeted.push(mk(
            "go test".into(),
            "go".into(),
            args,
            &p.dir,
            Runner::Go,
            Scope::Targeted,
            dirs,
        ));
        if !affected.contains(&p) {
            affected.push(p);
        }
    }
    // Projects that own changed files but have no targeted tests still get a full run.
    for rel in &code {
        let Some(kind) = kind_of(rel) else { continue };
        if let Some(p) = checks::owner(&projects, rel, kind)
            && !affected.contains(p)
        {
            affected.push(p.clone());
        }
    }
    let run_full = match s.full_suite {
        FullSuite::Never => false,
        FullSuite::Always => true,
        FullSuite::Auto => affected.len() <= 2,
    };
    if run_full {
        for p in &affected {
            let cmd = match p.kind {
                ProjectKind::Rust => p.name.as_ref().map(|n| {
                    let mut args = vec![
                        "test".to_string(),
                        "-p".into(),
                        n.clone(),
                        "--message-format".into(),
                        "short".into(),
                    ];
                    if offline(p) {
                        args.push("--offline".into());
                    }
                    mk(
                        format!("cargo test {n} (all)"),
                        "cargo".into(),
                        args,
                        &p.dir,
                        Runner::Cargo,
                        Scope::Full,
                        Vec::new(),
                    )
                }),
                ProjectKind::Node => p.scripts.iter().any(|x| x == "test").then(|| {
                    mk(
                        format!("npm test {}", if p.dir.is_empty() { "." } else { &p.dir }),
                        which("npm").map_or("npm".into(), |x| x.to_string_lossy().into_owned()),
                        vec!["test".into()],
                        &p.dir,
                        Runner::Npm,
                        Scope::Full,
                        Vec::new(),
                    )
                }),
                ProjectKind::Python => python.clone().filter(|b| pytest_available(b)).map(|b| {
                    mk(
                        "pytest (all)".into(),
                        b,
                        ["-m", "pytest", "-q", "-rfE", "-p", "no:cacheprovider"]
                            .iter()
                            .map(|s| s.to_string())
                            .collect(),
                        &p.dir,
                        Runner::Pytest,
                        Scope::Full,
                        Vec::new(),
                    )
                }),
                ProjectKind::Go => which("go").map(|_| {
                    mk(
                        "go test ./...".into(),
                        "go".into(),
                        vec!["test".into(), "./...".into()],
                        &p.dir,
                        Runner::Go,
                        Scope::Full,
                        Vec::new(),
                    )
                }),
            };
            if let Some(c) = cmd {
                full.push(c);
            }
        }
    }
    // For Rust, a test build already compiles everything `cargo check` would.
    if targeted
        .iter()
        .chain(full.iter())
        .any(|t| t.runner == Runner::Cargo)
    {
        checks_v
            .retain(|c| !(c.program == "cargo" && c.args.first().is_some_and(|a| a == "check")));
    }
    VerifyPlan {
        changed: changed.to_vec(),
        checks: checks_v,
        targeted,
        full,
        uncovered,
    }
}

/// Result of one test command.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TestResult {
    pub cmd: TestCmd,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// Names of failing tests.
    pub failures: Vec<String>,
    /// The tests did not build or start.
    pub build_failed: bool,
    pub summary: String,
    /// Relevant lines of the failure output.
    pub excerpt: String,
    pub duration_ms: u128,
    /// Compile errors in `file:line` form, when the test build failed.
    pub compile_errors: Vec<crate::lsp::Diagnostic>,
}

fn res() -> &'static [(Runner, Regex)] {
    static R: OnceLock<Vec<(Runner, Regex)>> = OnceLock::new();
    R.get_or_init(|| {
        let r = |s: &str| Regex::new(s).expect("test failure pattern");
        vec![
            (Runner::Cargo, r(r"^test (\S+) \.\.\. FAILED")),
            (Runner::NodeTest, r(r"^\s*not ok \d+ - (.+?)(?:\s+#.*)?$")),
            (Runner::Jest, r(r"^\s*[✕×]\s+(.+?)(?:\s+\(\d+ ?m?s\))?$")),
            (Runner::Vitest, r(r"^\s*(?:FAIL|×|✗)\s+(.+?)$")),
            (Runner::Mocha, r(r"^\s*\d+\)\s+(.+)$")),
            (Runner::Pytest, r(r"^(?:FAILED|ERROR)\s+(\S+)")),
            (Runner::Unittest, r(r"^(?:FAIL|ERROR): (\S+ \([^)]+\))")),
            (Runner::Go, r(r"^\s*--- FAIL: (\S+)")),
        ]
    })
}

/// Failing test names from a runner's output.
pub fn parse_failures(runner: Runner, text: &str) -> Vec<String> {
    let runners: Vec<Runner> = if runner == Runner::Npm {
        // `npm test` may run any of them.
        res().iter().map(|r| r.0).collect()
    } else {
        vec![runner]
    };
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        for (r, re) in res() {
            if !runners.contains(r) {
                continue;
            }
            if let Some(c) = re.captures(line) {
                let name = c[1].trim().to_string();
                if !name.is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
        }
    }
    out.truncate(50);
    out
}

/// Lines around the first assertion or panic, plus the runner's summary.
fn excerpt(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let markers = [
        "panicked at",
        "assertion",
        "AssertionError",
        "Error:",
        "expected",
        "Expected",
        "left:",
        "not ok",
        "FAIL",
        "Traceback",
        "error[",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut used = std::collections::HashSet::new();
    for (i, l) in lines.iter().enumerate() {
        if markers.iter().any(|m| l.contains(m)) {
            for (k, x) in lines.iter().enumerate().skip(i.saturating_sub(1)).take(8) {
                if used.insert(k) && !x.trim().is_empty() {
                    out.push(x.chars().take(300).collect());
                }
            }
            if out.len() >= 30 {
                break;
            }
        }
    }
    if out.is_empty() {
        return tail_lines(text, 20);
    }
    out.join("\n")
}

fn summary_line(runner: Runner, text: &str) -> String {
    let s = crate::state::test_summary(text);
    if runner == Runner::NodeTest {
        // TAP: "# pass 3", "# fail 1"
        let pick = |k: &str| {
            text.lines().find_map(|l| {
                l.trim()
                    .strip_prefix(&format!("# {k} "))
                    .map(|n| n.trim().to_string())
            })
        };
        if let (Some(p), Some(f)) = (pick("pass"), pick("fail")) {
            return format!("{p} passed, {f} failed");
        }
    }
    s
}

pub async fn run_test(
    root: &Path,
    t: &TestCmd,
    secret_env: &[String],
    abort: &AbortSignal,
) -> TestResult {
    let r = checks::run_argv(
        root,
        &t.program,
        &t.args,
        &t.dir,
        t.timeout_secs,
        secret_env,
        abort,
    )
    .await;
    if let Some(e) = r.spawn_error {
        return TestResult {
            cmd: t.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            failures: Vec::new(),
            build_failed: true,
            summary: e.clone(),
            excerpt: e,
            duration_ms: 0,
            compile_errors: Vec::new(),
        };
    }
    let failures = parse_failures(t.runner, &r.text);
    let compile_errors: Vec<crate::lsp::Diagnostic> = if t.runner == Runner::Cargo {
        checks::parse(checks::Parser::Colon, &r.text, &t.dir)
            .into_iter()
            .filter(|d| d.severity == "error")
            .collect()
    } else {
        Vec::new()
    };
    let passed = r.exit_code == Some(0) && !r.timed_out && !r.aborted;
    let build_failed = !passed && failures.is_empty();
    TestResult {
        cmd: t.clone(),
        passed,
        exit_code: r.exit_code,
        timed_out: r.timed_out,
        summary: if r.timed_out {
            format!("timed out after {} s", t.timeout_secs)
        } else if r.aborted {
            "aborted".into()
        } else {
            summary_line(t.runner, &r.text)
        },
        excerpt: if passed {
            String::new()
        } else {
            excerpt(&r.text)
        },
        failures,
        build_failed,
        duration_ms: r.duration_ms,
        compile_errors,
    }
}

/// A problem found in the changed files themselves.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub path: String,
    pub line: Option<usize>,
    pub severity: &'static str,
    pub message: String,
}

/// Checks the changed files: conflict markers, JSON syntax, line endings,
/// and rewrites much larger than the rest of the change.
pub fn validate_patch(
    root: &Path,
    changed: &[String],
    numstat: &BTreeMap<String, (usize, usize)>,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for rel in changed {
        let p = root.join(rel);
        let Ok(bytes) = std::fs::read(&p) else {
            continue;
        };
        if bytes.len() > 5 * 1024 * 1024 || bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut open: Option<usize> = None;
        for (i, l) in text.lines().enumerate() {
            if l.starts_with("<<<<<<< ") || l == "<<<<<<<" {
                open = Some(i + 1);
            } else if (l.starts_with(">>>>>>> ") || l == ">>>>>>>")
                && let Some(start) = open.take()
            {
                out.push(Finding {
                    path: rel.clone(),
                    line: Some(start),
                    severity: "error",
                    message: format!("merge conflict markers (lines {start}-{})", i + 1),
                });
            }
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let jsonc = name.starts_with("tsconfig")
            || name.starts_with("jsconfig")
            || rel.contains(".vscode/")
            || name.ends_with(".jsonc");
        if name.ends_with(".json")
            && !jsonc
            && let Err(e) = serde_json::from_str::<serde_json::Value>(&text)
        {
            out.push(Finding {
                path: rel.clone(),
                line: Some(e.line()),
                severity: "error",
                message: format!("invalid JSON: {e}"),
            });
        }
        let crlf = text.matches("\r\n").count();
        let lf = text.matches('\n').count() - crlf;
        if crlf > 0 && lf > 0 {
            out.push(Finding {
                path: rel.clone(),
                line: None,
                severity: "warning",
                message: format!(
                    "mixed line endings ({crlf} CRLF, {lf} LF); keep the file's original style"
                ),
            });
        }
        if let Some((added, removed)) = numstat.get(rel) {
            let total = text.lines().count().max(1);
            if *removed > 60 && *removed * 10 > total * 7 && *added > 60 {
                out.push(Finding {
                    path: rel.clone(),
                    line: None,
                    severity: "warning",
                    message: format!("large rewrite: {removed} of the file's lines were replaced; make sure that was needed and nothing unrelated changed"),
                });
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Fail,
    /// Nothing could be checked (no project, compiler or tests found).
    Unverifiable,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Unverifiable => "UNVERIFIABLE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub verdict: Verdict,
    pub changed: Vec<String>,
    pub findings: Vec<Finding>,
    pub checks: Vec<CheckRun>,
    pub tests: Vec<TestResult>,
    /// Failing tests that passed before (or are not in the baseline).
    pub regressions: Vec<String>,
    /// Failing tests that already failed before the change.
    pub preexisting: Vec<String>,
    pub uncovered: Vec<String>,
    pub acceptance_open: Vec<String>,
    /// Stages skipped, with the reason.
    pub skipped: Vec<String>,
    pub duration_ms: u128,
}

impl Report {
    /// Failure tests that are not known to fail before the change.
    pub fn failing_tests(&self) -> Vec<String> {
        self.tests
            .iter()
            .flat_map(|t| t.failures.iter().cloned())
            .collect()
    }

    pub fn render(&self) -> String {
        let mut s = format!("Verification: {}", self.verdict.as_str());
        let n_checks = self.checks.len();
        let n_tests = self.tests.len();
        s.push_str(&format!(
            " ({} changed file(s), {n_checks} check(s), {n_tests} test run(s), {:.1}s)",
            self.changed.len(),
            self.duration_ms as f64 / 1000.0
        ));
        for f in &self.findings {
            let line = f.line.map(|l| format!(":{l}")).unwrap_or_default();
            s.push_str(&format!(
                "\n[patch] {}{line} {}: {}",
                f.path, f.severity, f.message
            ));
        }
        for c in &self.checks {
            let errors: Vec<&crate::lsp::Diagnostic> = c
                .diagnostics
                .iter()
                .filter(|d| d.severity == "error")
                .collect();
            let state = if c.passed() { "PASS" } else { "FAIL" };
            s.push_str(&format!(
                "\n[diagnostics] {} `{}`: {state}",
                c.check.label,
                c.check.command_line()
            ));
            for d in errors.iter().take(15) {
                let code = d
                    .code
                    .as_ref()
                    .map(|c| format!("[{c}] "))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "\n  {}:{}:{} {code}{}",
                    d.path, d.line, d.column, d.message
                ));
            }
            if errors.len() > 15 {
                s.push_str(&format!("\n  … {} more errors", errors.len() - 15));
            }
            if !c.passed() && errors.is_empty() && !c.tail.is_empty() {
                s.push_str(&format!(
                    "\n  {}",
                    c.tail.lines().take(10).collect::<Vec<_>>().join("\n  ")
                ));
            }
        }
        for t in &self.tests {
            let state = if t.passed {
                "PASS"
            } else if t.build_failed {
                "BUILD FAILED"
            } else {
                "FAIL"
            };
            s.push_str(&format!(
                "\n[{} tests] `{}`: {state} — {}",
                if t.cmd.scope == Scope::Targeted {
                    "targeted"
                } else {
                    "full"
                },
                t.cmd.command_line(),
                t.summary
            ));
            for d in t.compile_errors.iter().take(10) {
                let code = d
                    .code
                    .as_ref()
                    .map(|c| format!("[{c}] "))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "\n  {}:{}:{} {code}{}",
                    d.path, d.line, d.column, d.message
                ));
            }
            if !t.failures.is_empty() {
                s.push_str(&format!(
                    "\n  failing: {}",
                    t.failures
                        .iter()
                        .take(12)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if !t.passed && !t.excerpt.is_empty() && t.compile_errors.is_empty() {
                s.push_str("\n  ");
                s.push_str(&t.excerpt.lines().take(25).collect::<Vec<_>>().join("\n  "));
            }
        }
        if !self.regressions.is_empty() {
            s.push_str(&format!(
                "\nRegressions (passed before, fail now): {}",
                self.regressions.join(", ")
            ));
        }
        if !self.preexisting.is_empty() {
            s.push_str(&format!(
                "\nAlready failing before the change (not caused by it): {}",
                self.preexisting.join(", ")
            ));
        }
        if !self.uncovered.is_empty() {
            s.push_str(&format!(
                "\nNo test covers: {}. Add or extend a test that exercises the change.",
                self.uncovered.join(", ")
            ));
        }
        if !self.acceptance_open.is_empty() {
            s.push_str("\nAcceptance criteria not verified yet:");
            for (i, c) in self.acceptance_open.iter().enumerate() {
                s.push_str(&format!("\n  {}. {c}", i + 1));
            }
            s.push_str("\n  Check each one and record it with plan {criterion: {index, status, evidence}}.");
        }
        for k in &self.skipped {
            s.push_str(&format!("\nSkipped: {k}"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_failures_for_each_runner() {
        let cargo = "running 3 tests\ntest a::ok ... ok\ntest tools::web::tests::refuses ... FAILED\n\nfailures:\n\n---- tools::web::tests::refuses stdout ----\nthread 'x' panicked at src/tools/web.rs:10:5:\nassertion failed: x\n\ntest result: FAILED. 2 passed; 1 failed\n";
        assert_eq!(
            parse_failures(Runner::Cargo, cargo),
            ["tools::web::tests::refuses"]
        );
        let tap = "TAP version 13\nok 1 - adds\nnot ok 2 - refunds in cents # time=2ms\n# pass 1\n# fail 1\n";
        assert_eq!(parse_failures(Runner::NodeTest, tap), ["refunds in cents"]);
        assert_eq!(summary_line(Runner::NodeTest, tap), "1 passed, 1 failed");
        let py = "..F\n=== short test summary info ===\nFAILED tests/test_pricing.py::test_total_applies_coupon - assert 20.0 == 18.0\n1 failed, 2 passed in 0.02s\n";
        assert_eq!(
            parse_failures(Runner::Pytest, py),
            ["tests/test_pricing.py::test_total_applies_coupon"]
        );
        let go = "--- FAIL: TestValid (0.00s)\nFAIL\n";
        assert_eq!(parse_failures(Runner::Go, go), ["TestValid"]);
        let ut = "FAIL: test_total (tests.test_pricing.T)\n";
        assert_eq!(
            parse_failures(Runner::Unittest, ut),
            ["test_total (tests.test_pricing.T)"]
        );
        assert!(excerpt(cargo).contains("panicked at src/tools/web.rs:10:5"));
        assert_eq!(
            rust_module("crates/x", "crates/x/src/tools/web.rs").as_deref(),
            Some("tools::web")
        );
        assert_eq!(rust_module("", "src/lib.rs").as_deref(), Some(""));
        assert_eq!(rust_module("", "src/bin/x.rs"), None);
    }

    #[test]
    fn patch_validation_findings() {
        let root =
            std::env::temp_dir().join(format!("ohmyfave-pv-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("a.rs"),
            "fn a() {}\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> other\n",
        )
        .unwrap();
        std::fs::write(root.join("p.json"), "{\"a\": 1,}").unwrap();
        std::fs::write(root.join("tsconfig.json"), "{ // comment\n}").unwrap();
        std::fs::write(root.join("m.txt"), "a\r\nb\nc\r\n").unwrap();
        let big: String = (0..100).map(|i| format!("line {i}\n")).collect();
        std::fs::write(root.join("big.rs"), &big).unwrap();
        let mut ns = BTreeMap::new();
        ns.insert("big.rs".to_string(), (95usize, 90usize));
        let f = validate_patch(
            &root,
            &[
                "a.rs".into(),
                "p.json".into(),
                "tsconfig.json".into(),
                "m.txt".into(),
                "big.rs".into(),
                "gone.rs".into(),
            ],
            &ns,
        );
        let got: Vec<(&str, &str, &str)> = f
            .iter()
            .map(|x| {
                (
                    x.path.as_str(),
                    x.severity,
                    x.message.split(':').next().unwrap_or(""),
                )
            })
            .collect();
        assert!(
            got.contains(&("a.rs", "error", "merge conflict markers (lines 2-6)")),
            "{got:?}"
        );
        assert!(
            got.iter().any(|g| g.0 == "p.json" && g.1 == "error"),
            "{got:?}"
        );
        assert!(!got.iter().any(|g| g.0 == "tsconfig.json"), "{got:?}");
        assert!(
            got.iter().any(|g| g.0 == "m.txt" && g.1 == "warning"),
            "{got:?}"
        );
        assert!(
            got.iter()
                .any(|g| g.0 == "big.rs" && g.2 == "large rewrite"),
            "{got:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn plans_targeted_and_full_runs_from_the_index() {
        let root =
            std::env::temp_dir().join(format!("ohmyfave-vp-{}", uuid::Uuid::new_v4().simple()));
        let w = |p: &str, t: &str| {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        w("src/lib.rs", "pub mod auth;\npub mod util;\n");
        w(
            "src/auth.rs",
            "pub fn check() -> bool { true }\n#[cfg(test)]\nmod tests { #[test] fn t() {} }\n",
        );
        w("src/util.rs", "pub fn u() { crate::auth::check(); }\n");
        w(
            "tests/auth_flow.rs",
            "use demo::auth::check;\n#[test] fn flow() { assert!(check()); }\n",
        );
        w(
            "web/package.json",
            "{\"name\":\"web\",\"scripts\":{\"test\":\"node --test\"}}",
        );
        w("web/src/pay.mjs", "export const pay = () => 1;\n");
        w(
            "web/test/pay.test.mjs",
            "import { pay } from '../src/pay.mjs';\n",
        );
        let root = std::fs::canonicalize(&root).unwrap();
        let idx = RepoIndex::build(&root, None, &Default::default());
        let p = plan(
            &root,
            &idx,
            &[
                "src/auth.rs".into(),
                "web/src/pay.mjs".into(),
                "README.md".into(),
            ],
            &VerifySettings::default(),
            false,
        );
        let lines = p.command_lines();
        assert!(
            lines
                .iter()
                .any(|l| l == "cargo test -p demo --lib --message-format short -- auth"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "cargo test -p demo --message-format short --test auth_flow"),
            "{lines:?}"
        );
        if which("node").is_some() {
            assert!(
                lines
                    .iter()
                    .any(|l| l == "node --test --test-reporter=tap test/pay.test.mjs"),
                "{lines:?}"
            );
        }
        assert!(
            lines
                .iter()
                .any(|l| l == "cargo test -p demo --message-format short"),
            "full suite: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.starts_with("cargo check")),
            "cargo test builds already: {lines:?}"
        );
        assert!(p.uncovered.is_empty(), "{:?}", p.uncovered);
        let p2 = plan(
            &root,
            &idx,
            &["src/util.rs".into()],
            &VerifySettings {
                full_suite: FullSuite::Never,
                ..Default::default()
            },
            false,
        );
        assert!(p2.full.is_empty());
        assert!(
            p2.targeted
                .iter()
                .any(|t| t.targets.contains(&"util".to_string())
                    || t.targets.contains(&"auth".to_string()))
                || p2.uncovered == ["src/util.rs"],
            "{p2:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
