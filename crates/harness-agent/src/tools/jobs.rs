//! Background shell jobs: `bash` with `background: true` starts a command
//! and returns at once; the `jobs` tool lists them, reads their output,
//! waits for them and stops them.
//!
//! Jobs belong to one session's `JobTable` (shared by the main agent and
//! its subagents). Each job runs in its own process group with the same
//! environment rules as `bash` (stdin closed, secret env vars removed).
//! Output goes to a ring buffer of the last 1 MB and is redacted when
//! read. At most 8 jobs run at once. Dropping the table, and with it the
//! session, kills every job's process group, so nothing outlives the agent.
//! An abort of the agent run does not stop background jobs: they are meant
//! to outlive one turn (dev servers, watchers, long builds); `jobs kill`
//! stops them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use super::bash::{kill_group, shell_command};
use super::{
    MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES, Progress, Tool, ToolContext, ToolKind, ToolOutput, arg_str,
    arg_u64, clip_line, truncate_tail,
};
use crate::abort::AbortSignal;
use crate::permission::Mode;
use crate::provider::BoxFuture;

pub const MAX_RUNNING_JOBS: usize = 8;
const RING_BYTES: usize = 1024 * 1024;
const MAX_WAIT_SECS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Running,
    Exited(Option<i32>),
    Killed,
}

impl JobState {
    fn label(self) -> String {
        match self {
            Self::Running => "running".into(),
            Self::Exited(Some(c)) => format!("exited {c}"),
            Self::Exited(None) => "terminated by a signal".into(),
            Self::Killed => "killed".into(),
        }
    }
}

struct Job {
    command: String,
    pid: Option<u32>,
    started: Instant,
    ended: Option<Instant>,
    /// Last `RING_BYTES` of combined stdout and stderr.
    output: Vec<u8>,
    /// Bytes dropped from the front of `output`.
    dropped: usize,
    /// Total bytes the job has written (offset for incremental reads).
    total: usize,
    /// How far `jobs output` has read, for "new output since last read".
    read_to: usize,
    state: JobState,
    done: watch::Receiver<bool>,
}

/// The session's background jobs.
#[derive(Default)]
pub struct JobTable {
    jobs: Mutex<BTreeMap<u32, Job>>,
    next: Mutex<u32>,
}

impl Drop for JobTable {
    fn drop(&mut self) {
        if let Ok(jobs) = self.jobs.get_mut() {
            for job in jobs.values() {
                if job.state == JobState::Running
                    && let Some(pid) = job.pid
                {
                    kill_group(pid);
                }
            }
        }
    }
}

impl std::fmt::Debug for JobTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobTable")
            .field("running", &self.running())
            .finish()
    }
}

/// A snapshot of one job, for `jobs list` and UIs.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub id: u32,
    pub command: String,
    pub state: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub seconds: u64,
    pub output_bytes: usize,
}

impl JobTable {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn running(&self) -> usize {
        self.jobs
            .lock()
            .map(|j| j.values().filter(|x| x.state == JobState::Running).count())
            .unwrap_or(0)
    }

    pub fn list(&self) -> Vec<JobInfo> {
        let Ok(jobs) = self.jobs.lock() else {
            return Vec::new();
        };
        jobs.iter()
            .map(|(id, j)| JobInfo {
                id: *id,
                command: j.command.clone(),
                state: j.state.label(),
                running: j.state == JobState::Running,
                exit_code: match j.state {
                    JobState::Exited(c) => c,
                    _ => None,
                },
                seconds: j
                    .ended
                    .unwrap_or_else(Instant::now)
                    .duration_since(j.started)
                    .as_secs(),
                output_bytes: j.total,
            })
            .collect()
    }

