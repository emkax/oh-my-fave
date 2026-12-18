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

use self::app::{Action, App, NoticeLevel, PickItem, Picker, PickerKind};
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
