//! Drawing. Reads [`App`] only; every function here is pure rendering so
//! the whole screen can be snapshot-tested with ratatui's `TestBackend`.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Paragraph};

use super::app::{
    App, Item, ItemKind, LoginModal, LoginModalKind, NoticeLevel, PendingApproval, Picker,
    ToolItem, ToolStatus, fmt_tokens,
};
use super::markdown::{self, hard_wrap, width, wrap};
use super::theme::{SPINNER, bold, fg, mode_color, pill, role_color, theme, tool_color};

// ---- small helpers -----------------------------------------------------------

/// Truncates to `max` columns with an ellipsis.
pub fn fit(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Gives every span `bg` and pads the line to `w` columns.
fn fill(mut line: Line<'static>, w: usize, bg: Color) -> Line<'static> {
    let lw: usize = line.spans.iter().map(|s| width(&s.content)).sum();
    for s in &mut line.spans {
        s.style = s.style.bg(bg);
    }
    if lw < w {
        line.spans
            .push(Span::styled(" ".repeat(w - lw), Style::new().bg(bg)));
    }
    line
}

fn fmt_dur(d: std::time::Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m{:02}s", ms / 60_000, (ms / 1000) % 60)
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

// ---- logo --------------------------------------------------------------------

const LETTERS: [[&str; 6]; 8] = [
    [
        " ██████╗ ",
        "██╔═══██╗",
        "██║   ██║",
        "██║   ██║",
        "╚██████╔╝",
        " ╚═════╝ ",
    ],
    [
        "██╗  ██╗",
        "██║  ██║",
        "███████║",
        "██╔══██║",
        "██║  ██║",
        "╚═╝  ╚═╝",
    ],
    [
        "███╗   ███╗",
        "████╗ ████║",
        "██╔████╔██║",
        "██║╚██╔╝██║",
        "██║ ╚═╝ ██║",
        "╚═╝     ╚═╝",
    ],
    [
        "██╗   ██╗",
        "╚██╗ ██╔╝",
        " ╚████╔╝ ",
        "  ╚██╔╝  ",
        "   ██║   ",
        "   ╚═╝   ",
    ],
    [
        "███████╗",
        "██╔════╝",
        "█████╗  ",
        "██╔══╝  ",
        "██║     ",
        "╚═╝     ",
    ],
    [
        " █████╗ ",
        "██╔══██╗",
        "███████║",
        "██╔══██║",
        "██║  ██║",
        "╚═╝  ╚═╝",
    ],
    [
        "██╗   ██╗",
        "██║   ██║",
        "██║   ██║",
        "╚██╗ ██╔╝",
        " ╚████╔╝ ",
        "  ╚═══╝  ",
    ],
    [
        "███████╗",
        "██╔════╝",
        "█████╗  ",
        "██╔══╝  ",
        "███████╗",
        "╚══════╝",
    ],
];
pub const LOGO_WIDTH: usize = 70;

pub fn logo() -> Vec<Line<'static>> {
    let t = theme();
    (0..6)
        .map(|row| {
            let ohmy: String = LETTERS[..4].iter().map(|l| l[row]).collect();
            let fave: String = LETTERS[4..].iter().map(|l| l[row]).collect();
            Line::from(vec![
                Span::styled(ohmy, bold(t.accent)),
                Span::styled(fave, bold(t.accent2)),
            ])
        })
        .collect()
}

// ---- transcript items ----------------------------------------------------------

fn gutter_first() -> Span<'static> {
    Span::styled("   ⎿  ", fg(theme().faint))
}

fn gutter() -> Span<'static> {
    Span::raw("      ")
}

/// Adds one body line (hard-wrapped, leading spaces kept) under a tool header.
fn body(out: &mut Vec<Line<'static>>, text: &str, style: Style, w: usize, bg: Option<Color>) {
    let first = out.len() == 1;
    let prefix = if first { gutter_first() } else { gutter() };
    for l in hard_wrap(
        &text.replace('\t', "    "),
        style,
        w,
        vec![prefix],
        vec![gutter()],
    ) {
        out.push(match bg {
            Some(b) => {
                // Keep the gutter unpainted; paint only the content.
                let mut spans = l.spans;
                let g = spans.remove(0);
                let mut painted = fill(Line::from(spans), w.saturating_sub(6), b).spans;
                painted.insert(0, g);
                Line::from(painted)
            }
            None => l,
        });
    }
}

fn more(out: &mut Vec<Line<'static>>, hidden: usize, what: &str) {
    if hidden > 0 {
        out.push(Line::from(vec![
            gutter(),
            Span::styled(
                format!("… {hidden} more {what} · Ctrl+O to expand"),
                fg(theme().faint).add_modifier(Modifier::ITALIC),
            ),
        ]));
    }
}

fn diff_lines(out: &mut Vec<Line<'static>>, diff: &str, w: usize, limit: usize) {
    let t = theme();
    let lines: Vec<&str> = diff
        .lines()
        .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
        .collect();
    for l in lines.iter().take(limit) {
        if l.starts_with("@@") {
            body(out, "⋯", fg(t.faint), w, None);
        } else if let Some(rest) = l.strip_prefix('+') {
            body(out, &format!("+ {rest}"), fg(t.ok), w, Some(t.add_bg));
        } else if let Some(rest) = l.strip_prefix('-') {
            body(out, &format!("- {rest}"), fg(t.err), w, Some(t.del_bg));
        } else {
            body(
                out,
                &format!("  {}", l.strip_prefix(' ').unwrap_or(l)),
                fg(t.muted),
                w,
                None,
            );
        }
    }
    more(out, lines.len().saturating_sub(limit), "diff lines");
}