    /// Starts `command` in the background. Returns the job id.
    pub fn spawn(self: &Arc<Self>, command: &str, ctx: &ToolContext) -> Result<u32, String> {
        if self.running() >= MAX_RUNNING_JOBS {
            return Err(format!(
                "{MAX_RUNNING_JOBS} background jobs are already running; stop one with jobs kill first"
            ));
        }
        let mut child = shell_command(command, ctx)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", ctx.shell))?;
        let pid = child.id();
        let (done_tx, done_rx) = watch::channel(false);
        let id = {
            let mut n = self.next.lock().map_err(|_| "job table poisoned")?;
            *n += 1;
            *n
        };
        self.jobs.lock().map_err(|_| "job table poisoned")?.insert(
            id,
            Job {
                command: command.to_string(),
                pid,
                started: Instant::now(),
                ended: None,
                output: Vec::new(),
                dropped: 0,
                total: 0,
                read_to: 0,
                state: JobState::Running,
                done: done_rx,
            },
        );
        let table = Arc::downgrade(self);
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        tokio::spawn(async move {
            let push = |chunk: &[u8]| {
                let Some(t) = table.upgrade() else { return };
                let Ok(mut jobs) = t.jobs.lock() else { return };
                if let Some(j) = jobs.get_mut(&id) {
                    j.output.extend_from_slice(chunk);
                    j.total += chunk.len();
                    if j.output.len() > RING_BYTES {
                        let cut = j.output.len() - RING_BYTES;
                        j.output.drain(..cut);
                        j.dropped += cut;
                    }
                }
            };
            let (mut a, mut b) = ([0u8; 8192], [0u8; 8192]);
            while stdout.is_some() || stderr.is_some() {
                tokio::select! {
                    n = async { match stdout.as_mut() { Some(s) => s.read(&mut a).await, None => std::future::pending().await } } => match n {
                        Ok(0) | Err(_) => stdout = None,
                        Ok(n) => push(&a[..n]),
                    },
                    n = async { match stderr.as_mut() { Some(s) => s.read(&mut b).await, None => std::future::pending().await } } => match n {
                        Ok(0) | Err(_) => stderr = None,
                        Ok(n) => push(&b[..n]),
                    },
                }
            }
            let status = child.wait().await.ok();
            if let Some(t) = table.upgrade()
                && let Ok(mut jobs) = t.jobs.lock()
                && let Some(j) = jobs.get_mut(&id)
            {
                if j.state == JobState::Running {
                    j.state = JobState::Exited(status.and_then(|s| s.code()));
                }
                j.ended.get_or_insert_with(Instant::now);
            }
            let _ = done_tx.send(true);
        });
        Ok(id)
    }

    /// Stops a job's whole process group.
    pub fn kill(&self, id: u32) -> Result<String, String> {
        let mut jobs = self.jobs.lock().map_err(|_| "job table poisoned")?;
        let j = jobs.get_mut(&id).ok_or_else(|| format!("no job {id}"))?;
        if j.state != JobState::Running {
            return Ok(format!("Job {id} already {}.", j.state.label()));
        }
        if let Some(pid) = j.pid {
            kill_group(pid);
        }
        j.state = JobState::Killed;
        j.ended = Some(Instant::now());
        Ok(format!("Stopped job {id} ({}).", j.command))
    }

    /// Waits until the job ends, the timeout passes or `abort` fires.
    /// Returns whether the job has ended.
    pub async fn wait(
        &self,
        id: u32,
        timeout: Duration,
        abort: &AbortSignal,
    ) -> Result<bool, String> {
        let mut done = {
            let jobs = self.jobs.lock().map_err(|_| "job table poisoned")?;
            jobs.get(&id)
                .ok_or_else(|| format!("no job {id}"))?
                .done
                .clone()
        };
        if *done.borrow() {
            return Ok(true);
        }
        tokio::select! {
            r = done.wait_for(|d| *d) => Ok(r.is_ok()),
            () = tokio::time::sleep(timeout) => Ok(false),
            () = abort.cancelled() => Ok(false),
        }
    }

    /// Output of a job: everything kept (`all`), or what is new since the
    /// last read. Marks it as read.
    pub fn output(&self, id: u32, all: bool) -> Result<(String, JobState, bool), String> {
        let mut jobs = self.jobs.lock().map_err(|_| "job table poisoned")?;
        let j = jobs.get_mut(&id).ok_or_else(|| format!("no job {id}"))?;
        let from = if all {
            0
        } else {
            j.read_to.max(j.dropped) - j.dropped
        };
        let lost = !all && j.read_to < j.dropped;
        let text = String::from_utf8_lossy(&j.output[from.min(j.output.len())..]).into_owned();
        j.read_to = j.total;
        Ok((text, j.state, lost || (all && j.dropped > 0)))
    }
}

pub struct JobsTool;

