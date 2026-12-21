//! Full-screen interactive UI.
//!
//! Input is read on a blocking thread and forwarded over a channel. While a
//! prompt runs, the loop keeps drawing and handles keys: Esc stops the run
//! (queued messages go back into the editor), Enter queues a steering
//! message, and y / a / n answer permission dialogs.

pub mod app;
pub mod editor;
pub mod markdown;
pub mod theme;
pub mod view;

#[cfg(test)]
mod tests;

use std::io::{self, Stdout, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;

use self::app::{
    Action, App, LoginModal, LoginModalKind, NoticeLevel, PickItem, Picker, PickerKind,
};
use crate::abort::AbortSignal;
use crate::agent::{AgentEvent, ApprovalSender};
use crate::model::ThinkingLevel;
use crate::permission::Mode;
use crate::runtime::{CommandResult, Runtime};
use crate::settings::resolve_api_key;
use crate::types::Content;

type Term = Terminal<CrosstermBackend<Stdout>>;

struct Guard {
    enhanced: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        restore(self.enhanced);
    }
}

fn restore(enhanced: bool) {
    let mut out = io::stdout();
    if enhanced {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        out,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = disable_raw_mode();
}

/// The keyboard-enhancement probe waits up to 2 s on terminals that never
/// answer it, so only ask terminals known to implement the Kitty keyboard
/// protocol. Others use Alt+Enter, Ctrl+J or a trailing backslash for newlines.
fn wants_keyboard_query() -> bool {
    if let Ok(v) = std::env::var("OHMYFAVE_KITTY_KEYS") {
        return v != "0";
    }
    let term = std::env::var("TERM").unwrap_or_default();
    let prog = std::env::var("TERM_PROGRAM").unwrap_or_default();
    std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("WEZTERM_EXECUTABLE").is_some()
        || ["kitty", "foot", "alacritty", "ghostty"]
            .iter()
            .any(|t| term.contains(t))
        || matches!(prog.as_str(), "WezTerm" | "ghostty" | "iTerm.app" | "rio")
}

fn setup() -> io::Result<(Term, Guard)> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen, EnableBracketedPaste)?;
    // Lets terminals that support it report Shift+Enter distinctly from Enter.
    let enhanced = wants_keyboard_query()
        && matches!(supports_keyboard_enhancement(), Ok(true))
        && execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok();
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore(enhanced);
        prev(info);
    }));
    let term = Terminal::new(CrosstermBackend::new(out))?;
    Ok((term, Guard { enhanced }))
}

