//! `bash`: runs a shell command in the working directory.
//!
//! The command gets its own process group so a timeout or abort kills
//! everything it started. stdin is closed (commands cannot wait for input),
//! provider keys are removed from the environment, output streams to the
//! UI, and long output keeps its last 2000 lines / 50 KB, with the full
//! log saved to a temp file.

use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{
    MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES, Progress, Tool, ToolContext, ToolKind, ToolOutput,
    arg_bool, arg_u64, require_str, truncate_tail,
};
use crate::abort::AbortSignal;
use crate::provider::BoxFuture;

pub struct BashTool;

const MAX_TIMEOUT_SECS: u64 = 1800;
/// Bytes kept in memory; older output only goes to the full log file.
const MEMORY_CAP: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct BashResult {
    pub output: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub full_output_path: Option<String>,
    pub duration_ms: u128,
}

#[cfg(unix)]
pub(crate) fn kill_group(pid: u32) {
    // SIGTERM, then SIGKILL after a short grace period, to the whole group.
    let group = format!("-{pid}");
    let _ = std::process::Command::new("kill")
        .args(["-TERM", "--", &group])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let g = group.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &g])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

#[cfg(not(unix))]
pub(crate) fn kill_group(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .status();
}

/// The shell command as the bash tool and background jobs run it: the
/// context's shell, the working directory, stdin closed, output piped,
/// secret env vars removed, and (on Unix) its own process group.
pub(crate) fn shell_command(command: &str, ctx: &ToolContext) -> Command {
    let mut cmd = Command::new(&ctx.shell);
    let shell_name = std::path::Path::new(&ctx.shell)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match shell_name.as_str() {
        "cmd.exe" | "cmd" => {
            cmd.args(["/C", command]);
        }
        "powershell.exe" | "powershell" | "pwsh.exe" | "pwsh" => {
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        }
        _ => {
            cmd.args(["-c", command]);
        }
    }
    cmd.current_dir(&ctx.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in ctx.extra_env.iter() {
        cmd.env(k, v);
    }
    for name in ctx.secret_env.iter() {
        cmd.env_remove(name);
    }
    cmd.env("OHMYFAVE_AGENT", "1")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1");
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// Runs `command` through the context's shell. Used by the tool and by the
/// RPC `bash` command.
pub async fn run_command(
    command: &str,
    ctx: &ToolContext,
    timeout_secs: u64,
    abort: &AbortSignal,
    progress: Progress<'_>,
) -> std::io::Result<BashResult> {
    let started = Instant::now();
    let mut child = shell_command(command, ctx).spawn()?;
    let pid = child.id();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let mut buf: Vec<u8> = Vec::new();
    let mut total = 0usize;
    let mut log: Option<(std::path::PathBuf, std::fs::File)> = None;
    let mut a = [0u8; 8192];
    let mut b = [0u8; 8192];
    let deadline = tokio::time::sleep(Duration::from_secs(timeout_secs.clamp(1, MAX_TIMEOUT_SECS)));
    tokio::pin!(deadline);
    let (mut timed_out, mut cancelled) = (false, false);
    let mut status = None;

    let push = |chunk: &[u8],
                buf: &mut Vec<u8>,
                total: &mut usize,
                log: &mut Option<(std::path::PathBuf, std::fs::File)>| {
        *total += chunk.len();
        if *total > MAX_OUTPUT_BYTES && log.is_none() {
            let path = std::env::temp_dir().join(format!(
                "ohmyfave-bash-{}.log",
                uuid::Uuid::new_v4().simple()
            ));
            if let Ok(mut f) = std::fs::File::create(&path) {
                use std::io::Write;
                let _ = f.write_all(buf);
                *log = Some((path, f));
            }
        }
        if let Some((_, f)) = log.as_mut() {
            use std::io::Write;
            let _ = f.write_all(chunk);
        }
        buf.extend_from_slice(chunk);
        if buf.len() > MEMORY_CAP {
            let cut = buf.len() - MEMORY_CAP / 2;
            buf.drain(..cut);
        }
        progress(&String::from_utf8_lossy(chunk));
    };

    loop {
        tokio::select! {
            n = async { match stdout.as_mut() { Some(s) => s.read(&mut a).await, None => std::future::pending().await } } => match n {
                Ok(0) | Err(_) => stdout = None,
                Ok(n) => push(&a[..n], &mut buf, &mut total, &mut log),
            },
            n = async { match stderr.as_mut() { Some(s) => s.read(&mut b).await, None => std::future::pending().await } } => match n {
                Ok(0) | Err(_) => stderr = None,
                Ok(n) => push(&b[..n], &mut buf, &mut total, &mut log),
            },
            s = child.wait(), if stdout.is_none() && stderr.is_none() => {
                status = s.ok();
                break;
            }
            () = &mut deadline => {
                timed_out = true;
                break;
            }
            () = abort.cancelled() => {
                cancelled = true;
                break;
            }
        }
    }
    if timed_out || cancelled {
        drop(stdout);
        drop(stderr);
        if let Some(pid) = pid {
            kill_group(pid);
        }
        let _ = child.start_kill();
        status = tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .ok()
            .and_then(Result::ok);
    }
    let text = ctx.redactor.redact(&String::from_utf8_lossy(&buf));
    let (tail, cut) = truncate_tail(&text, MAX_OUTPUT_LINES, MAX_OUTPUT_BYTES);
    let truncated = cut || total > buf.len();
    Ok(BashResult {
        output: tail,
        exit_code: if timed_out || cancelled {
            None
        } else {
            status.and_then(|s| s.code())
        },
        timed_out,
        cancelled,
        truncated,
        full_output_path: log.map(|(p, _)| p.to_string_lossy().into_owned()),
        duration_ms: started.elapsed().as_millis(),
    })
}

impl Tool for BashTool {
    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> String {
        "Run a shell command in the working directory and return stdout and stderr combined. stdin is closed, so commands must not \
         wait for input (pass -y / --yes or use non-interactive flags). Default timeout 120 s, maximum 1800 s. Set background=true \
         for servers, watchers and long builds: the command starts and the call returns a job id at once; read its output, wait \
         for it or stop it with the jobs tool. Output over 2000 lines or 50 KB keeps the end and saves the full log to a file. \
         Prefer read, grep, find and ls over cat, grep and find in the shell."
            .into()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command"},
                "timeout": {"type": "integer", "description": "Timeout in seconds (default 120, max 1800); ignored for background jobs", "minimum": 1},
                "background": {"type": "boolean", "description": "Start as a background job and return its id immediately"},
                "description": {"type": "string", "description": "Five to ten words on what this does"}
            },
            "required": ["command"]
        })
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Execute
    }

    fn summary(&self, args: &Value) -> String {
        let cmd = args["command"].as_str().unwrap_or("?");
        let first = cmd.lines().next().unwrap_or(cmd);
        let first = if first.chars().count() > 120 {
            format!("{}…", first.chars().take(120).collect::<String>())
        } else {
            first.to_string()
        };
        if arg_bool(args, "background") == Some(true) {
            format!("{first} &")
        } else {
            first
        }
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let command = match require_str(&args, "command") {
                Ok(c) if !c.trim().is_empty() => c,
                Ok(_) => return ToolOutput::error("command is empty"),
                Err(e) => return ToolOutput::error(e),
            };
            if arg_bool(&args, "background") == Some(true) {
                return match ctx.jobs.spawn(command, ctx) {
                    Ok(id) => ToolOutput::text(format!(
                        "Started background job {id}. Use jobs with action output, wait or kill and id {id}."
                    ))
                    .with_details(json!({"jobId": id, "background": true})),
                    Err(e) => ToolOutput::error(format!("Cannot start background job: {e}")),
                };
            }
            let timeout = arg_u64(&args, "timeout").unwrap_or(ctx.default_timeout_secs);
            let r = match run_command(command, ctx, timeout, abort, progress).await {
                Ok(r) => r,
                Err(e) => return ToolOutput::error(format!("Cannot start {}: {e}", ctx.shell)),
            };
            let mut text = r.output.clone();
            if text.trim().is_empty() {
                text = "(no output)".into();
            }
            if r.truncated {
                let where_ = r
                    .full_output_path
                    .as_deref()
                    .map(|p| format!(" Full output: {p}"))
                    .unwrap_or_default();
                text = format!("[Output truncated; showing the last lines.{where_}]\n{text}");
            }
            let mut is_error = false;
            if r.timed_out {
                text.push_str(&format!(
                    "\n\n[Command timed out after {timeout} s and was killed.]"
                ));
                is_error = true;
            } else if r.cancelled {
                text.push_str("\n\n[Command aborted by the user.]");
                is_error = true;
            } else if let Some(code) = r.exit_code.filter(|c| *c != 0) {
                text.push_str(&format!("\n\n[Exit code {code}]"));
                is_error = true;
            } else if r.exit_code.is_none() {
                text.push_str("\n\n[Command was terminated by a signal]");
                is_error = true;
            }
            ToolOutput { content: vec![crate::types::Content::text(text)], is_error, details: None }.with_details(json!({
                "exitCode": r.exit_code, "timedOut": r.timed_out, "cancelled": r.cancelled, "truncated": r.truncated,
                "fullOutputPath": r.full_output_path, "durationMs": r.duration_ms as u64
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testutil::{TempWs, run};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn runs_in_cwd_and_reports_exit_codes() {
        let ws = TempWs::new("bash");
        let ctx = ws.ctx();
        let ok = run(
            &BashTool,
            json!({"command": "pwd; echo out; echo err >&2"}),
            &ctx,
        )
        .await;
        assert!(!ok.is_error, "{}", ok.text_content());
        let t = ok.text_content();
        let ws_leaf = ws
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        assert!(
            t.contains(ws_leaf),
            "expected pwd output to contain {ws_leaf}, got: {t}"
        );
        assert!(t.contains("out") && t.contains("err"));
        let fail = run(&BashTool, json!({"command": "exit 3"}), &ctx).await;
        assert!(fail.is_error);
        assert!(fail.text_content().contains("[Exit code 3]"));
        assert_eq!(fail.details.unwrap()["exitCode"], 3);
        let stdin = run(&BashTool, json!({"command": "read x; echo got:$x"}), &ctx).await;
        assert!(
            stdin.text_content().contains("got:"),
            "stdin is closed so read returns immediately"
        );
    }

    #[tokio::test]
    async fn timeout_and_abort_kill_the_whole_process_group() {
        let ws = TempWs::new("bash-kill");
        let ctx = ws.ctx();
        let marker = ws.root.join("child-alive");
        let marker_arg = marker.to_string_lossy().replace('\\', "/");
        let cmd = format!("(sleep 3; touch '{marker_arg}') & sleep 30");
        let t = Instant::now();
        let out = run(&BashTool, json!({"command": cmd, "timeout": 1}), &ctx).await;
        assert!(out.is_error);
        assert!(out.text_content().contains("timed out after 1 s"));
        assert!(t.elapsed() < Duration::from_secs(6));
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert!(
            !marker.exists(),
            "background child was killed with its group"
        );

        let abort = AbortSignal::new();
        let a2 = abort.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            a2.abort();
        });
        let t = Instant::now();
        let out = BashTool
            .execute(json!({"command": "sleep 30"}), &ctx, &abort, &|_| {})
            .await;
        assert!(out.text_content().contains("aborted"));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn streams_progress_truncates_tail_and_strips_secrets() {
        let ws = TempWs::new("bash-out");
        let mut ctx = ws.ctx();
        ctx.extra_env = Arc::new(vec![
            ("OHMYFAVE_TEST_SECRET_VAR".into(), "should-not-leak".into()),
            ("OHMYFAVE_TEST_PLAIN_VAR".into(), "visible".into()),
        ]);
        ctx.secret_env = Arc::new(vec!["OHMYFAVE_TEST_SECRET_VAR".into()]);
        let seen = Arc::new(Mutex::new(String::new()));
        let s2 = seen.clone();
        let progress = move |c: &str| s2.lock().unwrap().push_str(c);
        let out = BashTool
            .execute(
                json!({"command": "seq 1 20000; echo token=${OHMYFAVE_TEST_SECRET_VAR:-unset} plain=$OHMYFAVE_TEST_PLAIN_VAR; echo key sk-ant-api03-abcdefghijklmnop"}),
                &ctx,
                &AbortSignal::new(),
                &progress,
            )
            .await;
        let text = out.text_content();
        assert!(text.contains("[Output truncated"));
        assert!(text.contains("\n20000\n"));
        assert!(!text.contains("\n1\n2\n3\n"));
        assert!(
            text.contains("token=unset"),
            "secret env var is removed: {text}"
        );
        assert!(
            text.contains("plain=visible"),
            "other env vars pass through"
        );
        assert!(
            !text.contains("abcdefghijklmnop"),
            "secret-looking output is redacted"
        );
        let d = out.details.unwrap();
        let log = d["fullOutputPath"].as_str().unwrap().to_string();
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .starts_with("1\n2\n3\n")
        );
        let _ = std::fs::remove_file(log);
        assert!(seen.lock().unwrap().contains("19999"));
    }
}