fn tool_lines(tool: &ToolItem, w: usize, expand: bool, spinner: usize) -> Vec<Line<'static>> {
    let t = theme();
    let (icon, icolor) = match tool.status {
        ToolStatus::Running => (SPINNER[spinner % SPINNER.len()], t.warn),
        ToolStatus::Ok => ("✓", t.ok),
        ToolStatus::Error => ("✗", t.err),
        ToolStatus::Denied => ("⊘", t.warn),
    };
    let dur = tool
        .duration
        .or_else(|| {
            tool.started
                .filter(|_| tool.status == ToolStatus::Running)
                .map(|s| s.elapsed())
        })
        .map(fmt_dur)
        .unwrap_or_default();
    let left_w = 3 + width(&tool.name) + 1;
    let room = w.saturating_sub(left_w + width(&dur) + 2);
    let summary = fit(&tool.summary, room);
    let pad = w.saturating_sub(left_w + width(&summary) + width(&dur));
    let mut out = vec![Line::from(vec![
        Span::styled(format!(" {icon} "), bold(icolor)),
        Span::styled(tool.name.clone(), bold(tool_color(&tool.name))),
        Span::raw(" "),
        Span::styled(summary, fg(t.text)),
        Span::raw(" ".repeat(pad)),
        Span::styled(dur, fg(t.faint)),
    ])];
    let text = tool.output.trim_end();
    let d = tool.details.as_ref();
    let head = |out: &mut Vec<Line<'static>>, n: usize, style: Style| {
        let lines: Vec<&str> = text.lines().collect();
        let limit = if expand { usize::MAX } else { n };
        for l in lines.iter().take(limit) {
            body(out, l, style, w, None);
        }
        more(out, lines.len().saturating_sub(limit), "lines");
    };
    let tail = |out: &mut Vec<Line<'static>>, n: usize, style: Style| {
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| !(l.starts_with("[Exit code") || l.starts_with("[Output truncated")))
            .collect();
        let limit = if expand { usize::MAX } else { n };
        let skip = lines.len().saturating_sub(limit);
        if skip > 0 {
            body(
                out,
                &format!("… {skip} earlier lines"),
                fg(t.faint).add_modifier(Modifier::ITALIC),
                w,
                None,
            );
        }
        for l in &lines[skip..] {
            body(out, l, style, w, None);
        }
    };
    match tool.status {
        ToolStatus::Running => {
            if matches!(tool.name.as_str(), "bash" | "task") && !text.is_empty() {
                tail(&mut out, 6, fg(t.muted));
            }
        }
        ToolStatus::Denied => {
            let reason = text
                .trim_start_matches("Permission denied: ")
                .split(". Do not retry")
                .next()
                .unwrap_or(text);
            body(&mut out, reason, fg(t.warn), w, None);
        }
        ToolStatus::Error if tool.name == "bash" => {
            tail(&mut out, 8, fg(t.muted));
            if let Some(code) = d.and_then(|d| d["exitCode"].as_i64()) {
                body(&mut out, &format!("exit code {code}"), bold(t.err), w, None);
            } else if d.is_some_and(|d| d["timedOut"] == true) {
                body(&mut out, "timed out", bold(t.err), w, None);
            }
        }
        ToolStatus::Error => head(&mut out, 6, fg(t.err)),
        ToolStatus::Ok => match tool.name.as_str() {
            "edit" | "write" | "apply_patch" => {
                let diff = d.and_then(|d| d["diff"].as_str()).unwrap_or("");
                let (a, r) = (
                    d.and_then(|d| d["added"].as_u64()).unwrap_or(0),
                    d.and_then(|d| d["removed"].as_u64()).unwrap_or(0),
                );
                let created = d.is_some_and(|d| d["created"] == true);
                let mut stats = vec![
                    if out.len() == 1 {
                        gutter_first()
                    } else {
                        gutter()
                    },
                    Span::styled(format!("+{a}"), bold(t.ok)),
                    Span::raw(" "),
                    Span::styled(format!("−{r}"), bold(t.err)),
                ];
                if created {
                    stats.push(Span::styled("  new file", fg(t.accent)));
                }
                if diff.is_empty() {
                    stats.push(Span::styled("  no changes", fg(t.faint)));
                }
                out.push(Line::from(stats));
                diff_lines(&mut out, diff, w, if expand { usize::MAX } else { 14 });
            }
            "read" => {
                let msg = match d {
                    Some(d) if d["image"] == true => "image loaded".to_string(),
                    Some(d) if d["lines"].as_u64() == Some(0) => "empty file".to_string(),
                    Some(d) => {
                        let (from, to, total) = (
                            d["from"].as_u64().unwrap_or(1),
                            d["to"].as_u64().unwrap_or(0),
                            d["lines"].as_u64().unwrap_or(0),
                        );
                        if from <= 1 && to >= total {
                            format!("{total} lines")
                        } else {
                            format!("lines {from}–{to} of {total}")
                        }
                    }
                    None => format!("{} lines", text.lines().count()),
                };
                body(&mut out, &msg, fg(t.muted), w, None);
            }
            "bash" => {
                if text == "(no output)" || text.is_empty() {
                    body(&mut out, "(no output)", fg(t.faint), w, None);
                } else {
                    tail(&mut out, 8, fg(t.muted));
                }
            }
            "todo" => {
                let items = d
                    .and_then(|d| d["todos"].as_array())
                    .cloned()
                    .unwrap_or_default();
                for it in &items {
                    let content = it["content"].as_str().unwrap_or("");
                    let (mark, style) = match it["status"].as_str() {
                        Some("completed") => ("✔", fg(t.faint).add_modifier(Modifier::CROSSED_OUT)),
                        Some("in_progress") => ("▸", bold(t.warn)),
                        _ => ("○", fg(t.text)),
                    };
                    body(&mut out, &format!("{mark} {content}"), style, w, None);
                }
            }
            "grep" | "find" | "ls" => {
                head(&mut out, 8, fg(t.muted));
            }
            "web_fetch" if d.is_some_and(|d| d["status"].is_u64()) => {
                let d = d.unwrap_or(&serde_json::Value::Null);
                let mut msg = format!("HTTP {}", d["status"]);
                if let Some(ct) = d["contentType"].as_str().filter(|c| !c.is_empty()) {
                    msg.push_str(&format!(" · {ct}"));
                }
                if let (Some(from), Some(to), Some(n)) =
                    (d["from"].as_u64(), d["to"].as_u64(), d["lines"].as_u64())
                {
                    msg.push_str(&if from <= 1 && to >= n {
                        format!(" · {n} lines")
                    } else {
                        format!(" · lines {from}–{to} of {n}")
                    });
                }
                body(&mut out, &msg, fg(t.muted), w, None);
            }
            "task" => {
                if let Some(s) = d.map(|d| &d["subagent"]) {
                    let msg = format!(
                        "{} · {} turns · {} tool calls · {} tokens",
                        s["mode"].as_str().unwrap_or("?"),
                        s["turns"],
                        s["toolCalls"],
                        s["usage"]["totalTokens"]
                    );
                    body(&mut out, &msg, fg(t.faint), w, None);
                }
                head(&mut out, 6, fg(t.muted));
            }
            _ => head(&mut out, 6, fg(t.muted)),
        },
    }
    out
}

