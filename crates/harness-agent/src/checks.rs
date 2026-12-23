//! Compiler, type checker and linter diagnostics without a language server.
//!
//! The project kind is detected from manifest files (`Cargo.toml`,
//! `package.json`/`tsconfig.json`, `pyproject.toml`/`setup.py`, `go.mod`),
//! then a fixed check command runs from argv (never through a shell):
//! `cargo check --message-format short`, `tsc --noEmit`, `python -m
//! py_compile`, `go vet`, plus optional linters that are installed
//! (`cargo clippy`, `eslint`, `ruff`). Output is parsed into
//! file/line/column/severity/message records.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;

use crate::abort::AbortSignal;
use crate::lsp::{Diagnostic, which};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectKind {
    Rust,
    Node,
    Python,
    Go,
}

impl ProjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Node => "node",
            Self::Python => "python",
            Self::Go => "go",
        }
    }
}

/// A project found in the workspace.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Project {
    pub kind: ProjectKind,
    /// Folder of the manifest, relative to the workspace ("" for the root).
    pub dir: String,
    /// Package name (Cargo package, npm name), when known.
    pub name: Option<String>,
    /// TypeScript is configured (`tsconfig.json`).
    pub typescript: bool,
    /// npm scripts available (`test`, `lint`, `typecheck`, `build`).
    pub scripts: Vec<String>,
    /// Cargo workspace root (has `[workspace]`).
    pub workspace: bool,
}

/// Manifests up to `depth` folders below `root`, nearest first.
pub fn detect(root: &Path, depth: usize) -> Vec<Project> {
    let mut out = Vec::new();
    crate::walk::walk(
        root,
        &crate::walk::WalkOptions {
            max_depth: Some(depth),
            ..Default::default()
        },
        |e| {
            if e.is_dir
                || e.rel.split('/').any(|s| {
                    matches!(
                        s,
                        "node_modules" | "target" | "dist" | "vendor" | "fixtures"
                    )
                })
            {
                return true;
            }
            let name = e.rel.rsplit('/').next().unwrap_or(&e.rel);
            let dir = e
                .rel
                .rsplit_once('/')
                .map_or(String::new(), |(d, _)| d.to_string());
            let text = || std::fs::read_to_string(&e.abs).unwrap_or_default();
            match name {
                "Cargo.toml" => {
                    let t = text();
                    out.push(Project {
                        kind: ProjectKind::Rust,
                        name: cargo_name(&t),
                        workspace: t.lines().any(|l| l.trim() == "[workspace]"),
                        dir,
                        typescript: false,
                        scripts: Vec::new(),
                    });
                }
                "package.json" => {
                    let v: serde_json::Value = serde_json::from_str(&text()).unwrap_or_default();
                    let scripts = v["scripts"]
                        .as_object()
                        .map(|o| o.keys().cloned().collect())
                        .unwrap_or_default();
                    out.push(Project {
                        kind: ProjectKind::Node,
                        name: v["name"].as_str().map(String::from),
                        typescript: e.abs.with_file_name("tsconfig.json").is_file(),
                        dir,
                        scripts,
                        workspace: false,
                    });
                }
                "pyproject.toml" | "setup.py" | "setup.cfg" | "requirements.txt" => {
                    if !out
                        .iter()
                        .any(|p: &Project| p.kind == ProjectKind::Python && p.dir == dir)
                    {
                        out.push(Project {
                            kind: ProjectKind::Python,
                            name: None,
                            dir,
                            typescript: false,
                            scripts: Vec::new(),
                            workspace: false,
                        });
                    }
                }
                "go.mod" => out.push(Project {
                    kind: ProjectKind::Go,
                    name: text()
                        .lines()
                        .find_map(|l| l.strip_prefix("module "))
                        .map(|m| m.trim().to_string()),
                    dir,
                    typescript: false,
                    scripts: Vec::new(),
                    workspace: false,
                }),
                _ => {}
            }
            true
        },
    );
    out.sort_by(|a, b| {
        a.dir
            .matches('/')
            .count()
            .cmp(&b.dir.matches('/').count())
            .then(a.dir.cmp(&b.dir))
    });
    out
}