fn spawn_input() -> mpsc::UnboundedReceiver<Event> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        loop {
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => match event::read() {
                    Ok(e) => {
                        if tx.send(e).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Ok(false) => {
                    if tx.is_closed() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

fn handle_event(app: &mut App, ev: Event) -> Option<Action> {
    match ev {
        Event::Key(k) if k.kind != KeyEventKind::Release => app.on_key(k),
        Event::Paste(s) => {
            app.on_paste(&s);
            Some(Action::Redraw)
        }
        Event::Resize(..) => Some(Action::Redraw),
        _ => None,
    }
}

/// Copies text to the system clipboard through the terminal (OSC 52).
fn osc52(text: &str) {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = io::stdout();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
}

pub fn model_picker(rt: &Runtime) -> Picker {
    let items = rt
        .registry
        .models()
        .iter()
        .map(|m| {
            let ready = m.provider == "scripted"
                || m.base_url.starts_with("http://127.0.0.1")
                || resolve_api_key(&rt.registry, &m.provider, &rt.agent_dir).is_some();
            PickItem {
                label: format!("{}/{}", m.provider, m.id),
                detail: format!(
                    "{} · {}k ctx{}{}",
                    m.name,
                    m.context_window / 1000,
                    if m.reasoning { " · thinking" } else { "" },
                    if ready { "" } else { " · needs API key" }
                ),
                value: format!("{}/{}", m.provider, m.id),
            }
        })
        .collect();
    let current = format!("{}/{}", rt.model.provider, rt.model.id);
    Picker::new(PickerKind::Model, "Switch model", items, Some(&current))
}

fn session_picker(rt: &Runtime) -> Picker {
    let items = rt
        .sessions()
        .into_iter()
        .map(|s| {
            let when = chrono::DateTime::<chrono::Local>::from(s.modified).format("%b %d %H:%M");
            let label = s.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| {
                if s.first_prompt.is_empty() {
                    "(empty session)".into()
                } else {
                    s.first_prompt.replace('\n', " ")
                }
            });
            PickItem {
                label,
                detail: format!("{when} · {} messages", s.message_count),
                value: s.path.to_string_lossy().into_owned(),
            }
        })
        .collect();
    let current = rt.session_path().map(|p| p.to_string_lossy().into_owned());
    Picker::new(
        PickerKind::Session,
        "Resume a session",
        items,
        current.as_deref(),
    )
}

fn thinking_picker(rt: &Runtime) -> Picker {
    let items = ThinkingLevel::levels_for(&rt.model)
        .into_iter()
        .map(|l| PickItem {
            label: l.as_str().into(),
            detail: match l.anthropic_budget() {
                Some(b) => format!("up to {}k reasoning tokens", b / 1000),
                None => "no extended reasoning".into(),
            },
            value: l.as_str().into(),
        })
        .collect();
    Picker::new(
        PickerKind::Thinking,
        "Thinking level",
        items,
        Some(rt.thinking.as_str()),
    )
}

fn mode_picker(rt: &Runtime) -> Picker {
    let items = Mode::ALL
        .iter()
        .map(|m| PickItem {
            label: m.as_str().into(),
            detail: m.describe().into(),
            value: m.as_str().into(),
        })
        .collect();
    Picker::new(
        PickerKind::Mode,
        "Permission mode",
        items,
        Some(rt.mode().as_str()),
    )
}

struct Ctx<'a> {
    term: &'a mut Term,
    input: &'a mut mpsc::UnboundedReceiver<Event>,
    tick: &'a mut tokio::time::Interval,
}

impl Ctx<'_> {
    fn draw(&mut self, app: &App) {
        let _ = self.term.draw(|f| view::draw(f, app));
    }
}

/// Runs a prompt while keeping the UI live. Returns true if the user quit.
async fn run_prompt(
    content: Vec<Content>,
    app: &mut App,
    rt: &mut Runtime,
    cx: &mut Ctx<'_>,
) -> bool {
    let queues = rt.queues.clone();
    let (etx, mut erx) = mpsc::unbounded_channel::<AgentEvent>();
    let (atx, mut arx) = mpsc::unbounded_channel::<(String, ApprovalSender)>();
    let abort = AbortSignal::new();
    let mut quit = false;
    app.start_run();
    let out = {
        let run = rt.prompt(content, &etx, &atx, &abort);
        tokio::pin!(run);
        loop {
            cx.draw(app);
            tokio::select! {
                out = &mut run => break out,
                Some(e) = erx.recv() => {
                    app.apply(e);
                    while let Ok(e) = erx.try_recv() {
                        app.apply(e);
                    }
                }
                Some((id, tx)) = arx.recv() => app.add_approval_sender(id, tx),
                Some(ev) = cx.input.recv() => match handle_event(app, ev) {
                    Some(Action::Abort) => {
                        let (s, f) = queues.clear();
                        app.restore_queued(s, f);
                        abort.abort();
                    }
                    Some(Action::Quit) => {
                        quit = true;
                        abort.abort();
                    }
                    Some(Action::Submit(t)) => {
                        if t.starts_with('/') {
                            app.set_hint("Commands run once the agent is idle (Esc stops it)");
                            app.editor.set(&t);
                        } else {
                            if let Ok(mut q) = queues.steering.lock() {
                                q.push_back(t.clone());
                            }
                            app.queue.0.push(t);
                        }
                    }
                    Some(Action::CycleMode | Action::CycleThinking | Action::OpenModelPicker) => app.set_hint("Finish or stop the current run first (Esc)"),
                    _ => {}
                },
                _ = cx.tick.tick() => app.tick(),
            }
        }
    };
    drop(etx);
    while let Ok(e) = erx.try_recv() {
        app.apply(e);
    }
    app.finish_run(&out);
    app.sync(rt);
    quit
}

fn login_provider_picker(rt: &Runtime) -> Picker {
    let statuses = crate::auth::provider_statuses(&rt.registry, &rt.agent_dir);
    let mut items: Vec<PickItem> = statuses
        .into_iter()
        .map(|s| {
            let dot = if s.connected { "●" } else { "○" };
            let status = match (&s.masked_key, &s.source) {
                (Some(masked), crate::auth::AuthSource::Env(v)) => format!("env:{v} ({masked})"),
                (Some(masked), crate::auth::AuthSource::AuthFileApiKey) => {
                    format!("saved ({masked})")
                }
                (Some(masked), crate::auth::AuthSource::AuthFileOAuth { expired: false }) => {
                    format!("oauth ({masked})")
                }
                (Some(masked), crate::auth::AuthSource::AuthFileOAuth { expired: true }) => {
                    format!("oauth expired ({masked})")
                }
                (_, crate::auth::AuthSource::LocalNoAuth) => "local".into(),
                _ => s.env_var.clone().unwrap_or_else(|| "API key".into()),
            };
            let aliases = if s.aliases.is_empty() {
                String::new()
            } else {
                format!(" [{}]", s.aliases.join(","))
            };
            PickItem {
                label: format!("{dot} {} ({})", s.display_name, s.provider),
                detail: format!("{} · {status}{aliases}", s.category.label()),
                value: s.provider,
            }
        })
        .collect();
    items.push(PickItem {
        label: "⇄ Import from local CLIs".into(),
        detail: "Pi, OpenCode, Command Code, Codex, GitHub Copilot".into(),
        value: "__import__".into(),
    });
    items.push(PickItem {
        label: "+ Add custom provider".into(),
        detail: "Any OpenAI- or Anthropic-compatible base URL".into(),
        value: "__custom__".into(),
    });
    Picker::new(
        PickerKind::LoginProvider,
        "Connect a provider (/login)",
        items,
        None,
    )
}

fn login_method_picker(rt: &Runtime, provider: &str) -> Option<Picker> {
    let info = rt.registry.provider(provider)?;
    if info.login_methods.len() <= 1 {
        return None;
    }
    let items: Vec<PickItem> = info
        .login_methods
        .iter()
        .map(|m| PickItem {
            label: m.label().into(),
            detail: match m {
                crate::model::LoginMethod::ApiKey => info
                    .key_url
                    .clone()
                    .unwrap_or_else(|| "Paste your API key".into()),
                crate::model::LoginMethod::OAuthDevice => {
                    "Authenticate in browser with device code".into()
                }
                crate::model::LoginMethod::OAuthPkce => "Sign in via browser OAuth 2.0 PKCE".into(),
                crate::model::LoginMethod::PublicFree => "Use public free-tier token".into(),
                crate::model::LoginMethod::ExternalImport => {
                    "Import credential if installed locally".into()
                }
                crate::model::LoginMethod::LocalNoAuth => info.base_url.clone(),
            },
            value: format!("{}::{}", info.name, m.as_str()),
        })
        .collect();
    Some(Picker::new(
        PickerKind::LoginMethod,
        format!("How to connect {}", info.display()),
        items,
        None,
    ))
}

fn logout_provider_picker(rt: &Runtime) -> Option<Picker> {
    let store = crate::auth::AuthStore::load(&rt.agent_dir).ok()?;
    if store.entries.is_empty() {
        return None;
    }
    let mut items: Vec<PickItem> = store
        .entries
        .iter()
        .map(|(k, v)| {
            let masked = v
                .effective_secret()
                .map(crate::auth::mask_secret)
                .unwrap_or_default();
            PickItem {
                label: k.clone(),
                detail: format!(
                    "{} ({masked})",
                    if v.is_oauth() { "oauth" } else { "api_key" }
                ),
                value: k.clone(),
            }
        })
        .collect();
    items.push(PickItem {
        label: "All saved logins".into(),
        detail: "Clear every entry from auth.json".into(),
        value: "all".into(),
    });
    Some(Picker::new(
        PickerKind::LogoutProvider,
        "Disconnect a provider (/logout)",
        items,
        None,
    ))
}

fn open_api_key_modal(app: &mut App, rt: &Runtime, provider: &str) {
    if let Some(info) = rt.registry.provider(provider) {
        app.login_modal = Some(LoginModal::api_key(
            info.name.clone(),
            info.display().to_string(),
            info.key_url.clone(),
            info.api_key_env.clone(),
        ));
    }
}

async fn run_github_copilot_device_login(app: &mut App, rt: &mut Runtime, cx: &mut Ctx<'_>) {
    let Ok(client) = crate::provider::http_client() else {
        app.notice(NoticeLevel::Error, "Failed to build HTTP client");
        return;
    };
    let cfg = crate::auth::DeviceFlowConfig::github_copilot();
    let auth = match crate::auth::start_device_flow(&client, &cfg).await {
        Ok(a) => a,
        Err(e) => {
            app.notice(NoticeLevel::Error, e.to_string());
            return;
        }
    };
    crate::auth::open_browser(&auth.verification_uri);
    app.notice(
        NoticeLevel::Info,
        format!(
            "GitHub Copilot login: open {} and enter code {} (Esc to cancel)",
            auth.verification_uri, auth.user_code
        ),
    );
    cx.draw(app);

    let abort = AbortSignal::new();
    let poll = crate::auth::poll_device_flow(&client, &cfg, &auth, &abort);
    tokio::pin!(poll);
    let entry = loop {
        tokio::select! {
            res = &mut poll => break res,
            Some(ev) = cx.input.recv() => {
                if let Event::Key(k) = ev
                    && k.kind != KeyEventKind::Release
                    && k.code == crossterm::event::KeyCode::Esc
                {
                    abort.abort();
                }
            }
            _ = cx.tick.tick() => {
                app.tick();
                cx.draw(app);
            }
        }
    };
    match entry {
        Ok(mut e) => {
            if let crate::auth::AuthEntry::OAuth {
                ref access,
                ref mut session_token,
                ref mut session_expires,
                ..
            } = e
                && let Ok((st, exp)) = crate::auth::exchange_github_copilot_token(
                    &client,
                    access,
                    crate::auth::GITHUB_COPILOT_TOKEN_EXCHANGE_URL,
                )
                .await
            {
                *session_token = Some(st);
                *session_expires = Some(exp);
            }
            if let Ok(mut store) = crate::auth::AuthStore::load(&rt.agent_dir) {
                store.set_oauth("github-copilot", e);
                if let Err(err) = store.save(&rt.agent_dir) {
                    app.notice(NoticeLevel::Error, err.to_string());
                    return;
                }
            }
            let switched = rt
                .refresh_auth_and_registry(Some("github-copilot"))
                .ok()
                .flatten();
            app.sync(rt);
            app.notice(
                NoticeLevel::Info,
                format!(
                    "Connected GitHub Copilot via OAuth.{}",
                    switched
                        .map(|m| format!(" Active model switched to {m}."))
                        .unwrap_or_default()
                ),
            );
        }
        Err(crate::error::AgentError::Aborted) => {
            app.notice(NoticeLevel::Warn, "GitHub Copilot login cancelled.");
        }
        Err(err) => {
            app.notice(NoticeLevel::Error, err.to_string());
        }
    }
}

async fn run_pkce_login(app: &mut App, rt: &mut Runtime, provider: &str, cx: &mut Ctx<'_>) {
    let cfg = crate::auth::PkceFlowConfig::openai_codex();
    let pkce = crate::auth::PkceChallenge::generate();
    let (listener, redirect_uri) =
        match crate::auth::bind_callback_listener(Some(1455), &cfg.redirect_path).await {
            Ok(x) => x,
            Err(_) => match crate::auth::bind_callback_listener(None, &cfg.redirect_path).await {
                Ok(x) => x,
                Err(e) => {
                    app.notice(NoticeLevel::Error, e.to_string());
                    return;
                }
            },
        };
    let auth_url = crate::auth::build_pkce_authorize_url(&cfg, &pkce, &redirect_uri);
    crate::auth::open_browser(&auth_url);
    app.notice(
        NoticeLevel::Info,
        format!("Opening browser for {provider} OAuth login: {auth_url} (Esc to cancel)"),
    );
    cx.draw(app);

    let abort = AbortSignal::new();
    let wait = crate::auth::wait_for_pkce_callback(
        listener,
        &pkce.state,
        Duration::from_secs(180),
        &abort,
    );
    tokio::pin!(wait);
    let code = loop {
        tokio::select! {
            res = &mut wait => break res,
            Some(ev) = cx.input.recv() => {
                if let Event::Key(k) = ev
                    && k.kind != KeyEventKind::Release
                    && k.code == crossterm::event::KeyCode::Esc
                {
                    abort.abort();
                }
            }
            _ = cx.tick.tick() => {
                app.tick();
                cx.draw(app);
            }
        }
    };
    let code = match code {
        Ok(c) => c,
        Err(crate::error::AgentError::Aborted) => {
            app.notice(
                NoticeLevel::Warn,
                format!("{provider} OAuth login cancelled."),
            );
            return;
        }
        Err(e) => {
            app.notice(NoticeLevel::Error, e.to_string());
            return;
        }
    };
    let Ok(client) = crate::provider::http_client() else {
        app.notice(NoticeLevel::Error, "Failed to build HTTP client");
        return;
    };
    match crate::auth::exchange_pkce_code(&client, &cfg, &code, &pkce.verifier, &redirect_uri).await
    {
        Ok(entry) => {
            if let Ok(mut store) = crate::auth::AuthStore::load(&rt.agent_dir) {
                store.set_oauth(provider, entry);
                if let Err(err) = store.save(&rt.agent_dir) {
                    app.notice(NoticeLevel::Error, err.to_string());
                    return;
                }
            }
            let switched = rt.refresh_auth_and_registry(Some(provider)).ok().flatten();
            app.sync(rt);
            app.notice(
                NoticeLevel::Info,
                format!(
                    "Connected {provider} via OAuth PKCE.{}",
                    switched
                        .map(|m| format!(" Active model switched to {m}."))
                        .unwrap_or_default()
                ),
            );
        }
        Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
    }
}

fn finish_login_provider_selection(app: &mut App, rt: &mut Runtime, provider: &str) {
    match provider {
        "__import__" => {
            let home = crate::settings::home_dir();
            match crate::auth::import_external_credentials(&home, &rt.agent_dir, &rt.registry, None)
            {
                Ok(report) => {
                    let first = report.imported.first().map(|c| c.provider.clone());
                    let switched = rt
                        .refresh_auth_and_registry(first.as_deref())
                        .ok()
                        .flatten();
                    app.sync(rt);
                    if report.imported.is_empty() {
                        app.notice(
                            NoticeLevel::Warn,
                            "No external CLI credentials found (Pi, OpenCode, Command Code, Codex, Copilot).",
                        );
                    } else {
                        let summary: Vec<String> = report
                            .imported
                            .iter()
                            .map(|c| format!("{} ({})", c.provider, c.source_name))
                            .collect();
                        app.notice(
                            NoticeLevel::Info,
                            format!(
                                "Imported {}{}",
                                summary.join(", "),
                                switched
                                    .map(|m| format!(" · active model: {m}"))
                                    .unwrap_or_default()
                            ),
                        );
                    }
                }
                Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
            }
        }
        "__custom__" => {
            app.login_modal = Some(LoginModal::custom_provider());
        }
        other => {
            if let Some(picker) = login_method_picker(rt, other) {
                app.picker = Some(picker);
            } else {
                open_api_key_modal(app, rt, other);
            }
        }
    }
}

/// Handles one submitted line: TUI-only commands, runtime slash commands, or a prompt.
async fn submit(text: String, app: &mut App, rt: &mut Runtime, cx: &mut Ctx<'_>) -> bool {
    let trimmed = text.trim().to_string();
    if rt.is_builtin_command(&trimmed) {
        let rest = trimmed.trim_start_matches('/');
        let (name, args) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(n, a)| (n, a.trim()));
        match (name, args.is_empty()) {
            ("model", true) => {
                app.picker = Some(model_picker(rt));
                return false;
            }
            ("login" | "connect", true) => {
                app.picker = Some(login_provider_picker(rt));
                return false;
            }
            ("login" | "connect", false)
                if !args.contains(char::is_whitespace) && !args.eq_ignore_ascii_case("import") =>
            {
                if rt.registry.provider(args).is_some() {
                    finish_login_provider_selection(app, rt, args);
                } else {
                    app.notice(
                        NoticeLevel::Error,
                        format!("Unknown provider '{args}'. Run /login to pick from available providers."),
                    );
                }
                return false;
            }
            ("logout", true) => {
                match logout_provider_picker(rt) {
                    Some(p) => app.picker = Some(p),
                    None => app.notice(NoticeLevel::Info, "No saved provider logins in auth.json."),
                }
                return false;
            }
            ("resume", true) => {
                app.picker = Some(session_picker(rt));
                return false;
            }
            ("thinking", true) => {
                app.picker = Some(thinking_picker(rt));
                return false;
            }
            ("mode", true) => {
                app.picker = Some(mode_picker(rt));
                return false;
            }
            ("clear", _) => {
                app.clear_items();
                return false;
            }
            ("copy", _) => {
                match rt.last_assistant_text() {
                    Some(t) => {
                        osc52(&t);
                        app.set_hint("Copied the last reply to the clipboard");
                    }
                    None => app.set_hint("No assistant reply to copy yet"),
                }
                return false;
            }
            _ => {}
        }
        if name == "compact" {
            app.set_hint("Compacting context…");
            cx.draw(app);
        }
        match rt.run_command(&trimmed, &AbortSignal::new()).await {
            Ok(CommandResult::Info(s)) => {
                app.info(s);
                app.sync(rt);
            }
            Ok(CommandResult::Quit) => return true,
            Ok(CommandResult::Clear) => app.reload(rt),
            Ok(CommandResult::Prompt(p)) => {
                app.reload(rt);
                return run_prompt(vec![Content::text(p)], app, rt, cx).await;
            }
            Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
        }
        return false;
    }
    run_prompt(vec![Content::text(text)], app, rt, cx).await
}