fn render_item(
    item: &Item,
    prev: Option<&ItemKind>,
    w: usize,
    expand: bool,
    spinner: usize,
) -> Vec<Line<'static>> {
    let t = theme();
    let mut out: Vec<Line<'static>> = Vec::new();
    let gap = !matches!(
        (prev, &item.kind),
        (Some(ItemKind::Tool(_)), ItemKind::Tool(_)) | (None, _)
    );
    if gap {
        out.push(Line::default());
    }
    match &item.kind {
        ItemKind::User(text) => {
            let bg = t.user_bg;
            let mut lines: Vec<Line<'static>> = Vec::new();
            for (n, para) in text.split('\n').enumerate() {
                let first = if n == 0 {
                    vec![Span::styled(" ❯ ", bold(t.accent))]
                } else {
                    vec![Span::raw("   ")]
                };
                lines.extend(wrap(
                    vec![Span::styled(para.to_string(), fg(t.text))],
                    w.saturating_sub(1),
                    first,
                    vec![Span::raw("   ")],
                ));
            }
            let limit = if expand { usize::MAX } else { 12 };
            let hidden = lines.len().saturating_sub(limit);
            for l in lines.into_iter().take(limit) {
                out.push(fill(l, w, bg));
            }
            if hidden > 0 {
                out.push(fill(
                    Line::from(Span::styled(
                        format!("   … {hidden} more lines · Ctrl+O to expand"),
                        fg(t.faint),
                    )),
                    w,
                    bg,
                ));
            }
        }
        ItemKind::Assistant {
            thinking,
            text,
            streaming,
        } => {
            if !thinking.is_empty() {
                let live = *streaming && text.is_empty();
                let n = thinking.lines().count();
                let mut head = vec![
                    Span::styled("✻ ", fg(t.accent2)),
                    Span::styled(
                        if live { "Thinking…" } else { "Thought" },
                        fg(t.muted).add_modifier(Modifier::ITALIC),
                    ),
                ];
                if !expand && !live {
                    head.push(Span::styled(format!(" · {n} lines · Ctrl+O"), fg(t.faint)));
                }
                out.push(Line::from(head));
                let lines: Vec<&str> = thinking.lines().collect();
                let shown: &[&str] = if expand {
                    &lines
                } else if live {
                    &lines[lines.len().saturating_sub(3)..]
                } else {
                    &[]
                };
                for l in shown {
                    out.extend(wrap(
                        vec![Span::styled(
                            l.to_string(),
                            fg(t.muted).add_modifier(Modifier::ITALIC),
                        )],
                        w,
                        vec![Span::styled("  ┊ ", fg(t.faint))],
                        vec![Span::styled("  ┊ ", fg(t.faint))],
                    ));
                }
            }
            if !text.is_empty() {
                let md = markdown::render(text, w.saturating_sub(2));
                let last = md.len().saturating_sub(1);
                for (n, l) in md.into_iter().enumerate() {
                    let mut spans = vec![if n == 0 {
                        Span::styled("◆ ", bold(t.accent2))
                    } else {
                        Span::raw("  ")
                    }];
                    spans.extend(l.spans);
                    if *streaming && n == last {
                        spans.push(Span::styled("▍", fg(t.accent)));
                    }
                    out.push(Line::from(spans));
                }
            } else if *streaming && thinking.is_empty() {
                out.push(Line::from(vec![
                    Span::styled("◆ ", bold(t.accent2)),
                    Span::styled(SPINNER[spinner % SPINNER.len()], fg(t.accent)),
                    Span::styled(" Thinking", fg(t.muted)),
                ]));
            }
        }
        ItemKind::Tool(tool) => out.extend(tool_lines(tool, w, expand, spinner)),
        ItemKind::Notice { level, text } => {
            let (icon, c) = match level {
                NoticeLevel::Info => ("ℹ", t.cyan),
                NoticeLevel::Warn => ("⚠", t.warn),
                NoticeLevel::Error => ("✗", t.err),
            };
            out.extend(wrap(
                vec![Span::styled(text.clone(), fg(c))],
                w,
                vec![Span::styled(format!(" {icon} "), bold(c))],
                vec![Span::raw("   ")],
            ));
        }
        ItemKind::Info(text) => {
            for l in text.lines() {
                out.extend(hard_wrap(
                    l,
                    fg(t.text),
                    w,
                    vec![Span::styled(" │ ", fg(t.accent2))],
                    vec![Span::styled(" │ ", fg(t.accent2))],
                ));
            }
        }
    }
    out
}