fn cargo_name(t: &str) -> Option<String> {
    let mut in_pkg = false;
    for l in t.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_pkg = l == "[package]";
        } else if in_pkg
            && let Some(v) = l.strip_prefix("name")
            && let Some(v) = v.trim_start().strip_prefix('=')
        {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// The innermost project of `kind` that contains `rel` (a workspace path).
pub fn owner<'a>(projects: &'a [Project], rel: &str, kind: ProjectKind) -> Option<&'a Project> {
    projects
        .iter()
        .filter(|p| {
            p.kind == kind
                && (p.dir.is_empty() || rel == p.dir || rel.starts_with(&format!("{}/", p.dir)))
        })
        .max_by_key(|p| p.dir.len())
}

/// A check command: program and arguments, run in `dir`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Check {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    /// Workspace-relative folder to run in.
    pub dir: String,
    pub parser: Parser,
    pub timeout_secs: u64,
}

impl Check {
    pub fn command_line(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push_str(&format!("'{a}'"));
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Parser {
    /// `path:line:col: severity: message` (cargo --message-format short, go vet, ruff, eslint unix).
    Colon,
    /// `path(line,col): error TS1234: message` (tsc).
    Tsc,
    /// Python tracebacks (`File "x", line N` then `SyntaxError: …`).
    Python,
}

fn local_bin(root: &Path, dir: &str, name: &str) -> Option<PathBuf> {
    let mut d = Some(root.join(dir));
    while let Some(x) = d {
        let p = x.join("node_modules/.bin").join(name);
        if p.is_file() {
            return Some(p);
        }
        if x == root {
            break;
        }
        d = x.parent().map(Path::to_path_buf);
    }
    None
}

/// Type checks for a project. `files` restricts Python checks to the
/// given workspace paths (the others check the whole project).
pub fn checks_for(root: &Path, p: &Project, files: &[String], lint: bool) -> Vec<Check> {
    let mut out = Vec::new();
    let mk = |label: &str, program: String, args: Vec<String>, parser: Parser, t: u64| Check {
        label: label.into(),
        program,
        args,
        dir: p.dir.clone(),
        parser,
        timeout_secs: t,
    };
    match p.kind {
        ProjectKind::Rust => {
            let mut args: Vec<String> = ["check", "--message-format", "short", "--all-targets"]
                .map(String::from)
                .to_vec();
            if !p.workspace
                && let Some(n) = &p.name
            {
                args.extend(["-p".into(), n.clone()]);
            } else if p.workspace {
                args.push("--workspace".into());
            }
            if root.join(&p.dir).join("Cargo.lock").is_file() || root.join("Cargo.lock").is_file() {
                args.push("--offline".into());
            }
            out.push(mk(
                "cargo check",
                "cargo".into(),
                args.clone(),
                Parser::Colon,
                900,
            ));
            if lint {
                let mut c = args;
                c[0] = "clippy".into();
                out.push(mk("cargo clippy", "cargo".into(), c, Parser::Colon, 900));
            }
        }
        ProjectKind::Node => {
            if p.typescript {
                let tsc = local_bin(root, &p.dir, "tsc").or_else(|| which("tsc"));
                if let Some(t) = tsc {
                    out.push(mk(
                        "tsc",
                        t.to_string_lossy().into_owned(),
                        vec!["--noEmit".into(), "--pretty".into(), "false".into()],
                        Parser::Tsc,
                        300,
                    ));
                }
            }
            if lint && let Some(e) = local_bin(root, &p.dir, "eslint") {
                let mut args = vec!["--format".to_string(), "unix".to_string()];
                args.extend(files.iter().filter_map(|f| {
                    f.strip_prefix(&format!("{}/", p.dir))
                        .or(Some(f.as_str()))
                        .filter(|_| p.dir.is_empty() || f.starts_with(&p.dir))
                        .map(String::from)
                }));
                if args.len() == 2 {
                    args.push(".".into());
                }
                out.push(mk(
                    "eslint",
                    e.to_string_lossy().into_owned(),
                    args,
                    Parser::Colon,
                    300,
                ));
            }
        }
        ProjectKind::Python => {
            let py = which("python3").or_else(|| which("python"));
            let targets: Vec<String> = files
                .iter()
                .filter(|f| f.ends_with(".py"))
                .filter_map(|f| {
                    if p.dir.is_empty() {
                        Some(f.clone())
                    } else {
                        f.strip_prefix(&format!("{}/", p.dir)).map(String::from)
                    }
                })
                .collect();
            if let Some(py) = py
                && !targets.is_empty()
            {
                let mut args = vec!["-m".to_string(), "py_compile".to_string()];
                args.extend(targets.iter().cloned());
                out.push(mk(
                    "py_compile",
                    py.to_string_lossy().into_owned(),
                    args,
                    Parser::Python,
                    120,
                ));
            }
            if lint && let Some(r) = which("ruff") {
                let mut args = vec![
                    "check".to_string(),
                    "--output-format".to_string(),
                    "concise".to_string(),
                ];
                args.extend(if targets.is_empty() {
                    vec![".".to_string()]
                } else {
                    targets
                });
                out.push(mk(
                    "ruff",
                    r.to_string_lossy().into_owned(),
                    args,
                    Parser::Colon,
                    120,
                ));
            }
        }
        ProjectKind::Go => {
            if which("go").is_some() {
                out.push(mk(
                    "go vet",
                    "go".into(),
                    vec!["vet".into(), "./...".into()],
                    Parser::Colon,
                    600,
                ));
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CheckRun {
    pub check: Check,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub diagnostics: Vec<Diagnostic>,
    /// Last lines of output when the run failed without parseable diagnostics.
    pub tail: String,
}

impl CheckRun {
    pub fn passed(&self) -> bool {
        !self.timed_out
            && self.exit_code == Some(0)
            && !self.diagnostics.iter().any(|d| d.severity == "error")
    }
}

/// Output of one argv run.
#[derive(Debug, Clone, PartialEq)]
pub struct RawRun {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub aborted: bool,
    /// stdout then stderr.
    pub text: String,
    pub duration_ms: u128,
    /// Set when the program could not be started.
    pub spawn_error: Option<String>,
}

/// Runs `program args` in `root/dir` without a shell: stdin closed, colors
/// off, secrets removed, own process group, killed on timeout or abort.
pub async fn run_argv(
    root: &Path,
    program: &str,
    args: &[String],
    dir: &str,
    timeout_secs: u64,
    secret_env: &[String],
    abort: &AbortSignal,
) -> RawRun {
    let started = Instant::now();
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(root.join(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("NO_COLOR", "1")
        .env("CARGO_TERM_COLOR", "never")
        .env("FORCE_COLOR", "0")
        .env("CI", "1")
        .kill_on_drop(true);
    for n in secret_env {
        cmd.env_remove(n);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RawRun {
                exit_code: None,
                timed_out: false,
                aborted: false,
                text: String::new(),
                duration_ms: 0,
                spawn_error: Some(format!("cannot start {program}: {e}")),
            };
        }
    };
    let pid = child.id();
    let fut = child.wait_with_output();
    let (output, timed_out) = tokio::select! {
        r = tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), fut) => match r {
            Ok(o) => (o.ok(), false),
            Err(_) => (None, true),
        },
        () = abort.cancelled() => (None, false),
    };
    if output.is_none()
        && let Some(pid) = pid
    {
        crate::tools::bash::kill_group(pid);
    }
    let (text, exit_code) = match &output {
        Some(o) => (
            format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
            o.status.code(),
        ),
        None => (String::new(), None),
    };
    RawRun {
        exit_code,
        timed_out,
        aborted: abort.is_aborted(),
        text,
        duration_ms: started.elapsed().as_millis(),
        spawn_error: None,
    }
}

/// Last non-empty lines of a text.
pub fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Runs a check from argv in `root/check.dir`, killing it on timeout or abort.
pub async fn run_check(
    root: &Path,
    c: &Check,
    secret_env: &[String],
    abort: &AbortSignal,
) -> CheckRun {
    let r = run_argv(
        root,
        &c.program,
        &c.args,
        &c.dir,
        c.timeout_secs,
        secret_env,
        abort,
    )
    .await;
    if let Some(e) = r.spawn_error {
        return CheckRun {
            check: c.clone(),
            exit_code: None,
            timed_out: false,
            duration_ms: 0,
            diagnostics: Vec::new(),
            tail: e,
        };
    }
    let diagnostics = parse(c.parser, &r.text, &c.dir);
    let tail = if r.timed_out {
        format!("timed out after {} s", c.timeout_secs)
    } else if r.aborted {
        "aborted".into()
    } else if diagnostics.is_empty() && r.exit_code != Some(0) {
        tail_lines(&r.text, 15)
    } else {
        String::new()
    };
    CheckRun {
        check: c.clone(),
        exit_code: r.exit_code,
        timed_out: r.timed_out,
        duration_ms: r.duration_ms,
        diagnostics,
        tail,
    }
}

fn join_dir(dir: &str, path: &str) -> String {
    let p = path.trim().trim_start_matches("./");
    if dir.is_empty() || Path::new(p).is_absolute() {
        p.replace('\\', "/")
    } else {
        format!("{dir}/{p}").replace('\\', "/")
    }
}

/// Parses tool output into diagnostics with workspace-relative paths.
pub fn parse(parser: Parser, text: &str, dir: &str) -> Vec<Diagnostic> {
    static COLON: OnceLock<Regex> = OnceLock::new();
    static TSC: OnceLock<Regex> = OnceLock::new();
    static PYFILE: OnceLock<Regex> = OnceLock::new();
    let mut out: Vec<Diagnostic> = Vec::new();
    match parser {
        Parser::Colon => {
            let re = COLON.get_or_init(|| {
                Regex::new(r"^(?:vet: )?([^\s:][^:]*?):(\d+):(?:(\d+):)?\s*(?:(error|warning|note|help|info)(?:\[([^\]]+)\])?:\s*)?(.+)$").expect("colon pattern")
            });
            for line in text.lines() {
                let Some(c) = re.captures(line.trim_end()) else {
                    continue;
                };
                let path = c.get(1).map_or("", |m| m.as_str());
                // `warning: unused …` summary lines and URLs are not file diagnostics.
                if path.contains("://")
                    || path.starts_with("warning")
                    || path.starts_with("error")
                    || !path.contains('.')
                {
                    continue;
                }
                let sev = match c.get(4).map(|m| m.as_str()) {
                    Some("warning") => "warning",
                    Some("note" | "help" | "info") => "info",
                    Some(_) => "error",
                    // ruff and go vet print no severity: treat as error for vet, warning for lint.
                    None => "error",
                };
                let mut code = c.get(5).map(|m| m.as_str().to_string());
                let mut message = c.get(6).map_or("", |m| m.as_str()).trim().to_string();
                if code.is_none()
                    && let Some((first, rest)) = message.split_once(' ')
                    && first.len() <= 8
                    && first
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_uppercase())
                    && first.chars().skip(1).all(|ch| ch.is_ascii_digit())
                    && first.len() > 1
                {
                    code = Some(first.to_string());
                    message = rest.to_string();
                }
                out.push(Diagnostic {
                    path: join_dir(dir, path),
                    line: c.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(1),
                    column: c.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(1),
                    severity: sev,
                    code,
                    message,
                    source: String::new(),
                });
            }
        }
        Parser::Tsc => {
            let re = TSC.get_or_init(|| {
                Regex::new(r"^(.+?)\((\d+),(\d+)\):\s*(error|warning)\s+(TS\d+):\s*(.+)$")
                    .expect("tsc pattern")
            });
            for line in text.lines() {
                if let Some(c) = re.captures(line.trim_end()) {
                    out.push(Diagnostic {
                        path: join_dir(dir, &c[1]),
                        line: c[2].parse().unwrap_or(1),
                        column: c[3].parse().unwrap_or(1),
                        severity: if &c[4] == "warning" {
                            "warning"
                        } else {
                            "error"
                        },
                        code: Some(c[5].to_string()),
                        message: c[6].to_string(),
                        source: "tsc".into(),
                    });
                }
            }
        }
        Parser::Python => {
            let re = PYFILE.get_or_init(|| {
                Regex::new(r#"^\s*File "([^"]+)", line (\d+)"#).expect("python pattern")
            });
            let lines: Vec<&str> = text.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                if let Some(c) = re.captures(lines[i]) {
                    let path = c[1].to_string();
                    let line: usize = c[2].parse().unwrap_or(1);
                    // The message is the next line that looks like `XxxError: …`.
                    let msg = lines[i + 1..]
                        .iter()
                        .take(6)
                        .find(|l| {
                            let t = l.trim_start();
                            t.split(':')
                                .next()
                                .is_some_and(|k| k.ends_with("Error") || k.ends_with("Exception"))
                        })
                        .map(|l| l.trim().to_string());
                    if let Some(m) = msg {
                        let code = m.split(':').next().map(String::from);
                        out.push(Diagnostic {
                            path: join_dir(dir, &path),
                            line,
                            column: 1,
                            severity: "error",
                            code,
                            message: m
                                .split_once(':')
                                .map_or(m.clone(), |(_, r)| r.trim().to_string()),
                            source: "python".into(),
                        });
                    }
                }
                i += 1;
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|d| seen.insert((d.path.clone(), d.line, d.column, d.message.clone())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_tsc_python_go_ruff() {
        let cargo = "    Checking x v0.1.0\nsrc/lib.rs:3:5: error[E0425]: cannot find value `y` in this scope\nsrc/lib.rs:1:4: warning: function `f` is never used\nwarning: `x` (lib) generated 1 warning\nerror: could not compile `x`\n";
        let d = parse(Parser::Colon, cargo, "crates/x");
        assert_eq!(d.len(), 2, "{d:?}");
        assert_eq!(
            (d[0].path.as_str(), d[0].line, d[0].column, d[0].severity),
            ("crates/x/src/lib.rs", 3, 5, "error")
        );
        assert_eq!(d[0].code.as_deref(), Some("E0425"));
        assert_eq!(d[1].severity, "warning");
        let tsc =
            "src/a.ts(1,7): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let d = parse(Parser::Tsc, tsc, "");
        assert_eq!(
            (d[0].path.as_str(), d[0].line, d[0].code.as_deref()),
            ("src/a.ts", 1, Some("TS2322"))
        );
        let py = "Traceback (most recent call last):\n  File \"app/x.py\", line 2\n    def f(:\n          ^\nSyntaxError: invalid syntax\n";
        let d = parse(Parser::Python, py, "");
        assert_eq!(
            (d[0].path.as_str(), d[0].line, d[0].message.as_str()),
            ("app/x.py", 2, "invalid syntax")
        );
        assert_eq!(d[0].code.as_deref(), Some("SyntaxError"));
        let vet = "# example.com/x\nvet: pkg/a.go:12:2: unreachable code\n./pkg/b.go:3:1: missing return\n";
        let d = parse(Parser::Colon, vet, "");
        assert_eq!(
            d.iter()
                .map(|x| (x.path.as_str(), x.line))
                .collect::<Vec<_>>(),
            [("pkg/a.go", 12), ("pkg/b.go", 3)]
        );
        let ruff = "app/x.py:1:8: F401 [*] `os` imported but unused\n";
        let d = parse(Parser::Colon, ruff, "");
        assert_eq!(d[0].code.as_deref(), Some("F401"));
    }

    #[test]
    fn detects_projects_and_owners() {
        let root =
            std::env::temp_dir().join(format!("ohmyfave-proj-{}", uuid::Uuid::new_v4().simple()));
        for (p, t) in [
            ("Cargo.toml", "[workspace]\nmembers=[\"crates/a\"]\n"),
            ("crates/a/Cargo.toml", "[package]\nname = \"a-core\"\n"),
            (
                "gui/package.json",
                "{\"name\":\"gui\",\"scripts\":{\"test\":\"node --test\",\"typecheck\":\"tsc\"}}",
            ),
            ("gui/tsconfig.json", "{}"),
            ("py/pyproject.toml", "[project]\nname='p'\n"),
            ("gui/node_modules/x/package.json", "{}"),
        ] {
            let f = root.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
        let ps = detect(&root, 4);
        let kinds: Vec<(&str, &str)> = ps
            .iter()
            .map(|p| (p.kind.as_str(), p.dir.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("rust", ""),
                ("node", "gui"),
                ("python", "py"),
                ("rust", "crates/a")
            ]
        );
        assert!(
            ps[0].workspace && ps[1].typescript && ps[1].scripts.contains(&"typecheck".to_string())
        );
        assert_eq!(
            owner(&ps, "crates/a/src/lib.rs", ProjectKind::Rust)
                .unwrap()
                .name
                .as_deref(),
            Some("a-core")
        );
        assert_eq!(
            owner(&ps, "crates/b/src/lib.rs", ProjectKind::Rust)
                .unwrap()
                .dir,
            ""
        );
        let c = checks_for(&root, &ps[3], &[], true);
        assert_eq!(
            c[0].command_line(),
            "cargo check --message-format short --all-targets -p a-core"
        );
        assert_eq!(c[1].label, "cargo clippy");
        let py = checks_for(
            &root,
            &ps[2],
            &["py/app/x.py".into(), "README.md".into()],
            false,
        );
        if !py.is_empty() {
            assert_eq!(py[0].args, ["-m", "py_compile", "app/x.py"]);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn runs_a_real_check_with_timeout() {
        let root =
            std::env::temp_dir().join(format!("ohmyfave-chk-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(root.join("app")).unwrap();
        std::fs::write(root.join("app/bad.py"), "def f(:\n").unwrap();
        std::fs::write(root.join("app/ok.py"), "x = 1\n").unwrap();
        let Some(py) = which("python3") else { return };
        let mk = |args: Vec<&str>, t: u64| Check {
            label: "py_compile".into(),
            program: py.to_string_lossy().into_owned(),
            args: args.into_iter().map(String::from).collect(),
            dir: String::new(),
            parser: Parser::Python,
            timeout_secs: t,
        };
        let r = run_check(
            &root,
            &mk(vec!["-m", "py_compile", "app/bad.py", "app/ok.py"], 30),
            &[],
            &AbortSignal::new(),
        )
        .await;
        assert!(!r.passed());
        assert_eq!(r.diagnostics.len(), 1, "{r:?}");
        assert_eq!(r.diagnostics[0].path, "app/bad.py");
        let ok = run_check(
            &root,
            &mk(vec!["-m", "py_compile", "app/ok.py"], 30),
            &[],
            &AbortSignal::new(),
        )
        .await;
        assert!(ok.passed(), "{ok:?}");
        let slow = run_check(
            &root,
            &mk(vec!["-c", "import time; time.sleep(30)"], 1),
            &[],
            &AbortSignal::new(),
        )
        .await;
        assert!(slow.timed_out && !slow.passed());
        let _ = std::fs::remove_dir_all(root);
    }
}
