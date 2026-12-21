//! RPC mode: Pi's JSONL protocol on stdin/stdout, so existing Pi clients
//! (including `harness-pi::PiRpcClient`) can drive this agent unchanged.
//!
//! - One JSON object per line in each direction, split only on `\n`
//!   (U+2028/U+2029 inside strings are not record boundaries).
//! - Commands carry an optional `id`; the matching `response` repeats it.
//! - Session events (`agent_start` … `agent_settled`) stream without ids.
//! - `prompt` responds with `{"disposition": "started" | "queued" | "handled"}`
//!   as soon as the prompt is accepted; the run continues asynchronously.
//! - Permission requests become `extension_ui_request` (`method: "confirm"`)
//!   records; the client answers with `extension_ui_response`. The approval
//!   policy can instead be fixed with `--approve-tools` (auto) or left to
//!   the permission mode, in which case unanswered asks are denied.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc};

use crate::abort::AbortSignal;
use crate::agent::{AgentEvent, Approval, ApprovalSender};
use crate::model::ThinkingLevel;
use crate::runtime::{CommandResult, Runtime};
use crate::settings::QueueMode;
use crate::tools::bash::run_command;
use crate::types::Content;

/// What to do with permission requests in RPC mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcApprovals {
    /// Forward to the client as `extension_ui_request` confirm dialogs.
    Ask,
    /// Approve every request (the permission mode still hard-denies).
    Auto,
    /// Deny every request.
    Deny,
}

type Writer = Arc<Mutex<Box<dyn AsyncWrite + Send + Unpin>>>;

async fn write_line(out: &Writer, v: &Value) {
    let mut line = serde_json::to_vec(v).unwrap_or_default();
    line.push(b'\n');
    let mut w = out.lock().await;
    let _ = w.write_all(&line).await;
    let _ = w.flush().await;
}

fn response(id: &Option<Value>, command: &str, result: Result<Option<Value>, String>) -> Value {
    let mut r = match result {
        Ok(data) => {
            let mut r = json!({"type": "response", "command": command, "success": true});
            if let Some(d) = data {
                r["data"] = d;
            }
            r
        }
        Err(e) => json!({"type": "response", "command": command, "success": false, "error": e}),
    };
    if let Some(id) = id {
        r["id"] = id.clone();
    }
    r
}

fn text_and_images(cmd: &Value) -> Vec<Content> {
    let mut content = vec![Content::text(cmd["message"].as_str().unwrap_or(""))];
    if let Some(imgs) = cmd["images"].as_array() {
        for img in imgs {
            if let (Some(data), Some(mime)) = (img["data"].as_str(), img["mimeType"].as_str()) {
                content.push(Content::Image {
                    data: data.into(),
                    mime_type: mime.into(),
                });
            }
        }
    }
    content
}

fn state_json(rt: &Runtime, running: bool, compacting: bool) -> Value {
    let (steer, follow) = rt.queues.snapshot();
    let mut v = json!({
        "model": rt.model,
        "thinkingLevel": rt.thinking.as_str(),
        "isStreaming": running,
        "isCompacting": compacting,
        "steeringMode": rt.settings.steering_mode.as_str(),
        "followUpMode": rt.settings.follow_up_mode.as_str(),
        "sessionFile": rt.session_path(),
        "sessionId": rt.session_id(),
        "autoCompactionEnabled": rt.auto_compaction,
        "messageCount": rt.display_messages().len(),
        "pendingMessageCount": steer.len() + follow.len(),
        "permissionMode": rt.mode().as_str(),
        "role": rt.gate.role.as_ref().map(|r| r.name.clone()),
    });
    if let Some(name) = rt.session.lock().ok().and_then(|s| s.name()) {
        v["sessionName"] = json!(name);
    }
    v
}

struct Shared {
    rt: Mutex<Runtime>,
    /// Cloned out of the runtime so commands work while a run holds `rt`.
    queues: Arc<crate::agent::Queues>,
    session: Arc<std::sync::Mutex<crate::session::Session>>,
    /// Last state snapshot taken outside a run, for `get_state` during one.
    snapshot: Mutex<Value>,
    out: Writer,
    /// Abort signal of the run in progress, if any.
    current: Mutex<Option<AbortSignal>>,
    running: std::sync::atomic::AtomicBool,
    pending_ui: Mutex<HashMap<String, ApprovalSender>>,
    approvals: RpcApprovals,
    bash_abort: Mutex<Option<AbortSignal>>,
}

