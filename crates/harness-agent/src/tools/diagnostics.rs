//! `diagnostics`: errors and warnings from a language server or the
//! project's compiler, type checker and linters.
//!
//! With `paths`, each file is sent to the running language server for its
//! language (rust-analyzer, typescript-language-server, pylsp/pyright,
//! gopls) when one is installed; files without a server, and calls without
//! `paths`, run the project's check commands instead (`cargo check`, `tsc
//! --noEmit`, `python -m py_compile`, `go vet`, plus clippy/eslint/ruff
//! with `lint`). The commands are fixed argv profiles chosen here, never
//! text from the model, and the gate checks them like `bash` commands.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::{Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_bool};
use crate::abort::AbortSignal;
use crate::checks::{self, Check, CheckRun};
use crate::lsp::{Diagnostic, convert};
use crate::permission::Mode;
use crate::provider::BoxFuture;
use crate::repo::lang::Lang;

pub struct DiagnosticsTool;

const MAX_SHOWN: usize = 60;

fn paths_arg(args: &Value) -> Vec<String> {
    match args.get("paths").or_else(|| args.get("path")) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// The compiler checks this call would run.
pub fn planned_checks(ctx: &ToolContext, rels: &[String], lint: bool) -> Vec<Check> {
    let projects = checks::detect(&ctx.cwd, 4);
    let mut out: Vec<Check> = Vec::new();
    let add = |c: Vec<Check>, out: &mut Vec<Check>| {
        for x in c {
            if !out
                .iter()
                .any(|y| y.program == x.program && y.args == x.args && y.dir == x.dir)
            {
                out.push(x);
            }
        }
    };
    if rels.is_empty() {
        // Whole workspace: the top-level project of each kind.
        let mut seen = std::collections::HashSet::new();
        for p in &projects {
            if seen.insert(p.kind) {
                add(checks::checks_for(&ctx.cwd, p, &[], lint), &mut out);
            }
        }
        return out;
    }
    for rel in rels {
        let kind = match Lang::from_path(rel) {
            Lang::Rust => checks::ProjectKind::Rust,
            Lang::TypeScript | Lang::JavaScript => checks::ProjectKind::Node,
            Lang::Python => checks::ProjectKind::Python,
            Lang::Go => checks::ProjectKind::Go,
            _ => continue,
        };
        let owner = checks::owner(&projects, rel, kind).cloned().or_else(|| {
            // A lone Python file without a manifest still compiles.
            (kind == checks::ProjectKind::Python).then(|| checks::Project {
                kind,
                dir: String::new(),
                name: None,
                typescript: false,
                scripts: Vec::new(),
                workspace: false,
            })
        });
        if let Some(p) = owner {
            add(checks::checks_for(&ctx.cwd, &p, rels, lint), &mut out);
        }
    }
    out
}

fn render(
    diags: &[Diagnostic],
    runs: &[CheckRun],
    via_lsp: &[(String, String)],
    notes: &[String],
) -> (String, bool) {
    let errors = diags.iter().filter(|d| d.severity == "error").count();
    let warnings = diags.iter().filter(|d| d.severity == "warning").count();
    let failed_runs: Vec<&CheckRun> = runs
        .iter()
        .filter(|r| !r.passed() && r.diagnostics.is_empty())
        .collect();
    let mut s = String::new();
    let ok = errors == 0 && failed_runs.is_empty();
    s.push_str(&format!(
        "{}: {errors} error(s), {warnings} warning(s)",
        if ok { "PASS" } else { "FAIL" }
    ));
    let mut sources: Vec<String> = via_lsp
        .iter()
        .map(|(f, srv)| format!("{f} via {srv}"))
        .collect();
    sources.extend(runs.iter().map(|r| {
        format!(
            "`{}`{} exit {} in {:.1}s",
            r.check.command_line(),
            if r.check.dir.is_empty() {
                String::new()
            } else {
                format!(" (in {})", r.check.dir)
            },
            r.exit_code.map_or_else(
                || if r.timed_out {
                    "timeout".into()
                } else {
                    "none".into()
                },
                |c| c.to_string()
            ),
            r.duration_ms as f64 / 1000.0
        )
    }));
    if !sources.is_empty() {
        s.push_str(&format!("\nChecked: {}", sources.join("; ")));
    }
    let mut by_file: BTreeMap<&str, Vec<&Diagnostic>> = BTreeMap::new();
    let mut sorted: Vec<&Diagnostic> = diags.iter().collect();
    sorted.sort_by_key(|d| (d.severity != "error", d.path.clone(), d.line));
    for d in sorted.iter().take(MAX_SHOWN) {
        by_file.entry(d.path.as_str()).or_default().push(d);
    }
    for (file, list) in by_file {
        s.push_str(&format!("\n{file}:"));
        for d in list {
            let code = d
                .code
                .as_ref()
                .map(|c| format!("[{c}] "))
                .unwrap_or_default();
            s.push_str(&format!(
                "\n  {}:{} {} {code}{}",
                d.line, d.column, d.severity, d.message
            ));
        }
    }
    if diags.len() > MAX_SHOWN {
        s.push_str(&format!(
            "\n[{} more not shown; fix these first or pass paths]",
            diags.len() - MAX_SHOWN
        ));
    }
    for r in failed_runs {
        s.push_str(&format!(
            "\n`{}` failed without parseable diagnostics:\n{}",
            r.check.label, r.tail
        ));
    }
    for n in notes {
        s.push_str(&format!("\nNote: {n}"));
    }
    (s, ok)
}

impl Tool for DiagnosticsTool {
    fn name(&self) -> &'static str {
        "diagnostics"
    }

    fn description(&self) -> String {
        "Compiler, type-checker and linter errors. With paths: those files through a language server when one is installed, \
         else the project's checker. Without paths: the project's checks (cargo check, tsc --noEmit, python -m py_compile, \
         go vet). lint=true adds clippy, eslint or ruff when installed. Run it after every change before running tests, and \
         fix errors before saying you are done. Returns PASS or FAIL with file:line diagnostics."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Files to check (default: whole project)"},
                "lint": {"type": "boolean", "description": "Also run linters"},
                "lsp": {"type": "boolean", "description": "Use a language server when available (default true)"}
            }
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Execute
    }

    fn summary(&self, args: &Value) -> String {
        let p = paths_arg(args);
        let lint = if arg_bool(args, "lint") == Some(true) {
            " +lint"
        } else {
            ""
        };
        if p.is_empty() {
            format!("project{lint}")
        } else {
            format!("{}{lint}", p.join(", "))
        }
    }

    fn target_paths(&self, args: &Value, ctx: &ToolContext) -> Option<Vec<PathBuf>> {
        // Read access to the checked files, for workspace confinement.
        let p: Vec<PathBuf> = paths_arg(args).iter().map(|x| ctx.resolve(x)).collect();
        (!p.is_empty()).then_some(p)
    }

    fn command_for_gate(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let rels: Vec<String> = paths_arg(args)
            .iter()
            .map(|p| ctx.display(&ctx.resolve(p)))
            .collect();
        let checks = planned_checks(ctx, &rels, arg_bool(args, "lint") == Some(true));
        let names: Vec<String> = checks
            .iter()
            .map(|c| {
                let prog = std::path::Path::new(&c.program)
                    .file_name()
                    .map_or(c.program.clone(), |n| n.to_string_lossy().into_owned());
                let mut s = prog;
                for a in &c.args {
                    s.push(' ');
                    s.push_str(a);
                }
                s
            })
            .collect();
        Some(if names.is_empty() {
            "true".into()
        } else {
            names.join(" && ")
        })
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        false
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let rels: Vec<String> = paths_arg(&args)
                .iter()
                .map(|p| ctx.display(&ctx.resolve(p)))
                .collect();
            for r in &rels {
                if !ctx.cwd.join(r).is_file() {
                    return ToolOutput::error(format!("{r} is not a file in the workspace"));
                }
            }
            let lint = arg_bool(&args, "lint") == Some(true);
            let use_lsp = arg_bool(&args, "lsp") != Some(false) && ctx.lsp.enabled();
            let mut diags: Vec<Diagnostic> = Vec::new();
            let mut via_lsp: Vec<(String, String)> = Vec::new();
            let mut notes: Vec<String> = Vec::new();
            let mut for_compiler: Vec<String> = Vec::new();
            for rel in &rels {
                let lang = Lang::from_path(rel).as_str();
                if !use_lsp || !ctx.lsp.available_for(lang) {
                    for_compiler.push(rel.clone());
                    continue;
                }
                progress(&format!("language server for {lang}: {rel}\n"));
                let res = match ctx.lsp.server(lang).await {
                    Ok(s) => s
                        .diagnostics(&ctx.cwd.join(rel), Duration::from_millis(400))
                        .await
                        .map(|d| (s.name.clone(), d)),
                    Err(e) => Err(e),
                };
                match res {
                    Ok((name, Some(list))) => {
                        diags.extend(convert(rel, &list, &name));
                        via_lsp.push((rel.clone(), name));
                    }
                    Ok((name, None)) => {
                        notes.push(format!(
                            "{name} published nothing for {rel} in time; used the compiler"
                        ));
                        for_compiler.push(rel.clone());
                    }
                    Err(e) => {
                        notes.push(format!("{e}; used the compiler"));
                        for_compiler.push(rel.clone());
                    }
                }
            }
            let mut runs = Vec::new();
            if rels.is_empty() || !for_compiler.is_empty() {
                let checks = planned_checks(ctx, &for_compiler, lint);
                if checks.is_empty() && via_lsp.is_empty() {
                    let what = if rels.is_empty() {
                        "this workspace".to_string()
                    } else {
                        for_compiler.join(", ")
                    };
                    return ToolOutput::text(format!(
                        "No checker available for {what}: no Cargo.toml, tsconfig.json, Python or Go project found, or the compiler is not installed. Run the project's own build or test command with bash instead."
                    ))
                    .with_details(json!({"passed": Value::Null, "checks": []}));
                }
                for c in &checks {
                    if abort.is_aborted() {
                        break;
                    }
                    progress(&format!("{}\n", c.command_line()));
                    let r = checks::run_check(&ctx.cwd, c, &ctx.secret_env, abort).await;
                    // With paths, keep compiler results to the requested files and
                    // anything they break; cargo/tsc report the whole project.
                    let mut r = r;
                    if !rels.is_empty()
                        && r.diagnostics.iter().any(|d| for_compiler.contains(&d.path))
                    {
                        let other = r
                            .diagnostics
                            .iter()
                            .filter(|d| !for_compiler.contains(&d.path) && d.severity == "error")
                            .count();
                        r.diagnostics
                            .retain(|d| for_compiler.contains(&d.path) || d.severity == "error");
                        if other > 0 {
                            notes.push(format!(
                                "{other} error(s) from `{}` are in other files",
                                c.label
                            ));
                        }
                    }
                    diags.extend(r.diagnostics.iter().map(|d| Diagnostic {
                        source: c.label.clone(),
                        ..d.clone()
                    }));
                    runs.push(r);
                }
            }
            let (text, ok) = render(&diags, &runs, &via_lsp, &notes);
            let errors = diags.iter().filter(|d| d.severity == "error").count();
            let out = ToolOutput {
                content: vec![crate::types::Content::text(ctx.redactor.redact(&text))],
                is_error: !ok,
                details: None,
            };
            out.with_details(json!({
                "passed": ok,
                "errors": errors,
                "warnings": diags.iter().filter(|d| d.severity == "warning").count(),
                "diagnostics": diags.iter().take(200).collect::<Vec<_>>(),
                "checks": runs.iter().map(|r| json!({"label": r.check.label, "command": r.check.command_line(), "dir": r.check.dir, "exitCode": r.exit_code, "timedOut": r.timed_out, "durationMs": r.duration_ms as u64})).collect::<Vec<_>>(),
                "lsp": via_lsp.iter().map(|(f, s)| json!({"path": f, "server": s})).collect::<Vec<_>>(),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{CallFacts, Decision, Gate, RoleProfile};
    use crate::tools::testutil::{TempWs, run};

    #[tokio::test]
    async fn compiler_fallback_reports_structured_results() {
        if crate::lsp::which("python3").is_none() {
            return;
        }
        let ws = TempWs::new("diag");
        ws.write("pyproject.toml", "[project]\nname='x'\n");
        ws.write("app/bad.py", "def f(:\n    pass\n");
        ws.write("app/ok.py", "x = 1\n");
        let mut ctx = ws.ctx();
        ctx.lsp = crate::lsp::LspPool::new(
            &ws.root,
            crate::lsp::LspSettings {
                enabled: false,
                ..Default::default()
            },
            vec![],
        );
        let bad = run(
            &DiagnosticsTool,
            json!({"paths": ["app/bad.py", "app/ok.py"]}),
            &ctx,
        )
        .await;
        assert!(bad.is_error);
        let t = bad.text_content();
        assert!(t.starts_with("FAIL: 1 error(s)"), "{t}");
        assert!(t.contains("app/bad.py:\n  1:1 error [SyntaxError]"), "{t}");
        assert!(t.contains("py_compile app/bad.py app/ok.py"), "{t}");
        let d = bad.details.unwrap();
        assert_eq!(d["passed"], false);
        assert_eq!(d["diagnostics"][0]["path"], "app/bad.py");
        let ok = run(&DiagnosticsTool, json!({"paths": ["app/ok.py"]}), &ctx).await;
        assert!(
            !ok.is_error && ok.text_content().starts_with("PASS"),
            "{}",
            ok.text_content()
        );
        let none = run(&DiagnosticsTool, json!({"paths": ["README.md"]}), &ctx).await;
        assert!(none.is_error, "missing file");
        ws.write("README.md", "# x\n");
        let none = run(&DiagnosticsTool, json!({"paths": ["README.md"]}), &ctx).await;
        assert!(
            none.text_content().starts_with("No checker available"),
            "{}",
            none.text_content()
        );
    }

    #[test]
    fn gate_sees_the_real_check_commands() {
        let ws = TempWs::new("diag-gate");
        ws.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        ws.write("src/lib.rs", "pub fn f() {}\n");
        let ctx = ws.ctx();
        let f = CallFacts::from_call(&DiagnosticsTool, &json!({"paths": ["src/lib.rs"]}), &ctx);
        assert_eq!(
            f.command.as_deref(),
            Some("cargo check --message-format short --all-targets -p demo")
        );
        assert_eq!(f.kind, ToolKind::Execute);
        for m in [Mode::Plan, Mode::Ask, Mode::AutoEdit] {
            assert_eq!(
                Gate::new(m, &ws.root).check(&f),
                Decision::Allow,
                "{m:?}: cargo check is read-only"
            );
        }
        let reviewer = Gate::new(Mode::Ask, &ws.root).with_role(RoleProfile::builtin("reviewer"));
        assert_eq!(
            reviewer.check(&f),
            Decision::Allow,
            "read-only roles may run read-only checks"
        );
        let outside =
            CallFacts::from_call(&DiagnosticsTool, &json!({"paths": ["/etc/hosts"]}), &ctx);
        assert_eq!(outside.paths, [PathBuf::from("/etc/hosts")]);
    }
}
