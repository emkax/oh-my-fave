//! `git`: inspect the repository's version-control state without a shell.
//!
//! Actions map to fixed argv lists: `status`, `diff` (working tree,
//! staged, or against a ref), `log`, `show`, `blame`, `branch` and
//! `changed` (files changed since a ref, with line counts). Arguments from
//! the model are only refs and paths, validated first: refs must look like
//! refs (no leading `-`, no spaces or shell syntax) and paths must stay in
//! the workspace. `git` runs with no pager, no color, no optional locks,
//! no terminal prompt and no external diff or textconv drivers, so reading
//! state cannot run repository-configured programs. Nothing here writes;
//! committing and pushing remain `bash` commands behind the gate.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};

use super::{
    MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES, Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_str,
    arg_u64, truncate_head,
};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;

pub struct GitTool;

const ACTIONS: &[&str] = &[
    "status", "diff", "log", "show", "blame", "branch", "changed",
];

fn ref_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '/' | '_' | '-' | '.' | '~' | '^' | '@' | '{' | '}' | ':')
}

/// Refs, revisions and ranges: `HEAD~2`, `main..feature`, `v1.2.0`, a SHA.
/// No leading `-` (option injection), spaces or shell syntax.
fn check_ref(r: &str) -> Result<(), String> {
    if r.is_empty()
        || r.len() > 200
        || r.starts_with('-')
        || !r.chars().all(ref_char)
        || r.contains("@{-")
    {
        return Err(format!("'{r}' is not a valid git ref or range"));
    }
    Ok(())
}

impl GitTool {
    fn argv(&self, args: &Value, ctx: &ToolContext) -> Result<(String, Vec<String>), String> {
        let action = arg_str(args, "action").unwrap_or("status");
        if !ACTIONS.contains(&action) {
            return Err(format!("action must be one of: {}", ACTIONS.join(", ")));
        }
        let mut paths: Vec<String> = Vec::new();
        let raw_paths: Vec<String> = match args.get("paths").or_else(|| args.get("path")) {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        };
        for p in raw_paths {
            let abs = ctx.resolve(&p);
            if !abs.starts_with(&ctx.cwd) {
                return Err(format!("{p} is outside the workspace"));
            }
            paths.push(ctx.display(&abs));
        }
        let r = arg_str(args, "ref")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(r) = r {
            check_ref(r)?;
        }
        let n = arg_u64(args, "limit").unwrap_or(20).clamp(1, 200);
        let mut a: Vec<String> = Vec::new();
        let mut push = |xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
        match action {
            "status" => push(&["status", "--short", "--branch", "--untracked-files=normal"]),
            "diff" => {
                push(&[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--stat",
                    "--patch",
                ]);
                match (r, args.get("staged").and_then(Value::as_bool)) {
                    (Some(r), _) => a.push(r.to_string()),
                    (None, Some(true)) => a.push("--cached".into()),
                    _ => {}
                }
            }
            "log" => {
                push(&[
                    "log",
                    "--no-decorate",
                    "--date=short",
                    "--format=%h %ad %an %s",
                ]);
                a.push(format!("-n{n}"));
                if let Some(r) = r {
                    a.push(r.to_string());
                }
            }
            "show" => {
                push(&[
                    "show",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--stat",
                    "--patch",
                    "--format=commit %H%nAuthor: %an <%ae>%nDate: %ad%n%n%B",
                ]);
                a.push(r.unwrap_or("HEAD").to_string());
            }
            "blame" => {
                if paths.len() != 1 {
                    return Err("blame needs exactly one path".into());
                }
                push(&["blame", "--date=short", "-w"]);
                if let (Some(from), Some(to)) = (arg_u64(args, "from"), arg_u64(args, "to")) {
                    a.push(format!("-L{from},{to}"));
                }
                if let Some(r) = r {
                    a.push(r.to_string());
                }
            }
            "branch" => push(&["branch", "--list", "-vv", "--no-color"]),
            _ => {
                push(&["diff", "--no-ext-diff", "--no-textconv", "--numstat"]);
                a.push(r.unwrap_or("HEAD").to_string());
            }
        }
        if !paths.is_empty() && action != "branch" {
            a.push("--".into());
            a.extend(paths);
        }
        Ok((action.to_string(), a))
    }
}

