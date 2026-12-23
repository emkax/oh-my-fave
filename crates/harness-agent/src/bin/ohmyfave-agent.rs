//! `ohmyfave-agent`: the native OhMyFAVE coding agent.
//!
//!   ohmyfave-agent                         interactive terminal UI
//!   ohmyfave-agent -p "fix the tests"      run once, print the final reply
//!   ohmyfave-agent --mode json "..."       run once, stream JSONL events
//!   ohmyfave-agent --mode rpc              Pi-compatible JSONL RPC on stdin/stdout

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use harness_agent::agent::{AgentEvent, Approval, auto_approver};
use harness_agent::rpc::{RpcApprovals, serve};
use harness_agent::runtime::{Runtime, RuntimeOptions};
use harness_agent::{AbortSignal, Content, Mode, ThinkingLevel};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputMode {
    Text,
    Json,
    Rpc,
}

#[derive(Debug, Parser)]
#[command(
    name = "ohmyfave-agent",
    version,
    about = "OhMyFAVE native coding agent (Rust rewrite of the Pi coding agent)"
)]
struct Cli {
    /// Prompt words; several are joined with spaces. `@path` includes a file.
    #[arg(trailing_var_arg = true)]
    prompt: Vec<String>,

    /// Run the prompt once, print the final reply and exit.
    #[arg(short = 'p', long)]
    print: bool,

    /// Output interface: text (default), json (JSONL events) or rpc (JSONL commands on stdin).
    #[arg(long, value_enum)]
    mode: Option<OutputMode>,

    /// Model: provider/id, an id, or a fuzzy name. A `:level` suffix sets thinking.
    #[arg(short = 'm', long)]
    model: Option<String>,

    /// Restrict --model lookup to this provider.
    #[arg(long)]
    provider: Option<String>,

    /// Thinking level: off, minimal, low, medium, high, xhigh.
    #[arg(long)]
    thinking: Option<String>,

    /// Permission mode: plan, ask, auto-edit, yolo.
    #[arg(long = "permission-mode", alias = "permissions")]
    permission_mode: Option<String>,

    /// Restrict writes to an OhMyFAVE role (back-end, front-end, testing, ...).
    #[arg(long)]
    role: Option<String>,

    /// Always allow calls matching a rule, e.g. "bash(cargo test*)". Repeatable.
    #[arg(long = "allow")]
    allow: Vec<String>,

    /// In print/json/rpc mode, approve tool calls that need approval (hard denies still apply).
    #[arg(long)]
    approve_tools: bool,

    /// Continue the most recent session for this folder.
    #[arg(short = 'c', long = "continue")]
    continue_last: bool,

    /// Open a session file or a session id prefix.
    #[arg(long)]
    session: Option<String>,

    /// Do not save the session.
    #[arg(long)]
    no_session: bool,

    /// Store sessions in this folder.
    #[arg(long)]
    session_dir: Option<PathBuf>,

    /// Configuration folder (default: $OHMYFAVE_AGENT_DIR or ~/.ohmyfave/agent).
    #[arg(long)]
    agent_dir: Option<PathBuf>,

    /// Working directory (default: current directory).
    #[arg(long = "cwd", alias = "dir")]
    cwd: Option<PathBuf>,

    /// Only expose these tools, comma separated (read,grep,find,ls,...).
    #[arg(short = 't', long, value_delimiter = ',')]
    tools: Option<Vec<String>>,

    /// Disable all built-in tools.
    #[arg(long = "no-builtin-tools", alias = "no-tools")]
    no_builtin_tools: bool,

    /// Replace the system prompt with this text or file.
    #[arg(long)]
    system_prompt: Option<String>,

    /// Append this text or file to the system prompt.
    #[arg(long)]
    append_system_prompt: Option<String>,

    /// Skip AGENTS.md / CLAUDE.md discovery.
    #[arg(long)]
    no_context_files: bool,

    /// Skip skills.
    #[arg(long)]
    no_skills: bool,

    /// Skip prompt templates.
    #[arg(long)]
    no_prompt_templates: bool,

    /// Ignore project-local .ohmyfave/ settings and resources (Pi's --no-approve).
    #[arg(long = "no-approve")]
    no_approve: bool,

    /// List models and exit.
    #[arg(long)]
    list_models: bool,

    /// List configured and built-in providers with connection status and exit.
    #[arg(long)]
    list_providers: bool,

    /// Connect a provider interactively (or pass a provider name) and exit.
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    login: Option<String>,

    /// Disconnect a saved provider (or `all`) and exit.
    #[arg(long)]
    logout: Option<String>,

    /// Import provider credentials from local CLIs (Pi, OpenCode, Command Code, Codex, Copilot) and exit.
    #[arg(long)]
    import_auth: bool,

    /// Accepted for Pi compatibility; this agent makes no background network calls.
    #[arg(long, hide = true)]
    offline: bool,
    /// Accepted for Pi compatibility (extensions are not supported).
    #[arg(long, hide = true)]
    no_extensions: bool,
    /// Accepted for Pi compatibility (themes are built in).
    #[arg(long, hide = true)]
    no_themes: bool,
}

