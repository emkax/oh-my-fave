//! Interactive mode. This first version is a line-based REPL with
//! streaming output and y/a/n approvals; the full-screen ratatui UI
//! builds on the same runtime calls.

use std::io::Write;
use std::process::ExitCode;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::abort::AbortSignal;
use crate::agent::{AgentEvent, Approval, ApprovalSender};
use crate::provider::StreamEvent;
use crate::runtime::{CommandResult, Runtime};
use crate::types::Content;

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const CYAN: &str = "\x1b[36m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const RESET: &str = "\x1b[0m";

fn banner(rt: &Runtime) {
    println!(
        "{BOLD}{CYAN}OhMyFAVE agent{RESET} {DIM}v{} · {}/{} · mode {} · {}{RESET}",
        crate::VERSION,
        rt.model.provider,
        rt.model.id,
        rt.mode().as_str(),
        rt.cwd.display()
    );
    println!("{DIM}Type a request. /help for commands, /quit to exit.{RESET}");
}

pub async fn run_interactive(mut rt: Runtime, first: Option<String>) -> ExitCode {
    banner(&rt);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut pending = first;
    loop {
        let input = match pending.take() {
            Some(p) => p,
            None => {
                print!("{BOLD}› {RESET}");
                let _ = std::io::stdout().flush();
                match lines.next_line().await {
                    Ok(Some(l)) => l,
                    _ => break,
                }
            }
        };
        let input = input.trim().to_string();
        if input.is_empty() {
            continue;
        }
        let prompt = if rt.is_builtin_command(&input) {
            match rt.run_command(&input, &AbortSignal::new()).await {
                Ok(CommandResult::Info(t)) => {
                    println!("{t}");
                    continue;
                }
                Ok(CommandResult::Quit) => break,
                Ok(CommandResult::Clear) => {
                    print!("\x1b[2J\x1b[H");
                    banner(&rt);
                    continue;
                }
                Ok(CommandResult::Prompt(p)) => p,
                Err(e) => {
                    println!("{RED}{e}{RESET}");
                    continue;
                }
            }
        } else {
            input
        };
        let (etx, mut erx) = mpsc::unbounded_channel::<AgentEvent>();
        let (atx, mut arx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
        let abort = AbortSignal::new();
        let ctrl_c = abort.clone();
        let sig = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                ctrl_c.abort();
            }
        });
        let printer = tokio::spawn(async move {
            while let Some(e) = erx.recv().await {
                match e {
                    AgentEvent::Stream {
                        event: StreamEvent::TextDelta { delta, .. },
                        ..
                    } => {
                        print!("{delta}");
                        let _ = std::io::stdout().flush();
                    }
                    AgentEvent::Stream {
                        event: StreamEvent::TextEnd { .. },
                        ..
                    } => println!(),
                    AgentEvent::ToolExecutionStart { call, summary } => {
                        println!("{CYAN}● {}{RESET} {DIM}{summary}{RESET}", call.name)
                    }
                    AgentEvent::ToolExecutionEnd { result, .. } => {
                        let first = result
                            .text()
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect::<String>();
                        let color = if result.is_error { RED } else { GREEN };
                        println!("  {color}⎿ {first}{RESET}");
                    }
                    AgentEvent::PermissionRequest {
                        call,
                        summary,
                        reason,
                        preview,
                        suggested_rule,
                        ..
                    } => {
                        println!(
                            "{YELLOW}? {} {summary}{RESET} {DIM}({reason}){RESET}",
                            call.name
                        );
                        if let Some(p) = preview {
                            for l in p.lines().take(40) {
                                let c = if l.starts_with('+') {
                                    GREEN
                                } else if l.starts_with('-') {
                                    RED
                                } else {
                                    DIM
                                };
                                println!("  {c}{l}{RESET}");
                            }
                        }
                        print!(
                            "{YELLOW}  allow? [y]es / [a]lways ({suggested_rule}) / [n]o: {RESET}"
                        );
                        let _ = std::io::stdout().flush();
                    }
                    AgentEvent::AutoRetryStart {
                        attempt,
                        delay_ms,
                        error,
                        ..
                    } => println!("{DIM}retry {attempt} in {delay_ms} ms: {error}{RESET}"),
                    AgentEvent::AutoCompactionEnd { tokens_before, .. } => {
                        println!("{DIM}compacted {tokens_before} tokens{RESET}")
                    }
                    AgentEvent::Notice { message, .. } => println!("{YELLOW}{message}{RESET}"),
                    AgentEvent::AgentEnd { error: Some(e), .. } => {
                        println!("{RED}error: {e}{RESET}")
                    }
                    _ => {}
                }
            }
        });
        let out = {
            let run = rt.prompt(vec![Content::text(prompt)], &etx, &atx, &abort);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    out = &mut run => break out,
                    Some((_, reply)) = arx.recv() => {
                        let answer = lines.next_line().await.ok().flatten().unwrap_or_default();
                        let a = match answer.trim().to_ascii_lowercase().as_str() {
                            "y" | "yes" => Approval::Once,
                            "a" | "always" => Approval::Always,
                            _ => Approval::Deny,
                        };
                        let _ = reply.send(a);
                    }
                }
            }
        };
        drop(etx);
        let _ = printer.await;
        sig.abort();
        println!(
            "{DIM}── {} turns · {} in / {} out tokens · ${:.4}{}{RESET}",
            out.turns,
            out.usage.input,
            out.usage.output,
            out.usage.cost.total,
            if out.aborted { " · aborted" } else { "" }
        );
    }
    ExitCode::SUCCESS
}