/// Runs the RPC loop until stdin closes. Returns when the last run settles.
pub async fn serve<R, W>(rt: Runtime, input: R, output: W, approvals: RpcApprovals)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let queues = rt.queues.clone();
    let session = rt.session.clone();
    let snapshot = state_json(&rt, false, false);
    let shared = Arc::new(Shared {
        rt: Mutex::new(rt),
        queues,
        session,
        snapshot: Mutex::new(snapshot),
        out: Arc::new(Mutex::new(Box::new(output))),
        current: Mutex::new(None),
        running: std::sync::atomic::AtomicBool::new(false),
        pending_ui: Mutex::new(HashMap::new()),
        approvals,
        bash_abort: Mutex::new(None),
    });
    let mut reader = BufReader::new(input);
    let mut buf = Vec::new();
    let mut tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            continue;
        }
        let cmd: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                write_line(&shared.out, &json!({"type": "response", "command": "parse", "success": false, "error": format!("Failed to parse command: {e}")})).await;
                continue;
            }
        };
        if let Some(t) = handle(shared.clone(), cmd).await {
            tasks.push(t);
        }
        tasks.retain(|t| !t.is_finished());
    }
    // stdin closed: let any running prompt finish so the client sees agent_settled.
    for t in tasks {
        let _ = t.await;
    }
}