fn text_or_file(v: Option<String>) -> Option<String> {
    v.map(|s| match std::fs::read_to_string(&s) {
        Ok(t) if std::path::Path::new(&s).is_file() => t,
        _ => s,
    })
}

/// Joins prompt words and expands `@path` into the file's content.
fn build_prompt(words: &[String], cwd: &std::path::Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for w in words {
        if let Some(p) = w.strip_prefix('@').filter(|p| !p.is_empty()) {
            let path = cwd.join(p);
            let body = std::fs::read_to_string(&path).map_err(|e| format!("@{p}: {e}"))?;
            parts.push(format!("<file path=\"{p}\">\n{body}\n</file>"));
        } else {
            parts.push(w.clone());
        }
    }
    Ok(parts.join(" "))
}

fn options(cli: &Cli, cwd: PathBuf) -> Result<RuntimeOptions, String> {
    let (model, suffix_thinking) = match &cli.model {
        Some(m) => {
            let (spec, level) = match m.rsplit_once(':') {
                Some((a, b)) if ThinkingLevel::parse(b).is_ok() => {
                    (a.to_string(), Some(b.to_string()))
                }
                _ => (m.clone(), None),
            };
            let spec = match &cli.provider {
                Some(p) if !spec.contains('/') => format!("{p}/{spec}"),
                _ => spec,
            };
            (Some(spec), level)
        }
        None => (None, None),
    };
    let thinking = cli
        .thinking
        .clone()
        .or(suffix_thinking)
        .map(|t| ThinkingLevel::parse(&t))
        .transpose()
        .map_err(|e| e.to_string())?;
    let mode = cli
        .permission_mode
        .as_deref()
        .map(Mode::parse)
        .transpose()
        .map_err(|e| e.to_string())?;
    let session_path = match &cli.session {
        Some(s) if std::path::Path::new(s).is_file() => Some(PathBuf::from(s)),
        Some(id) => {
            let agent_dir = cli
                .agent_dir
                .clone()
                .unwrap_or_else(harness_agent::settings::agent_dir);
            let dir = cli
                .session_dir
                .clone()
                .unwrap_or_else(|| harness_agent::session::sessions_dir(&agent_dir, &cwd));
            let found = harness_agent::session::list_sessions(&dir)
                .into_iter()
                .find(|x| x.id.starts_with(id.as_str()));
            Some(
                found
                    .ok_or_else(|| format!("no session matching '{id}' in {}", dir.display()))?
                    .path,
            )
        }
        None => None,
    };
    let tools = if cli.no_builtin_tools {
        Some(Vec::new())
    } else {
        cli.tools.clone()
    };
    Ok(RuntimeOptions {
        cwd,
        agent_dir: cli.agent_dir.clone().or_else(|| {
            std::env::var_os("PI_CODING_AGENT_DIR")
                .filter(|_| std::env::var_os("OHMYFAVE_AGENT_DIR").is_none())
                .map(PathBuf::from)
        }),
        model,
        thinking,
        mode,
        role: cli.role.clone(),
        no_session: cli.no_session,
        continue_last: cli.continue_last,
        session_path,
        system_prompt: text_or_file(cli.system_prompt.clone()),
        append_system_prompt: text_or_file(cli.append_system_prompt.clone()),
        tools,
        allow_rules: cli.allow.clone(),
        provider_override: None,
        no_context_files: cli.no_context_files,
        session_dir: cli
            .session_dir
            .clone()
            .or_else(|| std::env::var_os("PI_CODING_AGENT_SESSION_DIR").map(PathBuf::from)),
        no_project_config: cli.no_approve,
        no_resources: cli.no_skills && cli.no_prompt_templates,
    })
}