fn item_lines(app: &App, i: usize, w: usize) -> Vec<Line<'static>> {
    let item = &app.items[i];
    let prev = i.checked_sub(1).map(|p| &app.items[p].kind);
    if !item.is_live()
        && let Some((cw, cv, ce, lines)) = &*item.cache.borrow()
        && *cw == w as u16
        && *cv == item.version
        && *ce == app.expand
    {
        return lines.clone();
    }
    let lines = render_item(item, prev, w, app.expand, app.spinner);
    if !item.is_live() {
        *item.cache.borrow_mut() = Some((w as u16, item.version, app.expand, lines.clone()));
    }
    lines
}

// ---- regions -------------------------------------------------------------------

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    let t = theme();
    let h = &app.header;
    let mut left = vec![
        Span::styled(" ◆ OhMyFAVE ", pill(t.accent)),
        Span::raw("  "),
        Span::styled(h.cwd.clone(), fg(t.muted)),
    ];
    if let Some(b) = &h.branch {
        left.push(Span::styled(format!("  ⎇ {b}"), fg(t.accent2)));
    }
    if let Some(n) = &h.session_name {
        left.push(Span::styled(format!("  · {n}"), fg(t.faint)));
    }
    let mut right = Vec::new();
    if let Some(r) = &h.role {
        right.push(Span::styled(format!(" ◈ {r} "), pill(role_color(r))));
        right.push(Span::raw(" "));
    }
    right.push(Span::styled(
        format!(" {} ", h.mode.label()),
        pill(mode_color(h.mode)),
    ));
    right.push(Span::raw(" "));
    f.render_widget(Paragraph::new(Line::from(left)), area);
    f.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

/// Welcome lines wrapped to `w`; drops the big logo when everything would not fit in `h`.
fn welcome_lines(app: &App, w: usize, h: usize) -> Vec<Line<'static>> {
    let build = |with_logo: bool| {
        let mut out = Vec::new();
        for l in welcome_body(app, w, with_logo) {
            let lw: usize = l.spans.iter().map(|s| width(&s.content)).sum();
            if lw > w {
                out.extend(wrap(l.spans, w, vec![], vec![Span::raw(" ".repeat(9))]));
            } else {
                out.push(l);
            }
        }
        out
    };
    let full = build(w >= LOGO_WIDTH + 2);
    if full.len() <= h { full } else { build(false) }
}

fn welcome_body(app: &App, w: usize, with_logo: bool) -> Vec<Line<'static>> {
    let t = theme();
    let hd = &app.header;
    let mut lines = Vec::new();
    if with_logo {
        lines.extend(logo());
    } else {
        lines.push(Line::from(vec![
            Span::styled("◆ ", bold(t.accent2)),
            Span::styled("OhMyFAVE", bold(t.accent)),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "Native Rust coding agent · policy-gated tools · Pi-compatible RPC",
        fg(t.muted).add_modifier(Modifier::ITALIC),
    )));
    lines.push(Line::default());
    let row = |label: &str, value: Vec<Span<'static>>| {
        let mut spans = vec![Span::styled(format!("{label:<9}"), fg(t.faint))];
        spans.extend(value);
        Line::from(spans)
    };
    let mut model = vec![
        Span::styled(hd.model_name.clone(), bold(t.text)),
        Span::styled(format!("  {}/{}", hd.provider, hd.model_id), fg(t.muted)),
    ];
    if hd.reasoning {
        model.push(Span::styled(
            format!("  ✻ thinking {}", hd.thinking.as_str()),
            fg(t.accent2),
        ));
    }
    lines.push(row("model", model));
    lines.push(row(
        "mode",
        vec![
            Span::styled(hd.mode.as_str().to_string(), bold(mode_color(hd.mode))),
            Span::styled(format!(" — {}", hd.mode.describe()), fg(t.muted)),
        ],
    ));
    if let Some(r) = &hd.role {
        lines.push(row(
            "role",
            vec![Span::styled(r.clone(), bold(role_color(r)))],
        ));
    }
    let mut folder = vec![Span::styled(hd.cwd.clone(), fg(t.text))];
    if let Some(b) = &hd.branch {
        folder.push(Span::styled(format!("  ⎇ {b}"), fg(t.accent2)));
    }
    lines.push(row("folder", folder));
    let ctx = format!(
        "{} context file{} · {} skill{} · {} template{}",
        hd.context_files.len(),
        if hd.context_files.len() == 1 { "" } else { "s" },
        hd.skills,
        if hd.skills == 1 { "" } else { "s" },
        hd.templates,
        if hd.templates == 1 { "" } else { "s" }
    );
    lines.push(row("context", vec![Span::styled(ctx, fg(t.text))]));
    lines.push(row(
        "session",
        vec![Span::styled(
            if hd.session_saved {
                "saved as you go · resume with --continue"
            } else {
                "not saved (--no-session)"
            }
            .to_string(),
            fg(t.muted),
        )],
    ));
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled("❯ ", bold(t.accent)),
        Span::styled(
            "Describe a change, a bug, or a question about this code.",
            fg(t.text),
        ),
    ]));
    lines.push(Line::from(Span::styled(
        "  /login connect · /help commands · Shift+Tab mode · Ctrl+L model · Ctrl+T thinking",
        fg(t.faint),
    )));
    if hd.offline_model {
        lines.push(Line::default());
        lines.extend(wrap(
            vec![Span::styled("No API key found, so the scripted model is active. Run /login, set ANTHROPIC_API_KEY (or another key), or pass --model.", fg(t.warn))],
            w.min(100),
            vec![Span::styled("⚠ ", bold(t.warn))],
            vec![Span::raw("  ")],
        ));
    }
    lines
}