impl Tool for JobsTool {
    fn name(&self) -> &'static str {
        "jobs"
    }

    fn description(&self) -> String {
        format!(
            "Manage background commands started with bash background=true. action list: all jobs with state and runtime. \
             action output: the job's new output since you last read it (all=true for everything kept, up to 1 MB). action \
             wait: wait up to timeout seconds (default 30, max {MAX_WAIT_SECS}) for the job to finish, then return its new \
             output. action kill: stop the job and everything it started. Jobs keep running between turns and are stopped \
             when the session ends."
        )
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "output", "wait", "kill"]},
                "id": {"type": "integer", "description": "Job id (for output, wait and kill)"},
                "all": {"type": "boolean", "description": "output/wait: return all kept output, not only new output"},
                "timeout": {"type": "integer", "minimum": 1, "description": "wait: seconds (default 30)"}
            },
            "required": ["action"]
        })
    }

    fn kind(&self) -> ToolKind {
        // Reading output changes nothing; kill only stops a job the agent
        // itself started. Starting jobs goes through bash and its gate.
        ToolKind::Internal
    }

    fn summary(&self, args: &Value) -> String {
        let action = arg_str(args, "action").unwrap_or("list");
        match arg_u64(args, "id") {
            Some(id) => format!("{action} {id}"),
            None => action.to_string(),
        }
    }

    fn parallel_safe(&self, args: &Value, _mode: Mode) -> bool {
        matches!(arg_str(args, "action"), Some("list" | "output"))
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
        abort: &'a AbortSignal,
        _p: Progress<'a>,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let table = &ctx.jobs;
            let action = arg_str(&args, "action").unwrap_or("list");
            let id = arg_u64(&args, "id").map(|n| n.min(u64::from(u32::MAX)) as u32);
            let all = args["all"].as_bool().unwrap_or(false);
            let need_id =
                || id.ok_or_else(|| format!("{action} needs an id; use action list to see jobs"));
            let result = match action {
                "list" => {
                    let list = table.list();
                    if list.is_empty() {
                        return ToolOutput::text("No background jobs.")
                            .with_details(json!({"jobs": []}));
                    }
                    let lines: Vec<String> = list
                        .iter()
                        .map(|j| {
                            format!(
                                "  {:>3}  {:<22} {:>5}s  {}",
                                j.id,
                                j.state,
                                j.seconds,
                                clip_line(&j.command, 100)
                            )
                        })
                        .collect();
                    return ToolOutput::text(format!("Background jobs:\n{}", lines.join("\n")))
                        .with_details(json!({"jobs": list}));
                }
                "kill" => need_id()
                    .and_then(|id| table.kill(id))
                    .map(ToolOutput::text),
                "output" | "wait" => {
                    let id = match need_id() {
                        Ok(id) => id,
                        Err(e) => return ToolOutput::error(e),
                    };
                    let ended = if action == "wait" {
                        let secs = arg_u64(&args, "timeout")
                            .unwrap_or(30)
                            .clamp(1, MAX_WAIT_SECS);
                        match table.wait(id, Duration::from_secs(secs), abort).await {
                            Ok(e) => Some(e),
                            Err(e) => return ToolOutput::error(e),
                        }
                    } else {
                        None
                    };
                    table.output(id, all).map(|(text, state, lost)| {
                        let text = ctx.redactor.redact(&text);
                        let (tail, cut) = truncate_tail(&text, MAX_OUTPUT_LINES, MAX_OUTPUT_BYTES);
                        let mut msg = format!("Job {id}: {}", state.label());
                        if ended == Some(false) && state == JobState::Running {
                            msg.push_str(" (still running after the wait)");
                        }
                        if cut || lost {
                            msg.push_str("\n[Earlier output was dropped; showing the end.]");
                        }
                        if tail.trim().is_empty() {
                            msg.push_str(if all {
                                "\n(no output)"
                            } else {
                                "\n(no new output)"
                            });
                        } else {
                            msg.push('\n');
                            msg.push_str(tail.trim_end());
                        }
                        ToolOutput::text(msg).with_details(json!({
                            "id": id, "state": state.label(), "running": state == JobState::Running,
                            "exitCode": match state { JobState::Exited(c) => c, _ => None },
                        }))
                    })
                }
                other => Err(format!(
                    "unknown action '{other}' (list, output, wait, kill)"
                )),
            };
            result.unwrap_or_else(ToolOutput::error)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::bash::BashTool;
    use crate::tools::testutil::{TempWs, run};

    async fn jobs(args: Value, ctx: &ToolContext) -> ToolOutput {
        run(&JobsTool, args, ctx).await
    }

    fn job_id(out: &ToolOutput) -> u32 {
        out.details.as_ref().unwrap()["jobId"].as_u64().unwrap() as u32
    }

    #[tokio::test]
    async fn background_jobs_stream_output_and_report_exit() {
        let ws = TempWs::new("jobs");
        let ctx = ws.ctx();
        let start = Instant::now();
        let out = run(
            &BashTool,
            json!({"command": "echo first; sleep 0.4; echo second; exit 3", "background": true}),
            &ctx,
        )
        .await;
        assert!(!out.is_error, "{}", out.text_content());
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "background returns at once"
        );
        let id = job_id(&out);
        assert!(out.text_content().contains(&format!("job {id}")));
        tokio::time::sleep(Duration::from_millis(150)).await;
        let first = jobs(json!({"action": "output", "id": id}), &ctx).await;
        assert!(first.text_content().contains("running") && first.text_content().contains("first"));
        let done = jobs(json!({"action": "wait", "id": id, "timeout": 5}), &ctx).await;
        let t = done.text_content();
        assert!(t.contains("exited 3"), "{t}");
        assert!(
            t.contains("second") && !t.contains("first"),
            "only new output: {t}"
        );
        let again = jobs(json!({"action": "output", "id": id}), &ctx).await;
        assert!(again.text_content().contains("(no new output)"));
        let everything = jobs(json!({"action": "output", "id": id, "all": true}), &ctx).await;
        assert!(everything.text_content().contains("first\nsecond"));
        let list = jobs(json!({"action": "list"}), &ctx).await;
        assert!(list.text_content().contains("exited 3"));
        assert_eq!(list.details.unwrap()["jobs"][0]["exitCode"], 3);
    }

    #[tokio::test]
    async fn kill_stops_the_process_group_and_drop_cleans_up() {
        let ws = TempWs::new("jobs-kill");
        let ctx = ws.ctx();
        let marker = ws.root.join("child-alive");
        let m = marker.to_string_lossy().replace('\\', "/");
        let out = run(
            &BashTool,
            json!({"command": format!("(sleep 1; touch '{m}') & sleep 30"), "background": true}),
            &ctx,
        )
        .await;
        let id = job_id(&out);
        let k = jobs(json!({"action": "kill", "id": id}), &ctx).await;
        assert!(
            k.text_content().contains("Stopped job"),
            "{}",
            k.text_content()
        );
        let w = jobs(json!({"action": "wait", "id": id, "timeout": 5}), &ctx).await;
        assert!(w.text_content().contains("killed"), "{}", w.text_content());
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            !marker.exists(),
            "the job's child was killed with its group"
        );

        // Dropping the table (end of session) kills running jobs.
        let marker2 = ws.root.join("child2-alive");
        let m2 = marker2.to_string_lossy().replace('\\', "/");
        let mut ctx2 = ws.ctx();
        ctx2.jobs = JobTable::new();
        run(
            &BashTool,
            json!({"command": format!("sleep 1; touch '{m2}'"), "background": true}),
            &ctx2,
        )
        .await;
        drop(ctx2);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker2.exists(), "dropping the session stopped the job");
    }

    #[tokio::test]
    async fn limits_errors_and_redaction() {
        let ws = TempWs::new("jobs-limits");
        let mut ctx = ws.ctx();
        ctx.extra_env = Arc::new(vec![("OHMYFAVE_TEST_JOB_SECRET".into(), "nope".into())]);
        ctx.secret_env = Arc::new(vec!["OHMYFAVE_TEST_JOB_SECRET".into()]);
        let out = run(
            &BashTool,
            json!({"command": "echo v=${OHMYFAVE_TEST_JOB_SECRET:-unset} sk-ant-api03-abcdefghijklmnop", "background": true}),
            &ctx,
        )
        .await;
        let id = job_id(&out);
        let w = jobs(json!({"action": "wait", "id": id}), &ctx).await;
        let t = w.text_content();
        assert!(t.contains("v=unset"), "{t}");
        assert!(!t.contains("abcdefghijklmnop"), "{t}");
        for i in 0..MAX_RUNNING_JOBS {
            let o = run(
                &BashTool,
                json!({"command": "sleep 20", "background": true}),
                &ctx,
            )
            .await;
            assert!(!o.is_error, "job {i}: {}", o.text_content());
        }
        let full = run(
            &BashTool,
            json!({"command": "sleep 20", "background": true}),
            &ctx,
        )
        .await;
        assert!(full.is_error && full.text_content().contains("already running"));
        assert!(
            jobs(json!({"action": "output"}), &ctx)
                .await
                .text_content()
                .contains("needs an id")
        );
        assert!(
            jobs(json!({"action": "kill", "id": 999}), &ctx)
                .await
                .text_content()
                .contains("no job 999")
        );
        assert!(jobs(json!({"action": "nope"}), &ctx).await.is_error);
        assert!(JobsTool.parallel_safe(&json!({"action": "list"}), Mode::Ask));
        assert!(!JobsTool.parallel_safe(&json!({"action": "kill"}), Mode::Ask));
        assert_eq!(ctx.jobs.running(), MAX_RUNNING_JOBS);
    }
}