/// Runs one prompt headlessly. JSON mode streams every event; text mode prints the final reply.
async fn run_once(mut rt: Runtime, prompt: String, json: bool, approve: bool) -> ExitCode {
    let (etx, mut erx) = mpsc::unbounded_channel::<AgentEvent>();
    let (atx, _task) = auto_approver(if approve {
        Approval::Once
    } else {
        Approval::Deny
    });
    let abort = AbortSignal::new();
    let ctrl_c = abort.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c.abort();
        }
    });
    let printer = tokio::spawn(async move {
        let mut denied = 0usize;
        while let Some(e) = erx.recv().await {
            if json {
                println!("{}", e.to_json());
            } else {
                match &e {
                    AgentEvent::ToolExecutionStart { call, summary } => {
                        eprintln!("· {} {summary}", call.name)
                    }
                    AgentEvent::PermissionRequest { call, reason, .. } => {
                        denied += 1;
                        eprintln!(
                            "! {} needs approval ({reason}); rerun with --approve-tools or a wider --permission-mode",
                            call.name
                        );
                    }
                    AgentEvent::AutoRetryStart {
                        attempt,
                        delay_ms,
                        error,
                        ..
                    } => eprintln!("… retry {attempt} in {delay_ms} ms: {error}"),
                    AgentEvent::AutoCompactionEnd { tokens_before, .. } => {
                        eprintln!("… compacted {tokens_before} tokens")
                    }
                    AgentEvent::Notice { message, .. } => eprintln!("! {message}"),
                    AgentEvent::Verification {
                        status,
                        round,
                        summary,
                    } => {
                        eprintln!(
                            "✓ verification {} (round {round}): {summary}",
                            status.as_str()
                        )
                    }
                    _ => {}
                }
            }
        }
        denied
    });
    if json && let Some(p) = rt.session_path() {
        let header = rt
            .session
            .lock()
            .ok()
            .map(|s| serde_json::to_value(&s.header).unwrap_or_default());
        if let Some(h) = header {
            println!("{h}");
        }
        let _ = p;
    }
    let out = rt
        .prompt(vec![Content::text(prompt)], &etx, &atx, &abort)
        .await;
    drop(etx);
    let _ = printer.await;
    if !json && let Some(text) = rt.last_assistant_text().filter(|_| out.error.is_none()) {
        println!("{}", text.trim_end());
    }
    let failed_verification = out
        .completion
        .as_ref()
        .is_some_and(|c| c.status == harness_agent::agent::CompletionStatus::Failed);
    match (&out.error, out.aborted) {
        (_, true) => ExitCode::from(130),
        (Some(e), _) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
        // The change was made but still fails verification.
        _ if failed_verification => ExitCode::from(2),
        _ => ExitCode::SUCCESS,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let cwd = match cli.cwd.clone().map_or_else(std::env::current_dir, Ok) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: cannot determine working directory: {e}");
            return ExitCode::from(2);
        }
    };
    let opts = match options(&cli, cwd.clone()) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let rt = match Runtime::new(opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };

    if cli.list_models {
        for m in rt.registry.models() {
            println!(
                "{}/{}\t{}\t{}k ctx{}",
                m.provider,
                m.id,
                m.name,
                m.context_window / 1000,
                if m.reasoning { "\treasoning" } else { "" }
            );
        }
        return ExitCode::SUCCESS;
    }

    if cli.list_providers {
        let statuses = harness_agent::auth::provider_statuses(&rt.registry, &rt.agent_dir);
        println!(
            "{}",
            harness_agent::auth::format_provider_status_table(&statuses)
        );
        return ExitCode::SUCCESS;
    }

    if cli.import_auth {
        let home = harness_agent::settings::home_dir();
        match harness_agent::auth::import_external_credentials(
            &home,
            &rt.agent_dir,
            &rt.registry,
            None,
        ) {
            Ok(report) => {
                if report.imported.is_empty() {
                    println!("No external CLI credentials found to import.");
                } else {
                    for c in &report.imported {
                        println!(
                            "Imported {} ({}) from {}",
                            c.provider, c.masked_key, c.source_name
                        );
                    }
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(1);
            }
        }
    }

    if let Some(target) = &cli.logout {
        let mut rt = rt;
        let cmd = if target.is_empty() {
            "/logout".to_string()
        } else {
            format!("/logout {target}")
        };
        return match rt.run_command(&cmd, &AbortSignal::new()).await {
            Ok(harness_agent::runtime::CommandResult::Info(s)) => {
                println!("{s}");
                ExitCode::SUCCESS
            }
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        };
    }

    if let Some(target) = &cli.login {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            let initial = if target.is_empty() {
                "/login".to_string()
            } else {
                format!("/login {target}")
            };
            return harness_agent::tui::run_interactive(rt, Some(initial)).await;
        }
        let mut rt = rt;
        let cmd = if target.is_empty() {
            "/login".to_string()
        } else {
            format!("/login {target}")
        };
        return match rt.run_command(&cmd, &AbortSignal::new()).await {
            Ok(harness_agent::runtime::CommandResult::Info(s)) => {
                println!("{s}");
                ExitCode::SUCCESS
            }
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        };
    }

    match cli.mode {
        Some(OutputMode::Rpc) => {
            let approvals = if cli.approve_tools {
                RpcApprovals::Auto
            } else {
                RpcApprovals::Ask
            };
            serve(rt, tokio::io::stdin(), tokio::io::stdout(), approvals).await;
            return ExitCode::SUCCESS;
        }
        Some(OutputMode::Json) => {}
        _ => {}
    }

    let mut prompt = match build_prompt(&cli.prompt, &cwd) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let stdin_is_tty = std::io::stdin().is_terminal();
    if !stdin_is_tty {
        let mut piped = String::new();
        if std::io::stdin().read_to_string(&mut piped).is_ok() && !piped.trim().is_empty() {
            prompt = if prompt.is_empty() {
                piped
            } else {
                format!("{piped}\n\n{prompt}")
            };
        }
    }
    let json = cli.mode == Some(OutputMode::Json);
    let interactive = !cli.print && !json && stdin_is_tty && std::io::stdout().is_terminal();
    if interactive {
        return harness_agent::tui::run_interactive(rt, (!prompt.is_empty()).then_some(prompt))
            .await;
    }
    if prompt.trim().is_empty() {
        eprintln!("error: no prompt given (pass text, @file, or pipe stdin)");
        return ExitCode::from(2);
    }
    run_once(rt, prompt, json, cli.approve_tools).await
}