fn draw_transcript(f: &mut Frame, area: Rect, app: &App) {
    let t = theme();
    let inner = Rect {
        x: area.x + 1,
        y: area.y,
        width: area.width.saturating_sub(2),
        height: area.height,
    };
    let w = inner.width as usize;
    let h = inner.height as usize;
    if app.items.is_empty() {
        let lines = welcome_lines(app, w, h);
        let bw = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| width(&s.content)).sum::<usize>())
            .max()
            .unwrap_or(0)
            .min(w) as u16;
        let bh = lines.len() as u16;
        let x = inner.x + (inner.width.saturating_sub(bw)) / 2;
        let y = inner.y + inner.height.saturating_sub(bh) / 3;
        let rect = Rect {
            x,
            y,
            width: bw.max(1),
            height: bh.min(inner.height.saturating_sub(y - inner.y)),
        };
        f.render_widget(Paragraph::new(lines), rect);
        app.max_scroll.set(0);
        return;
    }
    let mut all: Vec<Line<'static>> = Vec::new();
    for i in 0..app.items.len() {
        all.extend(item_lines(app, i, w));
    }
    let total = all.len();
    let max = total.saturating_sub(h);
    app.max_scroll.set(max);
    let scroll = app.scroll.min(max);
    let start = total.saturating_sub(h + scroll);
    let visible: Vec<Line<'static>> = all.into_iter().skip(start).take(h).collect();
    f.render_widget(Paragraph::new(visible), inner);
    if scroll > 0 {
        let label = format!(" ↓ {scroll} newer lines · Ctrl+End ");
        let lw = width(&label) as u16;
        let r = Rect {
            x: area.x + area.width.saturating_sub(lw + 1),
            y: area.y + area.height.saturating_sub(1),
            width: lw.min(area.width),
            height: 1,
        };
        f.render_widget(Paragraph::new(Span::styled(label, pill(t.accent2))), r);
    }
}

fn strip_lines(app: &App, w: usize) -> Vec<Line<'static>> {
    let t = theme();
    let mut out = Vec::new();
    let queued: Vec<(&str, &String)> = app
        .queue
        .0
        .iter()
        .map(|s| ("steer", s))
        .chain(app.queue.1.iter().map(|s| ("after", s)))
        .collect();
    for (kind, text) in queued.iter().take(2) {
        out.push(Line::from(vec![
            Span::styled(format!(" ⏵ {kind:<6} "), bold(t.accent2)),
            Span::styled(
                fit(&text.replace('\n', " "), w.saturating_sub(10)),
                fg(t.muted),
            ),
        ]));
    }
    if queued.len() > 2 {
        out.push(Line::from(Span::styled(
            format!("   +{} more queued", queued.len() - 2),
            fg(t.faint),
        )));
    }
    let open = app.todos.iter().filter(|x| x.status != "completed").count();
    if open > 0 {
        let done = app.todos.len() - open;
        let current = app
            .todos
            .iter()
            .find(|x| x.status == "in_progress")
            .or_else(|| app.todos.iter().find(|x| x.status == "pending"));
        let mut spans = vec![
            Span::styled(" ☰ ", bold(t.ok)),
            Span::styled(format!("{done}/{} ", app.todos.len()), bold(t.text)),
        ];
        let bar_w = 10usize;
        let filled = (done * bar_w).checked_div(app.todos.len()).unwrap_or(0);
        spans.push(Span::styled("━".repeat(filled), fg(t.ok)));
        spans.push(Span::styled("━".repeat(bar_w - filled), fg(t.border)));
        if let Some(c) = current {
            spans.push(Span::styled("  ▸ ", fg(t.warn)));
            spans.push(Span::styled(
                fit(&c.content, w.saturating_sub(22)),
                fg(t.text),
            ));
        }
        out.push(Line::from(spans));
    }
    out
}