/// Environment and config that keep `git` from running anything else.
pub fn safe_git(ctx: &ToolContext) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args([
        "--no-pager",
        "-c",
        "color.ui=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.pager=cat",
        "-c",
        "diff.external=",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .current_dir(&ctx.cwd)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("GIT_PAGER", "cat")
    .env("NO_COLOR", "1")
    .env_remove("GIT_EXTERNAL_DIFF")
    .env_remove("GIT_SSH_COMMAND")
    .kill_on_drop(true);
    for n in ctx.secret_env.iter() {
        cmd.env_remove(n);
    }
    cmd
}

impl Tool for GitTool {
    fn name(&self) -> &'static str {
        "git"
    }

    fn description(&self) -> String {
        "Read the repository's git state (never changes it). action status: branch and changed files. diff: unstaged changes, \
         staged=true for staged, or ref for a commit, branch or range (main..HEAD). log: recent commits (limit, ref, paths). \
         show: one commit (ref, default HEAD). blame: who changed each line of one path (from/to lines). branch: local \
         branches. changed: files changed since ref (default HEAD) with added/removed counts. Use it to review your own \
         changes before finishing."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ACTIONS},
                "ref": {"type": "string", "description": "Commit, branch, tag or range"},
                "paths": {"type": "array", "items": {"type": "string"}},
                "staged": {"type": "boolean"},
                "limit": {"type": "integer", "minimum": 1},
                "from": {"type": "integer", "minimum": 1},
                "to": {"type": "integer", "minimum": 1}
            },
            "required": ["action"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Read
    }

    fn summary(&self, args: &Value) -> String {
        let a = arg_str(args, "action").unwrap_or("status");
        let r = arg_str(args, "ref")
            .map(|r| format!(" {r}"))
            .unwrap_or_default();
        format!("{a}{r}")
    }

    fn parallel_safe(&self, _args: &Value, _mode: Mode) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let (action, argv) = match self.argv(&args, ctx) {
                Ok(x) => x,
                Err(e) => return ToolOutput::error(e),
            };
            let mut cmd = safe_git(ctx);
            cmd.args(&argv);
            let fut = cmd.output();
            let out = tokio::select! {
                r = tokio::time::timeout(Duration::from_secs(60), fut) => match r {
                    Ok(Ok(o)) => o,
                    Ok(Err(e)) => return ToolOutput::error(format!("cannot run git: {e}")),
                    Err(_) => return ToolOutput::error("git did not finish within 60 s"),
                },
                () = abort.cancelled() => return ToolOutput::error("git aborted"),
            };
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() {
                let msg = stderr
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("git failed");
                return ToolOutput::error(format!("git {action} failed: {msg}"))
                    .with_details(json!({"argv": argv, "exitCode": out.status.code()}));
            }
            let text = ctx.redactor.redact(stdout.trim_end());
            let (mut body, cut) = truncate_head(&text, MAX_OUTPUT_LINES, MAX_OUTPUT_BYTES);
            if cut {
                body.push_str("\n[output truncated; pass paths or a narrower ref]");
            }
            if body.trim().is_empty() {
                body = match action.as_str() {
                    "diff" | "changed" => "No changes.".into(),
                    _ => "(no output)".into(),
                };
            }
            ToolOutput::text(body).with_details(json!({"argv": argv, "action": action}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};

    fn git(ws: &TempWs, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&ws.root)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@x")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@x")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn refs_are_validated() {
        for ok in [
            "HEAD",
            "HEAD~2",
            "main..feature",
            "v1.2.0",
            "a1b2c3d",
            "origin/main",
            "HEAD^{tree}",
            "main...dev",
        ] {
            assert!(check_ref(ok).is_ok(), "{ok}");
        }
        for bad in [
            "--output=/tmp/x",
            "-p",
            "a b",
            "x;rm",
            "$(id)",
            "a|b",
            "",
            "@{-1}",
        ] {
            assert!(check_ref(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn reads_status_diff_log_show_blame_and_changed() {
        if crate::lsp::which("git").is_none() {
            return;
        }
        let ws = TempWs::new("git");
        git(&ws, &["init", "-q", "-b", "main"]);
        ws.write("a.txt", "one\ntwo\n");
        git(&ws, &["add", "."]);
        git(&ws, &["commit", "-q", "-m", "first"]);
        ws.write("a.txt", "one\nTWO\nthree\n");
        ws.write("new.txt", "n\n");
        // A configured external diff driver must not run.
        let marker = ws.root.join("pwned");
        git(
            &ws,
            &[
                "config",
                "diff.external",
                &format!("touch {}", marker.display()),
            ],
        );
        let ctx = ws.ctx();
        let st = run(&GitTool, json!({"action": "status"}), &ctx)
            .await
            .text_content();
        assert!(
            st.contains("## main") && st.contains(" M a.txt") && st.contains("?? new.txt"),
            "{st}"
        );
        let d = run(&GitTool, json!({"action": "diff"}), &ctx)
            .await
            .text_content();
        assert!(
            d.contains("-two") && d.contains("+TWO") && d.contains("+three"),
            "{d}"
        );
        assert!(!marker.exists(), "diff.external was not run");
        let ch = run(&GitTool, json!({"action": "changed"}), &ctx)
            .await
            .text_content();
        assert!(ch.contains("2\t1\ta.txt"), "{ch}");
        git(&ws, &["commit", "-qam", "second"]);
        let log = run(&GitTool, json!({"action": "log", "limit": 5}), &ctx)
            .await
            .text_content();
        assert!(
            log.lines().next().unwrap().ends_with(" t second") && log.contains(" t first"),
            "{log}"
        );
        let show = run(&GitTool, json!({"action": "show", "ref": "HEAD~1"}), &ctx)
            .await
            .text_content();
        assert!(show.contains("first") && show.contains("+one"), "{show}");
        let b = run(
            &GitTool,
            json!({"action": "blame", "paths": ["a.txt"], "from": 2, "to": 2}),
            &ctx,
        )
        .await
        .text_content();
        assert!(b.contains("TWO") && !b.contains("three"), "{b}");
        assert!(
            run(
                &GitTool,
                json!({"action": "diff", "ref": "--output=x"}),
                &ctx
            )
            .await
            .is_error
        );
        assert!(
            run(
                &GitTool,
                json!({"action": "log", "paths": ["../../etc"]}),
                &ctx
            )
            .await
            .text_content()
            .contains("outside the workspace")
        );
        assert!(
            run(&GitTool, json!({"action": "push"}), &ctx)
                .await
                .is_error
        );
        assert!(
            run(&GitTool, json!({"action": "show", "ref": "nope"}), &ctx)
                .await
                .text_content()
                .contains("git show failed")
        );
        let clean = run(&GitTool, json!({"action": "diff"}), &ctx)
            .await
            .text_content();
        assert_eq!(clean, "No changes.");
    }
}