async fn perform(action: Action, app: &mut App, rt: &mut Runtime, cx: &mut Ctx<'_>) -> bool {
    match action {
        Action::Quit => return true,
        Action::Redraw | Action::Abort => {}
        Action::CycleMode => {
            let m = rt.mode().next();
            let role = rt.gate.role.clone();
            rt.set_gate(m, role);
            app.sync(rt);
            app.set_hint(format!("Mode {}: {}", m.as_str(), m.describe()));
        }
        Action::CycleThinking => {
            let levels = ThinkingLevel::levels_for(&rt.model);
            if levels.len() < 2 {
                app.set_hint(format!("{} has no thinking levels", rt.model.name));
            } else {
                let i = levels.iter().position(|l| *l == rt.thinking).unwrap_or(0);
                let next = levels[(i + 1) % levels.len()];
                if rt.set_thinking(next).is_ok() {
                    app.sync(rt);
                    app.set_hint(format!("Thinking {}", next.as_str()));
                }
            }
        }
        Action::OpenModelPicker => app.picker = Some(model_picker(rt)),
        Action::Picked(kind, v) => match kind {
            PickerKind::Model => match rt.set_model(&v) {
                Ok(()) => {
                    app.sync(rt);
                    app.set_hint(format!("Model {v}"));
                }
                Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
            },
            PickerKind::Session => match rt.switch_session(Path::new(&v)) {
                Ok(()) => {
                    app.reload(rt);
                    app.set_hint("Session resumed");
                }
                Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
            },
            PickerKind::Thinking => {
                if let Ok(l) = ThinkingLevel::parse(&v)
                    && rt.set_thinking(l).is_ok()
                {
                    app.sync(rt);
                }
            }
            PickerKind::Mode => {
                if let Ok(m) = Mode::parse(&v) {
                    let role = rt.gate.role.clone();
                    rt.set_gate(m, role);
                    app.sync(rt);
                    app.set_hint(format!("Mode {}: {}", m.as_str(), m.describe()));
                }
            }
            PickerKind::LoginProvider => finish_login_provider_selection(app, rt, &v),
            PickerKind::LoginMethod => {
                if let Some((provider, method)) = v.split_once("::") {
                    match method {
                        "api-key" => open_api_key_modal(app, rt, provider),
                        "oauth-device" => run_github_copilot_device_login(app, rt, cx).await,
                        "oauth-pkce" => run_pkce_login(app, rt, provider, cx).await,
                        "public" => {
                            let cmd = format!("/login {provider} public");
                            match rt.run_command(&cmd, &AbortSignal::new()).await {
                                Ok(CommandResult::Info(s)) => {
                                    app.sync(rt);
                                    app.notice(NoticeLevel::Info, s);
                                }
                                Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
                                _ => {}
                            }
                        }
                        "import" => {
                            let home = crate::settings::home_dir();
                            match crate::auth::import_external_credentials(
                                &home,
                                &rt.agent_dir,
                                &rt.registry,
                                Some(provider),
                            ) {
                                Ok(report) if !report.imported.is_empty() => {
                                    let switched =
                                        rt.refresh_auth_and_registry(Some(provider)).ok().flatten();
                                    app.sync(rt);
                                    app.notice(
                                        NoticeLevel::Info,
                                        format!(
                                            "Imported {provider} ({}) from {}.{}",
                                            report.imported[0].masked_key,
                                            report.imported[0].source_name,
                                            switched
                                                .map(|m| format!(" Active model: {m}"))
                                                .unwrap_or_default()
                                        ),
                                    );
                                }
                                Ok(_) => app.notice(
                                    NoticeLevel::Warn,
                                    format!("No local CLI credential found for {provider}."),
                                ),
                                Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
                            }
                        }
                        "local" => {
                            if let Some(m) = rt.registry.default_model_for_provider(provider) {
                                let spec = format!("{}/{}", m.provider, m.id);
                                match rt.set_model(&spec) {
                                    Ok(()) => {
                                        app.sync(rt);
                                        app.notice(
                                            NoticeLevel::Info,
                                            format!("Switched to local model {spec}"),
                                        );
                                    }
                                    Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            PickerKind::LogoutProvider => {
                let cmd = format!("/logout {v}");
                match rt.run_command(&cmd, &AbortSignal::new()).await {
                    Ok(CommandResult::Info(s)) => {
                        app.sync(rt);
                        app.notice(NoticeLevel::Info, s);
                    }
                    Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
                    _ => {}
                }
            }
        },
        Action::SubmitLogin(modal) => match modal.kind {
            LoginModalKind::ApiKey { provider, .. } => {
                let key = modal.input.trim();
                if key.is_empty() {
                    app.notice(NoticeLevel::Warn, "API key was empty; cancelled.");
                    return false;
                }
                let cmd = format!("/login {provider} {key}");
                match rt.run_command(&cmd, &AbortSignal::new()).await {
                    Ok(CommandResult::Info(s)) => {
                        app.sync(rt);
                        app.notice(NoticeLevel::Info, s);
                    }
                    Err(e) => app.notice(NoticeLevel::Error, e.to_string()),
                    _ => {}
                }
            }
            LoginModalKind::CustomProvider {
                name,
                base_url,
                api,
                model,
                api_key,
                ..
            } => {
                let parsed_api = match crate::model::Api::parse(&api) {
                    Ok(a) => a,
                    Err(e) => {
                        app.notice(NoticeLevel::Error, e.to_string());
                        return false;
                    }
                };
                let spec = crate::model::CustomProviderSpec {
                    name: name.clone(),
                    display_name: Some(name.clone()),
                    base_url,
                    api: parsed_api,
                    api_key_env: None,
                    default_model: (!model.trim().is_empty()).then_some(model),
                    auth_header: crate::model::AuthHeaderStyle::Default,
                    headers: std::collections::BTreeMap::new(),
                    context_window: None,
                    max_tokens: None,
                };
                if let Err(e) =
                    crate::model::ModelRegistry::save_custom_provider(&rt.agent_dir, &spec)
                {
                    app.notice(NoticeLevel::Error, e.to_string());
                    return false;
                }
                if !api_key.trim().is_empty()
                    && let Ok(mut store) = crate::auth::AuthStore::load(&rt.agent_dir)
                {
                    store.set_api_key(&spec.name, api_key.trim(), None);
                    if let Err(e) = store.save(&rt.agent_dir) {
                        app.notice(NoticeLevel::Error, e.to_string());
                        return false;
                    }
                }
                let switched = rt
                    .refresh_auth_and_registry(Some(&spec.name))
                    .ok()
                    .flatten();
                app.sync(rt);
                app.notice(
                    NoticeLevel::Info,
                    format!(
                        "Saved custom provider '{}'.{}",
                        spec.name,
                        switched
                            .map(|m| format!(" Active model switched to {m}."))
                            .unwrap_or_default()
                    ),
                );
            }
            LoginModalKind::PkceManualCode { .. } => {}
        },
        Action::Submit(text) => return submit(text, app, rt, cx).await,
    }
    false
}

pub async fn run_interactive(mut rt: Runtime, first: Option<String>) -> ExitCode {
    let (mut term, guard) = match setup() {
        Ok(x) => x,
        Err(e) => {
            eprintln!("error: cannot start the terminal UI: {e}");
            return ExitCode::from(1);
        }
    };
    let mut input = spawn_input();
    let mut tick = tokio::time::interval(Duration::from_millis(90));
    let mut app = App::from_runtime(&rt);
    let mut pending = first.map(Action::Submit);
    let mut dirty = true;
    let mut cx = Ctx {
        term: &mut term,
        input: &mut input,
        tick: &mut tick,
    };
    loop {
        if dirty {
            cx.draw(&app);
            dirty = false;
        }
        let action = match pending.take() {
            Some(a) => Some(a),
            None => tokio::select! {
                Some(ev) = cx.input.recv() => handle_event(&mut app, ev),
                _ = cx.tick.tick() => {
                    let had_hint = app.hint.is_some();
                    app.tick();
                    dirty = had_hint && app.hint.is_none();
                    None
                }
            },
        };
        let Some(action) = action else { continue };
        dirty = true;
        if perform(action, &mut app, &mut rt, &mut cx).await {
            break;
        }
    }
    drop(guard);
    if let Some(p) = rt.session_path() {
        println!("Session saved to {}", p.display());
        println!("Resume it with: ohmyfave-agent --continue");
    }
    ExitCode::SUCCESS
}