fn draw_editor(f: &mut Frame, area: Rect, app: &App) -> Option<(u16, u16)> {
    let t = theme();
    let (color, title) = if app.running {
        (t.warn, " ❯ steer ")
    } else {
        (t.accent, " ❯ ")
    };
    let hints = if app.running {
        " Enter queue · Esc stop "
    } else if area.width > 100 {
        " Enter send · Shift+Enter newline · / commands · Shift+Tab mode · Ctrl+L model "
    } else {
        " Enter send · / commands "
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(color))
        .title(Line::from(Span::styled(title, bold(color))))
        .title_bottom(Line::from(Span::styled(hints, fg(t.faint))).right_aligned())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    if app.editor.is_empty() {
        let ph = if app.running {
            "Type to steer the agent; it reads your message before its next step"
        } else {
            "Ask OhMyFAVE to build, fix or explain something…"
        };
        f.render_widget(
            Paragraph::new(Span::styled(
                fit(ph, inner.width as usize),
                fg(t.faint).add_modifier(Modifier::ITALIC),
            )),
            inner,
        );
        return Some((inner.x, inner.y));
    }
    let (rows, (cr, cc)) = app.editor.layout(inner.width as usize);
    let h = inner.height as usize;
    let start = cr.saturating_sub(h.saturating_sub(1));
    let lines: Vec<Line<'static>> = rows
        .iter()
        .skip(start)
        .take(h)
        .map(|r| Line::from(Span::styled(r.clone(), fg(t.text))))
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
    Some((inner.x + cc as u16, inner.y + (cr - start) as u16))
}

fn draw_status(f: &mut Frame, area: Rect, app: &App) {
    let t = theme();
    let h = &app.header;
    let mut left = Vec::new();
    if app.running {
        let state = if app.current_approval().is_some() {
            "Waiting for approval"
        } else if app.compacting {
            "Compacting context"
        } else if app.retry.is_some() {
            "Retrying"
        } else {
            "Working"
        };
        let secs = app.run_started.map(|s| s.elapsed().as_secs()).unwrap_or(0);
        left.push(Span::styled(
            format!(" {} ", SPINNER[app.spinner % SPINNER.len()]),
            bold(t.accent),
        ));
        left.push(Span::styled(state, bold(t.text)));
        left.push(Span::styled(format!(" {secs}s"), fg(t.muted)));
        if app.turn > 0 {
            left.push(Span::styled(format!(" · turn {}", app.turn), fg(t.muted)));
        }
        if let Some(r) = &app.retry {
            left.push(Span::styled(format!(" · {r}"), fg(t.warn)));
        }
    } else {
        left.push(Span::styled(" ● ", fg(t.ok)));
        left.push(Span::styled("Ready", fg(t.muted)));
    }
    if let Some((hint, _)) = &app.hint {
        left.push(Span::styled(format!("   {hint}"), fg(t.warn)));
    }
    let pct = if h.context_window > 0 {
        (app.context_tokens * 100 / u64::from(h.context_window)).min(100)
    } else {
        0
    };
    let gauge_c = if pct >= 80 {
        t.err
    } else if pct >= 50 {
        t.warn
    } else {
        t.ok
    };
    let cells = 8usize;
    let filled = (pct as usize * cells).div_ceil(100);
    let mut right = vec![Span::styled(h.model_id.clone(), fg(t.muted))];
    if h.reasoning && h.thinking != crate::model::ThinkingLevel::Off {
        right.push(Span::styled(
            format!(" ✻ {}", h.thinking.as_str()),
            fg(t.accent2),
        ));
    }
    right.push(Span::raw("  "));
    right.push(Span::styled("━".repeat(filled.min(cells)), fg(gauge_c)));
    right.push(Span::styled(
        "━".repeat(cells - filled.min(cells)),
        fg(t.border),
    ));
    right.push(Span::styled(format!(" {pct}%"), fg(gauge_c)));
    right.push(Span::styled(
        format!(
            "  ↑{} ↓{}  ${:.3} ",
            fmt_tokens(app.usage.input + app.usage.cache_read + app.usage.cache_write),
            fmt_tokens(app.usage.output),
            app.usage.cost.total
        ),
        fg(t.muted),
    ));
    let lw: usize = left.iter().map(|s| width(&s.content)).sum();
    let rw: usize = right.iter().map(|s| width(&s.content)).sum();
    f.render_widget(Paragraph::new(Line::from(left)), area);
    let room = (area.width as usize).saturating_sub(lw + 2);
    if rw <= room {
        f.render_widget(
            Paragraph::new(Line::from(right)).alignment(Alignment::Right),
            area,
        );
    } else {
        // Narrow terminal: keep only the context gauge, which matters most.
        let compact = vec![
            Span::styled("━".repeat(filled.min(cells)), fg(gauge_c)),
            Span::styled("━".repeat(cells - filled.min(cells)), fg(t.border)),
            Span::styled(format!(" {pct}% "), fg(gauge_c)),
        ];
        if cells + 6 <= room {
            f.render_widget(
                Paragraph::new(Line::from(compact)).alignment(Alignment::Right),
                area,
            );
        }
    }
}