async fn handle(sh: Arc<Shared>, cmd: Value) -> Option<tokio::task::JoinHandle<()>> {
    let id = cmd.get("id").cloned();
    let kind = cmd["type"].as_str().unwrap_or("").to_string();
    let running = sh.running.load(std::sync::atomic::Ordering::SeqCst);
    let reply = |r: Result<Option<Value>, String>| response(&id, &kind, r);

    const IDLE_ONLY: &[&str] = &[
        "set_model",
        "cycle_model",
        "set_thinking_level",
        "cycle_thinking_level",
        "set_steering_mode",
        "set_follow_up_mode",
        "new_session",
        "switch_session",
        "fork",
        "clone",
        "export_html",
        "export_markdown",
        "set_permission_mode",
        "get_available_models",
        "get_available_thinking_levels",
        "get_providers",
        "set_provider_auth",
        "logout_provider",
        "import_provider_auth",
        "test_provider",
        "get_commands",
        "get_last_assistant_text",
        "bash",
        "set_auto_compaction",
        "set_auto_retry",
        "compact",
    ];
    if running && IDLE_ONLY.contains(&kind.as_str()) {
        write_line(&sh.out, &reply(Err(format!("{kind} is not available while the agent is running; send abort first or wait for agent_settled")))).await;
        return None;
    }
    match kind.as_str() {
        "extension_ui_response" => {
            let ui_id = cmd["id"].as_str().unwrap_or("").to_string();
            if let Some(tx) = sh.pending_ui.lock().await.remove(&ui_id) {
                let approved = cmd["confirmed"].as_bool().unwrap_or(false)
                    || cmd["value"]
                        .as_str()
                        .is_some_and(|v| v.starts_with("Allow"));
                let always = cmd["value"].as_str().is_some_and(|v| v.contains("always"));
                let _ = tx.send(match (approved, always) {
                    (true, true) => Approval::Always,
                    (true, false) => Approval::Once,
                    _ => Approval::Deny,
                });
            }
            None
        }
        "prompt" => {
            let message = cmd["message"].as_str().unwrap_or("").to_string();
            if running {
                return match cmd["streamingBehavior"].as_str() {
                    Some("steer") => {
                        sh.queues
                            .steering
                            .lock()
                            .map(|mut q| q.push_back(message.clone()))
                            .ok();
                        write_line(&sh.out, &reply(Ok(Some(json!({"disposition": "queued"})))))
                            .await;
                        emit_queue(&sh).await;
                        None
                    }
                    Some("followUp") => {
                        sh.queues
                            .follow_up
                            .lock()
                            .map(|mut q| q.push_back(message.clone()))
                            .ok();
                        write_line(&sh.out, &reply(Ok(Some(json!({"disposition": "queued"})))))
                            .await;
                        emit_queue(&sh).await;
                        None
                    }
                    _ => {
                        write_line(&sh.out, &reply(Err("agent is already streaming; set streamingBehavior to \"steer\" or \"followUp\"".into()))).await;
                        None
                    }
                };
            }
            // Built-in slash commands run immediately and do not start a model run.
            let is_builtin = sh.rt.lock().await.is_builtin_command(&message);
            if is_builtin {
                let abort = AbortSignal::new();
                let res = sh.rt.lock().await.run_command(&message, &abort).await;
                match res {
                    Ok(CommandResult::Prompt(text)) => {
                        write_line(&sh.out, &reply(Ok(Some(json!({"disposition": "started"})))))
                            .await;
                        return Some(start_run(sh.clone(), vec![Content::text(text)]).await);
                    }
                    Ok(r) => {
                        let text = match r {
                            CommandResult::Info(t) => t,
                            _ => String::new(),
                        };
                        write_line(
                            &sh.out,
                            &reply(Ok(Some(json!({"disposition": "handled", "output": text})))),
                        )
                        .await;
                        if !text.is_empty() {
                            write_line(
                                &sh.out,
                                &json!({"type": "notice", "level": "info", "message": text}),
                            )
                            .await;
                        }
                    }
                    Err(e) => write_line(&sh.out, &reply(Err(e.to_string()))).await,
                }
                return None;
            }
            write_line(&sh.out, &reply(Ok(Some(json!({"disposition": "started"}))))).await;
            Some(start_run(sh.clone(), text_and_images(&cmd)).await)
        }
        "steer" | "follow_up" => {
            let raw = cmd["message"].as_str().unwrap_or("").to_string();
            // Expand templates only when the runtime is free; never wait on a running prompt.
            let text = match sh.rt.try_lock() {
                Ok(rt) => rt.expand_input(&raw),
                Err(_) => raw,
            };
            let q = if kind == "steer" {
                &sh.queues.steering
            } else {
                &sh.queues.follow_up
            };
            q.lock().map(|mut q| q.push_back(text)).ok();
            write_line(&sh.out, &reply(Ok(Some(json!({"disposition": "queued"}))))).await;
            emit_queue(&sh).await;
            None
        }
        "abort" => {
            if let Some(a) = sh.current.lock().await.as_ref() {
                a.abort();
            }
            for (_, tx) in sh.pending_ui.lock().await.drain() {
                let _ = tx.send(Approval::Deny);
            }
            // Pi waits for the session to become idle before responding.
            for _ in 0..200 {
                if !sh.running.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            write_line(&sh.out, &reply(Ok(None))).await;
            None
        }
        "clear_queue" => {
            let (s, f) = sh.queues.clear();
            write_line(
                &sh.out,
                &reply(Ok(Some(json!({"steering": s, "followUp": f})))),
            )
            .await;
            None
        }
        "get_state" => {
            let v = match sh.rt.try_lock() {
                Ok(rt) => {
                    let v = state_json(&rt, running, false);
                    *sh.snapshot.lock().await = v.clone();
                    v
                }
                Err(_) => {
                    let mut v = sh.snapshot.lock().await.clone();
                    let (st, fu) = sh.queues.snapshot();
                    v["isStreaming"] = json!(true);
                    v["pendingMessageCount"] = json!(st.len() + fu.len());
                    v["messageCount"] = json!(
                        sh.session
                            .lock()
                            .map(|s| s.all_messages().len())
                            .unwrap_or(0)
                    );
                    v
                }
            };
            write_line(&sh.out, &reply(Ok(Some(v)))).await;
            None
        }
        "get_messages" => {
            let msgs = sh
                .session
                .lock()
                .map(|s| s.all_messages())
                .unwrap_or_default();
            write_line(&sh.out, &reply(Ok(Some(json!({"messages": msgs}))))).await;
            None
        }
        "get_session_stats" => {
            if running {
                write_line(
                    &sh.out,
                    &reply(Err(
                        "session stats are available when the agent is idle".into()
                    )),
                )
                .await;
                return None;
            }
            let v = sh.rt.lock().await.stats_json();
            write_line(&sh.out, &reply(Ok(Some(v)))).await;
            None
        }
        "get_commands" => {
            let cmds: Vec<Value> = sh
                .rt
                .lock()
                .await
                .commands()
                .into_iter()
                .filter(|c| matches!(c.source, "prompt" | "skill"))
                .map(|c| json!({"name": c.name, "description": c.description, "source": c.source, "sourceInfo": {"path": c.path, "source": "local", "scope": "user", "origin": "top-level"}}))
                .collect();
            write_line(&sh.out, &reply(Ok(Some(json!({"commands": cmds}))))).await;
            None
        }
        "get_available_models" => {
            let models = sh.rt.lock().await.registry.models().to_vec();
            write_line(&sh.out, &reply(Ok(Some(json!({"models": models}))))).await;
            None
        }
        "get_providers" => {
            let rt = sh.rt.lock().await;
            let statuses = crate::auth::provider_statuses(&rt.registry, &rt.agent_dir);
            drop(rt);
            write_line(&sh.out, &reply(Ok(Some(json!({"providers": statuses}))))).await;
            None
        }
        "set_provider_auth" => {
            let provider = cmd["provider"].as_str().unwrap_or("").trim().to_string();
            let api_key = cmd["apiKey"]
                .as_str()
                .or_else(|| cmd["key"].as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut rt = sh.rt.lock().await;
            let r = (|| -> Result<Option<Value>, String> {
                if provider.is_empty() || api_key.is_empty() {
                    return Err("provider and apiKey are required".into());
                }
                let p = rt
                    .registry
                    .provider(&provider)
                    .ok_or_else(|| format!("unknown provider '{provider}'"))?
                    .clone();
                let mut store =
                    crate::auth::AuthStore::load(&rt.agent_dir).map_err(|e| e.to_string())?;
                store.set_api_key(&p.name, &api_key, None);
                store.save(&rt.agent_dir).map_err(|e| e.to_string())?;
                let switched = rt
                    .refresh_auth_and_registry(Some(&p.name))
                    .map_err(|e| e.to_string())?;
                Ok(Some(json!({
                    "provider": p.name,
                    "connected": true,
                    "maskedKey": crate::auth::mask_secret(&api_key),
                    "switchedModel": switched,
                })))
            })();
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "logout_provider" => {
            let provider = cmd["provider"].as_str().unwrap_or("").trim().to_string();
            let mut rt = sh.rt.lock().await;
            let r = (|| -> Result<Option<Value>, String> {
                let mut store =
                    crate::auth::AuthStore::load(&rt.agent_dir).map_err(|e| e.to_string())?;
                let removed = if provider == "all" {
                    let n = store.clear_all();
                    n > 0
                } else {
                    let canon = rt
                        .registry
                        .canonical_provider_name(&provider)
                        .unwrap_or(&provider)
                        .to_string();
                    store.remove(&canon) || store.remove(&provider)
                };
                if removed {
                    store.save(&rt.agent_dir).map_err(|e| e.to_string())?;
                    rt.refresh_auth_and_registry(None)
                        .map_err(|e| e.to_string())?;
                }
                Ok(Some(json!({"provider": provider, "removed": removed})))
            })();
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "import_provider_auth" => {
            let filter = cmd["provider"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let mut rt = sh.rt.lock().await;
            let home = crate::settings::home_dir();
            let r = (|| -> Result<Option<Value>, String> {
                let report = crate::auth::import_external_credentials(
                    &home,
                    &rt.agent_dir,
                    &rt.registry,
                    filter.as_deref(),
                )
                .map_err(|e| e.to_string())?;
                let first = report.imported.first().map(|c| c.provider.clone());
                let switched = rt
                    .refresh_auth_and_registry(first.as_deref())
                    .map_err(|e| e.to_string())?;
                Ok(Some(json!({
                    "imported": report.imported,
                    "skipped": report.skipped,
                    "switchedModel": switched,
                })))
            })();
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "test_provider" => {
            let provider = cmd["provider"].as_str().unwrap_or("").trim().to_string();
            let (reg, agent_dir) = {
                let rt = sh.rt.lock().await;
                (rt.registry.clone(), rt.agent_dir.clone())
            };
            let r = match crate::provider::http_client() {
                Ok(client) => {
                    crate::auth::test_provider_connection(&client, &reg, &provider, &agent_dir)
                        .await
                        .map(|res| Some(json!(res)))
                        .map_err(|e| e.to_string())
                }
                Err(e) => Err(e.to_string()),
            };
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "set_model" => {
            let spec = format!(
                "{}/{}",
                cmd["provider"].as_str().unwrap_or(""),
                cmd["modelId"].as_str().unwrap_or("")
            );
            let mut rt = sh.rt.lock().await;
            let r = rt
                .set_model(&spec)
                .map(|()| Some(json!(rt.model)))
                .map_err(|e| e.to_string());
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "cycle_model" => {
            let mut rt = sh.rt.lock().await;
            let models: Vec<_> = rt
                .registry
                .models()
                .iter()
                .filter(|m| m.provider == rt.model.provider)
                .cloned()
                .collect();
            let r = if models.len() < 2 {
                Ok(None)
            } else {
                let i = models.iter().position(|m| m.id == rt.model.id).unwrap_or(0);
                let next = &models[(i + 1) % models.len()];
                let spec = format!("{}/{}", next.provider, next.id);
                rt.set_model(&spec).map(|()| Some(json!({"model": rt.model, "thinkingLevel": rt.thinking.as_str(), "isScoped": false}))).map_err(|e| e.to_string())
            };
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "set_thinking_level" => {
            let mut rt = sh.rt.lock().await;
            let r = ThinkingLevel::parse(cmd["level"].as_str().unwrap_or(""))
                .and_then(|l| rt.set_thinking(l))
                .map(|()| None)
                .map_err(|e| e.to_string());
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "cycle_thinking_level" => {
            let mut rt = sh.rt.lock().await;
            let r = if rt.model.reasoning {
                let next = rt.thinking.next();
                rt.set_thinking(next)
                    .map(|()| Some(json!({"level": rt.thinking.as_str()})))
                    .map_err(|e| e.to_string())
            } else {
                Ok(None)
            };
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "get_available_thinking_levels" => {
            let rt = sh.rt.lock().await;
            let levels: Vec<&str> = ThinkingLevel::levels_for(&rt.model)
                .iter()
                .map(|l| l.as_str())
                .collect();
            drop(rt);
            write_line(&sh.out, &reply(Ok(Some(json!({"levels": levels}))))).await;
            None
        }
        "set_steering_mode" | "set_follow_up_mode" => {
            let mode = match cmd["mode"].as_str() {
                Some("all") => Some(QueueMode::All),
                Some("one-at-a-time") => Some(QueueMode::OneAtATime),
                _ => None,
            };
            let r = match mode {
                Some(m) => {
                    let mut rt = sh.rt.lock().await;
                    if kind == "set_steering_mode" {
                        rt.settings.steering_mode = m;
                    } else {
                        rt.settings.follow_up_mode = m;
                    }
                    Ok(None)
                }
                None => Err("mode must be \"all\" or \"one-at-a-time\"".into()),
            };
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "set_auto_compaction" => {
            sh.rt.lock().await.auto_compaction = cmd["enabled"].as_bool().unwrap_or(true);
            write_line(&sh.out, &reply(Ok(None))).await;
            None
        }
        "set_auto_retry" => {
            sh.rt.lock().await.settings.retry.enabled = cmd["enabled"].as_bool().unwrap_or(true);
            write_line(&sh.out, &reply(Ok(None))).await;
            None
        }
        "abort_retry" => {
            if let Some(a) = sh.current.lock().await.as_ref() {
                a.abort();
            }
            write_line(&sh.out, &reply(Ok(None))).await;
            None
        }
        "compact" => {
            if running {
                write_line(
                    &sh.out,
                    &reply(Err("cannot compact while the agent is running".into())),
                )
                .await;
                return None;
            }
            let abort = AbortSignal::new();
            let mut rt = sh.rt.lock().await;
            let r = rt
                .compact_now(cmd["customInstructions"].as_str(), &abort)
                .await;
            let after = rt.context_tokens();
            drop(rt);
            let r = match r {
                Ok(Some(c)) => Ok(Some(
                    json!({"summary": c.summary, "tokensBefore": c.tokens_before, "estimatedTokensAfter": after, "usage": c.usage, "details": {"readFiles": c.ops.read, "modifiedFiles": c.ops.modified}}),
                )),
                Ok(None) => Err("nothing to compact yet".into()),
                Err(e) => Err(e.to_string()),
            };
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "bash" => {
            let command = cmd["command"].as_str().unwrap_or("").to_string();
            let ctx = sh.rt.lock().await.ctx.clone();
            let abort = AbortSignal::new();
            *sh.bash_abort.lock().await = Some(abort.clone());
            let out = sh.out.clone();
            let bid = id.clone();
            let progress = move |chunk: &str| {
                let mut v = json!({"type": "bash_execution_update", "output": chunk});
                if let Some(i) = &bid {
                    v["id"] = i.clone();
                }
                let out = out.clone();
                tokio::spawn(async move { write_line(&out, &v).await });
            };
            let r = run_command(&command, &ctx, ctx.default_timeout_secs, &abort, &progress).await;
            *sh.bash_abort.lock().await = None;
            let r = r.map_err(|e| e.to_string()).map(|b| {
                if cmd["excludeFromContext"].as_bool() != Some(true) {
                    let text = format!("Ran `{command}`\n```\n{}\n```", b.output.trim_end());
                    sh.queues.follow_up.lock().map(|mut q| q.push_back(text)).ok();
                }
                Some(json!({"output": b.output, "exitCode": b.exit_code, "cancelled": b.cancelled, "truncated": b.truncated, "fullOutputPath": b.full_output_path}))
            });
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "abort_bash" => {
            if let Some(a) = sh.bash_abort.lock().await.as_ref() {
                a.abort();
            }
            write_line(&sh.out, &reply(Ok(None))).await;
            None
        }
        "new_session" => {
            let r = sh
                .rt
                .lock()
                .await
                .new_session()
                .map(|()| Some(json!({"cancelled": false})))
                .map_err(|e| e.to_string());
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "switch_session" => {
            let path = std::path::PathBuf::from(cmd["sessionPath"].as_str().unwrap_or(""));
            let r = sh
                .rt
                .lock()
                .await
                .switch_session(&path)
                .map(|()| Some(json!({"cancelled": false})))
                .map_err(|e| e.to_string());
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "fork" | "clone" => {
            let mut rt = sh.rt.lock().await;
            let entry = cmd["entryId"].as_str().map(String::from);
            let text = entry.as_deref().and_then(|e| {
                rt.session.lock().ok().and_then(|s| {
                    s.user_messages()
                        .into_iter()
                        .find(|(id, _)| id == e)
                        .map(|(_, t)| t)
                })
            });
            let r = rt
                .fork(if kind == "fork" {
                    entry.as_deref()
                } else {
                    None
                })
                .map(|_| Some(json!({"text": text, "cancelled": false})))
                .map_err(|e| e.to_string());
            drop(rt);
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "get_fork_messages" => {
            let msgs: Vec<Value> = sh
                .session
                .lock()
                .map(|s| s.user_messages())
                .unwrap_or_default()
                .into_iter()
                .map(|(id, t)| json!({"entryId": id, "text": t}))
                .collect();
            write_line(&sh.out, &reply(Ok(Some(json!({"messages": msgs}))))).await;
            None
        }
        "get_entries" => {
            let s = sh.session.lock();
            let r = match s {
                Ok(s) => {
                    let since = cmd["since"].as_str();
                    let start = match since {
                        Some(id) => s.entries.iter().position(|e| e.id == id).map(|i| i + 1),
                        None => Some(0),
                    };
                    match start {
                        Some(i) => Ok(Some(json!({"entries": s.entries[i..], "leafId": s.leaf}))),
                        None => Err(format!("no entry with id {}", since.unwrap_or(""))),
                    }
                }
                Err(_) => Err("session unavailable".into()),
            };
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "get_tree" => {
            let v = sh
                .session
                .lock()
                .map(|s| json!({"tree": s.tree(), "leafId": s.leaf}))
                .unwrap_or(json!({}));
            write_line(&sh.out, &reply(Ok(Some(v)))).await;
            None
        }
        "get_last_assistant_text" => {
            let t = sh.rt.lock().await.last_assistant_text();
            write_line(&sh.out, &reply(Ok(Some(json!({"text": t}))))).await;
            None
        }
        "set_session_name" => {
            let name = cmd["name"].as_str().map(String::from);
            let r = sh
                .session
                .lock()
                .map_err(|_| "session unavailable".to_string())
                .and_then(|mut s| {
                    s.append(crate::session::EntryData::SessionInfo { name })
                        .map(|_| None)
                        .map_err(|e| e.to_string())
                });
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "export_html" | "export_markdown" => {
            let rt = sh.rt.lock().await;
            let md = rt
                .session
                .lock()
                .map(|s| s.to_markdown())
                .unwrap_or_default();
            let path = cmd["outputPath"]
                .as_str()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| rt.cwd.join(format!("session-{}.md", rt.session_id())));
            drop(rt);
            let r = std::fs::write(&path, md)
                .map(|()| Some(json!({"path": path})))
                .map_err(|e| e.to_string());
            write_line(&sh.out, &reply(r)).await;
            None
        }
        "set_permission_mode" => {
            let mut rt = sh.rt.lock().await;
            let r = crate::permission::Mode::parse(cmd["mode"].as_str().unwrap_or("")).map(|m| {
                let role = rt.gate.role.clone();
                rt.set_gate(m, role);
                None
            });
            drop(rt);
            write_line(&sh.out, &reply(r.map_err(|e| e.to_string()))).await;
            None
        }
        other => {
            write_line(&sh.out, &reply(Err(format!("Unknown command: {other}")))).await;
            None
        }
    }
}

async fn emit_queue(sh: &Arc<Shared>) {
    let (s, f) = sh.queues.snapshot();
    write_line(
        &sh.out,
        &json!({"type": "queue_update", "steering": s, "followUp": f}),
    )
    .await;
}

/// Spawns a run. Events stream to stdout; permission requests become UI requests.
async fn start_run(sh: Arc<Shared>, content: Vec<Content>) -> tokio::task::JoinHandle<()> {
    sh.running.store(true, std::sync::atomic::Ordering::SeqCst);
    let abort = AbortSignal::new();
    *sh.current.lock().await = Some(abort.clone());
    tokio::spawn(async move {
        let (etx, mut erx) = mpsc::unbounded_channel::<AgentEvent>();
        let (atx, mut arx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
        let out = sh.out.clone();
        let forward = tokio::spawn(async move {
            while let Some(e) = erx.recv().await {
                let v = e.to_json();
                write_line(&out, &v).await;
                if let AgentEvent::PermissionRequest {
                    id,
                    summary,
                    reason,
                    preview,
                    suggested_rule,
                    call,
                } = &e
                {
                    let message = format!(
                        "{} wants to run {}: {}\nReason: {}{}",
                        call.name,
                        summary,
                        call.arguments,
                        reason,
                        preview
                            .as_deref()
                            .map(|p| format!("\n\n{p}"))
                            .unwrap_or_default()
                    );
                    write_line(&out, &json!({"type": "extension_ui_request", "id": id, "method": "select", "title": format!("Allow {}?", call.name), "options": ["Allow once", format!("Allow always ({suggested_rule})"), "Deny"], "message": message})).await;
                }
            }
        });
        let ui = sh.clone();
        let policy = sh.approvals;
        let approver = tokio::spawn(async move {
            while let Some((id, tx)) = arx.recv().await {
                match policy {
                    RpcApprovals::Auto => {
                        let _ = tx.send(Approval::Once);
                    }
                    RpcApprovals::Deny => {
                        let _ = tx.send(Approval::Deny);
                    }
                    RpcApprovals::Ask => {
                        ui.pending_ui.lock().await.insert(id, tx);
                    }
                }
            }
        });
        // Hold the runtime for the whole run; status queries wait, as in Pi.
        let mut rt = sh.rt.lock().await;
        *sh.snapshot.lock().await = state_json(&rt, true, false);
        let _ = rt.prompt(content, &etx, &atx, &abort).await;
        *sh.snapshot.lock().await = state_json(&rt, false, false);
        drop(rt);
        drop(etx);
        drop(atx);
        let _ = forward.await;
        approver.abort();
        sh.running.store(false, std::sync::atomic::Ordering::SeqCst);
        *sh.current.lock().await = None;
    })
}