fn draw_palette(f: &mut Frame, editor: Rect, app: &App) {
    let t = theme();
    let m = app.palette_matches();
    let n = m.len().min(8);
    if n == 0 || editor.y < 3 {
        return;
    }
    let h = (n as u16 + 2).min(editor.y);
    let w = editor.width.min(76);
    let rect = Rect {
        x: editor.x,
        y: editor.y - h,
        width: w,
        height: h,
    };
    let sel = app.palette_sel.min(m.len() - 1);
    let start = (sel + 1).saturating_sub(n);
    let inner_w = w.saturating_sub(2) as usize;
    let lines: Vec<Line<'static>> = m
        .iter()
        .enumerate()
        .skip(start)
        .take(n)
        .map(|(i, c)| {
            let name = format!(" /{:<15}", c.name);
            let tag = if c.source == "builtin" {
                String::new()
            } else {
                format!(" {}", c.source)
            };
            let desc = fit(
                &c.description,
                inner_w.saturating_sub(width(&name) + width(&tag) + 2),
            );
            let l = Line::from(vec![
                Span::styled(name, if i == sel { bold(t.accent) } else { fg(t.text) }),
                Span::styled(format!(" {desc}"), fg(t.muted)),
                Span::styled(tag, fg(t.accent2)),
            ]);
            if i == sel {
                fill(l, inner_w, t.sel_bg)
            } else {
                l
            }
        })
        .collect();
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(t.border))
        .title(Line::from(Span::styled(" commands ", fg(t.muted))))
        .title_bottom(
            Line::from(Span::styled(" ↑↓ · Tab complete · Enter run ", fg(t.faint)))
                .right_aligned(),
        );
    f.render_widget(Paragraph::new(lines).block(block), rect);
}

fn draw_approval(f: &mut Frame, area: Rect, a: &PendingApproval, waiting: usize) {
    let t = theme();
    let w = area.width.saturating_sub(4).min(100);
    let iw = w.saturating_sub(4) as usize;
    let mut top: Vec<Line<'static>> = Vec::new();
    top.extend(wrap(
        vec![Span::styled(a.summary.clone(), fg(t.text))],
        iw,
        vec![Span::styled(
            format!("{} ", a.tool),
            bold(tool_color(&a.tool)),
        )],
        vec![Span::raw("  ")],
    ));
    top.extend(wrap(
        vec![Span::styled(a.reason.clone(), fg(t.warn))],
        iw,
        vec![Span::styled("why  ", fg(t.faint))],
        vec![Span::raw("     ")],
    ));
    let mut preview: Vec<Line<'static>> = Vec::new();
    if let Some(cmd) = a.args.get("command").and_then(|c| c.as_str()) {
        for l in cmd.lines() {
            preview.extend(hard_wrap(
                l,
                Style::new().fg(t.text).bg(t.code_bg),
                iw,
                vec![Span::styled("$ ", bold(t.accent2))],
                vec![Span::raw("  ")],
            ));
        }
    }
    if let Some(p) = &a.preview {
        for l in p
            .lines()
            .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
        {
            let (style, bg) = if l.starts_with('+') {
                (fg(t.ok), Some(t.add_bg))
            } else if l.starts_with('-') {
                (fg(t.err), Some(t.del_bg))
            } else if l.starts_with("@@") {
                (fg(t.faint), None)
            } else {
                (fg(t.muted), None)
            };
            for wl in hard_wrap(l, style, iw, vec![], vec![]) {
                preview.push(match bg {
                    Some(b) => fill(wl, iw, b),
                    None => wl,
                });
            }
        }
    }
    let mut buttons = vec![
        Span::styled(" y ", pill(t.ok)),
        Span::styled(" Allow once   ", fg(t.text)),
        Span::styled(" a ", pill(t.accent)),
        Span::styled(format!(" Always: {}   ", fit(&a.rule, 28)), fg(t.text)),
        Span::styled(" n ", pill(t.err)),
        Span::styled(" Deny", fg(t.text)),
    ];
    if waiting > 1 {
        buttons.push(Span::styled(
            format!("   +{} waiting", waiting - 1),
            fg(t.faint),
        ));
    }
    let max_h = area.height.saturating_sub(2) as usize;
    let fixed = top.len() + 3 + 2;
    let room = max_h.saturating_sub(fixed);
    let hidden = preview.len().saturating_sub(room);
    let mut lines = top;
    if !preview.is_empty() && room > 0 {
        lines.push(Line::default());
        let keep = if hidden > 0 {
            room.saturating_sub(1)
        } else {
            room
        };
        lines.extend(preview.into_iter().take(keep));
        if hidden > 0 {
            lines.push(Line::from(Span::styled(
                format!("… {} more lines", hidden + 1),
                fg(t.faint),
            )));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(buttons));
    let h = (lines.len() as u16 + 2).min(area.height);
    let rect = centered(area, w, h);
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(bold(t.warn))
        .title(Line::from(Span::styled(
            " ⚠ Permission needed ",
            bold(t.warn),
        )))
        .padding(Padding::horizontal(1));
    f.render_widget(Paragraph::new(lines).block(block), rect);
}

fn draw_picker(f: &mut Frame, area: Rect, p: &Picker) {
    let t = theme();
    let items = p.visible();
    let w = area.width.saturating_sub(6).min(90);
    let list_h = items.len().clamp(1, 14) as u16;
    let rect = centered(area, w, list_h + 4);
    let iw = w.saturating_sub(4) as usize;
    let sel = p.selected.min(items.len().saturating_sub(1));
    let start = (sel + 1).saturating_sub(list_h as usize);
    let mut lines = vec![Line::from(vec![
        Span::styled("› ", bold(t.accent)),
        Span::styled(p.filter.clone(), fg(t.text)),
        Span::styled("▏", fg(t.accent)),
    ])];
    if items.is_empty() {
        lines.push(Line::from(Span::styled("  nothing matches", fg(t.faint))));
    }
    for (i, it) in items.iter().enumerate().skip(start).take(list_h as usize) {
        let label = fit(&it.label, iw / 2);
        let detail = fit(&it.detail, iw.saturating_sub(width(&label) + 4));
        let l = Line::from(vec![
            Span::styled(if i == sel { " ▸ " } else { "   " }, bold(t.accent)),
            Span::styled(label, if i == sel { bold(t.text) } else { fg(t.text) }),
            Span::styled(format!("  {detail}"), fg(t.muted)),
        ]);
        lines.push(if i == sel { fill(l, iw, t.sel_bg) } else { l });
    }
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(t.accent))
        .title(Line::from(Span::styled(
            format!(" {} ", p.title),
            bold(t.accent),
        )))
        .title_bottom(
            Line::from(Span::styled(
                " ↑↓ move · Enter choose · Esc cancel · type to filter ",
                fg(t.faint),
            ))
            .right_aligned(),
        )
        .padding(Padding::horizontal(1));
    f.render_widget(Paragraph::new(lines).block(block), rect);
}

fn draw_login_modal(f: &mut Frame, area: Rect, m: &LoginModal) {
    let t = theme();
    let w = area.width.saturating_sub(6).min(86);
    let iw = w.saturating_sub(4) as usize;
    let mut lines = Vec::new();
    match &m.kind {
        LoginModalKind::ApiKey {
            provider,
            key_url,
            env_var,
            ..
        } => {
            lines.push(Line::from(vec![
                Span::styled("provider  ", fg(t.faint)),
                Span::styled(provider.clone(), bold(t.text)),
            ]));
            if let Some(env) = env_var {
                lines.push(Line::from(vec![
                    Span::styled("env var   ", fg(t.faint)),
                    Span::styled(env.clone(), fg(t.muted)),
                ]));
            }
            if let Some(url) = key_url {
                lines.push(Line::from(vec![
                    Span::styled("get key   ", fg(t.faint)),
                    Span::styled(fit(url, iw.saturating_sub(10)), fg(t.cyan)),
                ]));
            }
            lines.push(Line::default());
        }
        LoginModalKind::CustomProvider {
            step,
            name,
            base_url,
            ..
        } => {
            if *step > 0 {
                lines.push(Line::from(vec![
                    Span::styled("id   ", fg(t.faint)),
                    Span::styled(name.clone(), fg(t.text)),
                ]));
            }
            if *step > 1 {
                lines.push(Line::from(vec![
                    Span::styled("url  ", fg(t.faint)),
                    Span::styled(fit(base_url, iw.saturating_sub(6)), fg(t.cyan)),
                ]));
            }
            if *step > 0 {
                lines.push(Line::default());
            }
        }
        LoginModalKind::PkceManualCode { auth_url, .. } => {
            lines.extend(hard_wrap(
                auth_url,
                fg(t.cyan),
                iw,
                vec![Span::styled("url  ", fg(t.faint))],
                vec![Span::raw("     ")],
            ));
            lines.push(Line::default());
        }
    }
    lines.push(Line::from(Span::styled(
        m.prompt_label().to_string(),
        fg(t.muted),
    )));
    let shown = if m.masked && !m.show_secret {
        "•".repeat(m.input.chars().count())
    } else {
        m.input.clone()
    };
    let shown = fit(&shown, iw.saturating_sub(4));
    lines.push(Line::from(vec![
        Span::styled("› ", bold(t.accent)),
        Span::styled(shown, fg(t.text)),
        Span::styled("▏", fg(t.accent)),
    ]));
    lines.push(Line::default());
    let hints = if m.masked {
        " Enter save · Tab show/hide · Esc cancel "
    } else {
        " Enter next · Esc cancel "
    };
    let h = (lines.len() as u16 + 2).min(area.height);
    let rect = centered(area, w, h);
    f.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(t.accent))
        .title(Line::from(Span::styled(
            format!(" {} ", m.title()),
            bold(t.accent),
        )))
        .title_bottom(Line::from(Span::styled(hints, fg(t.faint))).right_aligned())
        .padding(Padding::horizontal(1));
    f.render_widget(Paragraph::new(lines).block(block), rect);
}

/// Draws the whole screen.
pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    let t = theme();
    if area.width < 24 || area.height < 8 {
        f.render_widget(
            Paragraph::new(Span::styled("OhMyFAVE: enlarge the terminal", fg(t.muted))),
            area,
        );
        return;
    }
    let (rows, _) = app
        .editor
        .layout(area.width.saturating_sub(4).max(1) as usize);
    let editor_h = (rows.len().clamp(1, 8) + 2) as u16;
    let strip = strip_lines(app, area.width as usize);
    let max_strip = area.height.saturating_sub(editor_h + 6);
    let strip_h = (strip.len() as u16).min(max_strip);
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(strip_h),
        Constraint::Length(editor_h),
        Constraint::Length(1),
    ])
    .split(area);
    draw_header(f, chunks[0], app);
    draw_transcript(f, chunks[1], app);
    if strip_h > 0 {
        f.render_widget(Paragraph::new(strip), chunks[2]);
    }
    let cursor = draw_editor(f, chunks[3], app);
    draw_status(f, chunks[4], app);
    draw_palette(f, chunks[3], app);
    let mut overlay = false;
    if let Some(p) = &app.picker {
        draw_picker(f, area, p);
        overlay = true;
    }
    if let Some(m) = &app.login_modal {
        draw_login_modal(f, area, m);
        overlay = true;
    }
    if let Some(a) = app.current_approval() {
        draw_approval(
            f,
            area,
            a,
            app.approvals.iter().filter(|x| x.is_ready()).count(),
        );
        overlay = true;
    }
    if !overlay && let Some(pos) = cursor {
        f.set_cursor_position(pos);
    }
}
