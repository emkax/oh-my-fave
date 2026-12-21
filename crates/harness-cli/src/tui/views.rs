use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph, Tabs, Wrap,
};

use harness_pi::{PINNED_PI_VERSION, RuntimePhase};
use harness_workflow::{StageStatus, WorkflowRunState};

use crate::tui::read_model::{
    CriticalNoticeKind, RecoveryState, UiPromptModalKind, WorkerProjection,
};
use crate::tui::theme::{ROLE_NAMES, badge_color, bold, fg, pill, role_color, theme};
use crate::tui::{TuiState, TuiTab};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutDensity {
    Wide,
    Medium,
    Narrow,
}

impl LayoutDensity {
    pub fn from_width(width: u16) -> Self {
        if width >= 100 {
            Self::Wide
        } else if width >= 76 {
            Self::Medium
        } else {
            Self::Narrow
        }
    }
}

pub fn truncate_unicode(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = input.chars().count();
    if count <= max_chars {
        return input.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let prefix: String = input.chars().take(max_chars - 1).collect();
    format!("{prefix}…")
}

/// Keeps the end of `input` (the useful part of a path) within `max` columns.
fn truncate_left(input: &str, max: usize) -> String {
    if Line::from(input).width() <= max {
        return input.to_string();
    }
    let mut chars: Vec<char> = input.chars().collect();
    while !chars.is_empty() {
        chars.remove(0);
        let s: String = chars.iter().collect();
        if Line::from(s.as_str()).width() < max {
            return format!("…{s}");
        }
    }
    String::new()
}

pub fn phase_badge(phase: RuntimePhase) -> &'static str {
    match phase {
        RuntimePhase::Prepare => "[PREP ○]",
        RuntimePhase::AssembleContext => "[CTX ◈]",
        RuntimePhase::Execute => "[RUN ▶]",
        RuntimePhase::AwaitingApproval => "[WAIT ⏳]",
        RuntimePhase::Settled => "[DONE ✓]",
        RuntimePhase::Verify => "[QA ✦]",
        RuntimePhase::Handoff => "[HANDOFF ⇄]",
        RuntimePhase::Repair => "[REPAIR ↻]",
        RuntimePhase::Blocked => "[BLOCK ✗]",
        RuntimePhase::Canceled => "[STOP ■]",
    }
}

// ---------------------------------------------------------------------------
// Shared styling helpers
// ---------------------------------------------------------------------------

fn framed(title: &str, border: Color, title_color: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(fg(border))
        .padding(Padding::horizontal(1))
        .title(Span::styled(format!(" {title} "), bold(title_color)))
}

fn panel(title: &str) -> Block<'static> {
    let t = theme();
    framed(title, t.border, t.text)
}

fn focus_panel(title: &str) -> Block<'static> {
    let t = theme();
    framed(title, t.accent, t.accent)
}

/// A panel of report text, styled line by line and wrapped.
fn report(body: &str, block: Block<'static>) -> Paragraph<'static> {
    Paragraph::new(styled(body))
        .block(block)
        .wrap(Wrap { trim: false })
}

fn styled(body: &str) -> Text<'static> {
    Text::from(body.lines().map(styled_line).collect::<Vec<_>>())
}

/// Styles one line of report text without changing its characters, except
/// that list dashes become bullets: headings (unindented lines ending in `:`),
/// placeholder hints in parentheses, `Label:` prefixes, `[STATE icon]`
/// badges, `code`, ` | ` separators and role names.
fn styled_line(line: &str) -> Line<'static> {
    let t = theme();
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return Line::default();
    }
    let indent = &line[..line.len() - trimmed.len()];
    if trimmed.starts_with('(') && trimmed.ends_with(')') {
        return Line::from(Span::styled(
            line.to_string(),
            fg(t.faint).add_modifier(Modifier::ITALIC),
        ));
    }
    if indent.is_empty() && trimmed.ends_with(':') {
        return Line::from(Span::styled(line.to_string(), bold(t.accent2)));
    }
    let mut spans = Vec::new();
    if !indent.is_empty() {
        spans.push(Span::raw(indent.to_string()));
    }
    let mut rest = trimmed;
    if let Some(r) = rest.strip_prefix("- ") {
        spans.push(Span::styled("• ", fg(t.accent)));
        rest = r;
    }
    if let Some(r) = rest.strip_prefix("*FOCUS* ") {
        spans.push(Span::styled("*FOCUS*", pill(t.accent)));
        spans.push(Span::raw(" "));
        rest = r;
    }
    spans.extend(rich(rest));
    Line::from(spans)
}

/// Length of a leading `Label:` (capitalized, short, followed by a space).
fn label_len(chars: &[char]) -> Option<usize> {
    if !chars.first()?.is_ascii_uppercase() {
        return None;
    }
    for (i, c) in chars.iter().enumerate().take(28) {
        match c {
            ':' => return chars.get(i + 1).is_none_or(|n| *n == ' ').then_some(i + 1),
            c if c.is_ascii_alphanumeric() || " ._()&/-".contains(*c) => {}
            _ => return None,
        }
    }
    None
}

fn flush(buf: &mut String, out: &mut Vec<Span<'static>>, style: Style) {
    if !buf.is_empty() {
        out.push(Span::styled(std::mem::take(buf), style));
    }
}

fn take_word(chars: &[char]) -> String {
    chars
        .iter()
        .take_while(|c| !c.is_whitespace() && **c != '|' && **c != ',')
        .collect()
}

fn rich(s: &str) -> Vec<Span<'static>> {
    let t = theme();
    let base = fg(t.text);
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut seg_start = true;
    let mut i = 0;
    while i < chars.len() {
        if seg_start {
            seg_start = false;
            if let Some(n) = label_len(&chars[i..]) {
                flush(&mut buf, &mut out, base);
                let label: String = chars[i..i + n].iter().collect();
                let is_role = label.to_ascii_lowercase().ends_with("role:");
                out.push(Span::styled(label, fg(t.muted)));
                i += n;
                if is_role {
                    while chars.get(i) == Some(&' ') {
                        buf.push(' ');
                        i += 1;
                    }
                    let word = take_word(&chars[i..]);
                    if ROLE_NAMES.contains(&word.as_str()) {
                        flush(&mut buf, &mut out, base);
                        i += word.chars().count();
                        let c = role_color(&word);
                        out.push(Span::styled(word, bold(c)));
                    }
                }
                continue;
            }
        }
        let c = chars[i];
        if c == ' ' && chars.get(i + 1) == Some(&'|') && chars.get(i + 2) == Some(&' ') {
            flush(&mut buf, &mut out, base);
            out.push(Span::styled(" | ", fg(t.faint)));
            i += 3;
            seg_start = true;
            continue;
        }
        if c == '['
            && let Some(len) = chars[i..].iter().take(34).position(|c| *c == ']')
        {
            let tok: String = chars[i..=i + len].iter().collect();
            if let Some(color) = badge_color(&tok) {
                flush(&mut buf, &mut out, base);
                out.push(Span::styled(tok, bold(color)));
                i += len + 1;
                continue;
            }
        }
        if c == '`'
            && let Some(len) = chars[i + 1..].iter().position(|c| *c == '`')
        {
            flush(&mut buf, &mut out, base);
            let tok: String = chars[i..=i + 1 + len].iter().collect();
            out.push(Span::styled(tok, fg(t.cyan)));
            i += len + 2;
            continue;
        }
        if (i == 0 || chars[i - 1] == ' ') && chars[i..].starts_with(&['r', 'o', 'l', 'e', '=']) {
            let word = take_word(&chars[i + 5..]);
            if ROLE_NAMES.contains(&word.as_str()) {
                flush(&mut buf, &mut out, base);
                out.push(Span::styled("role=", fg(t.muted)));
                i += 5 + word.chars().count();
                let c = role_color(&word);
                out.push(Span::styled(word, fg(c)));
                continue;
            }
        }
        buf.push(c);
        i += 1;
    }
    flush(&mut buf, &mut out, base);
    out
}

/// Key hints that fit in `max` columns. The last hint (quit) is always kept.
fn key_hints(keys: &[(&str, String)], max: usize) -> Line<'static> {
    let t = theme();
    let hint_w = |k: &str, label: &str| Line::from(format!("{k} {label}   ")).width();
    let Some(((last_k, last_label), rest)) = keys.split_last() else {
        return Line::default();
    };
    let push = |spans: &mut Vec<Span<'static>>, k: &str, label: &str| {
        spans.push(Span::styled(k.to_string(), bold(t.accent)));
        spans.push(Span::styled(format!(" {label}   "), fg(t.muted)));
    };
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1 + hint_w(last_k, last_label);
    for (k, label) in rest {
        let w = hint_w(k, label);
        if used + w > max {
            break;
        }
        used += w;
        push(&mut spans, k, label);
    }
    push(&mut spans, last_k, last_label);
    Line::from(spans)
}

// ---------------------------------------------------------------------------
// Frame
// ---------------------------------------------------------------------------

pub fn draw_ui(frame: &mut Frame<'_>, state: &TuiState) {
    let area = frame.area();
    let t = theme();
    let density = LayoutDensity::from_width(area.width);
    frame.render_widget(Block::default().style(fg(t.text)), area);

    let status_width = Line::from(state.status_message.as_str()).width() + 4;
    let status_h: u16 = if status_width > area.width as usize {
        2
    } else {
        1
    };
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(6),
            Constraint::Length(status_h),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(frame, root[0], state);
    draw_tabs(frame, root[1], state);

    match state.active_tab {
        TuiTab::Launcher => draw_launcher_tab(frame, root[2], state, density),
        TuiTab::DagTickets => draw_dag_workspace_tab(frame, root[2], state, density),
        TuiTab::ApprovalsQa => draw_approvals_tab(frame, root[2], state, density),
        TuiTab::DoctorAudit => draw_doctor_tab(frame, root[2], state),
        TuiTab::ContextTools => draw_context_inspector_tab(frame, root[2], state, density),
        TuiTab::GodModeQa => draw_god_mode_tab(frame, root[2], state, density),
    }

    draw_footer(frame, root[3], root[4], state, density);

    if state.read_model.slash_palette_open {
        draw_slash_palette_overlay(frame, area, state);
    }
    if state.read_model.active_modal.is_some() {
        draw_ui_prompt_modal(frame, area, state);
    }
}

fn recovery_badge(state: &TuiState) -> (String, Color) {
    let t = theme();
    match &state.read_model.recovery {
        RecoveryState::Healthy => ("[OK ✓]".to_string(), t.ok),
        RecoveryState::Canceling { target } => (format!("[CANCEL {} ■]", target.label()), t.warn),
        RecoveryState::NeedsResync {
            expected_seq,
            observed_seq,
        } => (format!("[GAP {expected_seq}->{observed_seq} ⚠]"), t.warn),
        RecoveryState::Compacting => ("[COMPACT 🗜]".to_string(), t.cyan),
        RecoveryState::Errored { .. } => ("[ERR ✗]".to_string(), t.err),
    }
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let t = theme();
    let (badge, badge_c) = recovery_badge(state);
    let sep = || Span::styled(" · ", fg(t.faint));
    let left = Line::from(vec![
        Span::styled(" ◆ OhMyFAVE ", pill(t.accent)),
        Span::raw(" "),
        Span::styled(format!("v{}", env!("CARGO_PKG_VERSION")), fg(t.muted)),
        sep(),
        Span::styled(format!("Pi {PINNED_PI_VERSION}"), fg(t.muted)),
        sep(),
        Span::styled(state.read_model.runtime_mode.clone(), fg(t.accent2)),
        Span::raw("  "),
        Span::styled(badge, bold(badge_c)),
    ]);
    let room = (area.width as usize).saturating_sub(left.width() + 3);
    frame.render_widget(Paragraph::new(left), area);
    if room >= 12 {
        let project = format!("▣ {}", state.project_id);
        let pw = Line::from(project.as_str()).width();
        let mut spans = vec![Span::styled(project, bold(t.text))];
        if room > pw + 8 {
            let path = truncate_left(&state.workspace_dir.display().to_string(), room - pw - 2);
            spans.push(Span::raw("  "));
            spans.push(Span::styled(path, fg(t.muted)));
        }
        spans.push(Span::raw(" "));
        frame.render_widget(
            Paragraph::new(Line::from(spans)).alignment(Alignment::Right),
            area,
        );
    }
}

fn short_title(tab: TuiTab) -> &'static str {
    match tab {
        TuiTab::Launcher => "1 Agent Launcher",
        TuiTab::DagTickets => "2 DAG",
        TuiTab::ApprovalsQa => "3 Approvals",
        TuiTab::DoctorAudit => "4 Doctor",
        TuiTab::ContextTools => "5 Context",
        TuiTab::GodModeQa => "6 God Mode",
    }
}

/// Tab bar: full titles when they fit, otherwise the active tab keeps its full
/// title and the others shorten so all six stay visible.
fn draw_tabs(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let t = theme();
    let active = state.active_tab;
    let width_of = |titles: &[String]| {
        titles.iter().map(|s| s.chars().count() + 2).sum::<usize>() + titles.len() - 1
    };
    let mut titles: Vec<String> = TuiTab::ALL
        .iter()
        .map(|tab| tab.title().to_string())
        .collect();
    if width_of(&titles) > area.width as usize {
        titles = TuiTab::ALL
            .iter()
            .map(|tab| {
                if *tab == active {
                    tab.title()
                } else {
                    short_title(*tab)
                }
                .to_string()
            })
            .collect();
    }
    if width_of(&titles) > area.width as usize {
        titles = TuiTab::ALL
            .iter()
            .map(|tab| {
                if *tab == active {
                    tab.title().to_string()
                } else {
                    tab.title().chars().take(1).collect()
                }
            })
            .collect();
    }
    let tabs = Tabs::new(
        titles
            .into_iter()
            .map(|s| Line::from(format!(" {s} ")))
            .collect::<Vec<_>>(),
    )
    .select(active.index())
    .style(fg(t.muted))
    .highlight_style(pill(t.accent))
    .divider(Span::styled("│", fg(t.border)))
    .padding("", "");
    frame.render_widget(tabs, area);
}

fn draw_footer(
    frame: &mut Frame<'_>,
    status_area: Rect,
    keys_area: Rect,
    state: &TuiState,
    density: LayoutDensity,
) {
    let t = theme();
    let dot = match &state.read_model.recovery {
        RecoveryState::Healthy => t.ok,
        RecoveryState::Errored { .. } => t.err,
        _ => t.warn,
    };
    let status = Line::from(vec![
        Span::styled(" ● ", bold(dot)),
        Span::styled(state.status_message.clone(), fg(t.text)),
    ]);
    frame.render_widget(
        Paragraph::new(status).wrap(Wrap { trim: true }),
        status_area,
    );
    let cancel = format!(
        "cancel {}",
        state.read_model.cancel_target.label().to_lowercase()
    );
    let keys: Vec<(&str, String)> = match density {
        LayoutDensity::Narrow => vec![
            ("1-6", "views".into()),
            ("j/k", "role".into()),
            ("/", "palette".into()),
            ("c", "cancel".into()),
            ("q", "quit".into()),
        ],
        _ => vec![
            ("Tab", "views".into()),
            ("j/k", "role".into()),
            (
                "Enter",
                if state.agent_backend == "native" {
                    "launch Agent".into()
                } else {
                    "launch Pi".into()
                },
            ),
            ("b", format!("backend:{}", state.agent_backend)),
            ("/", "palette".into()),
            ("w", "worker".into()),
            ("x", "tool".into()),
            ("c", cancel),
            ("o", "offline".into()),
            ("a", "approve".into()),
            ("r", "refresh".into()),
            ("q", "quit".into()),
        ],
    };
    frame.render_widget(
        Paragraph::new(key_hints(&keys, keys_area.width as usize)),
        keys_area,
    );
}

// ---------------------------------------------------------------------------
// Launcher
// ---------------------------------------------------------------------------

fn role_detail_lines(state: &TuiState) -> Vec<Line<'static>> {
    let t = theme();
    let Some(rp) = state.selected_role() else {
        return vec![Line::styled("No role profiles loaded.", fg(t.muted))];
    };
    let role = rp.role.to_string();
    let caps: Vec<String> = rp
        .allowed_capabilities
        .iter()
        .map(|c| format!("{c:?}"))
        .collect();
    let denied: Vec<String> = rp
        .denied_capabilities
        .iter()
        .map(|c| format!("{c:?}"))
        .collect();
    let tools: Vec<String> = rp.allowed_tools.iter().cloned().collect();
    let profiles: Vec<String> = rp.allowed_command_profiles.iter().cloned().collect();
    let muted = |s: &str| Span::styled(s.to_string(), fg(t.muted));
    let heading = |s: &str| Line::styled(s.to_string(), bold(t.accent2));
    let list = |items: Vec<String>, empty: &str, color: Color| {
        Line::from(vec![
            Span::raw("  "),
            if items.is_empty() {
                Span::styled(empty.to_string(), fg(t.faint))
            } else {
                Span::styled(items.join(", "), fg(color))
            },
        ])
    };
    vec![
        Line::from(vec![
            muted("Role: "),
            Span::styled(role.clone(), bold(role_color(&role))),
        ]),
        Line::from(vec![
            muted("Description: "),
            Span::raw(rp.description.to_string()),
        ]),
        Line::from(vec![
            muted("Spawn Specialists: "),
            Span::raw(rp.can_spawn_specialists.to_string()),
            Span::styled(" | ", fg(t.faint)),
            muted("Scoped Tools: "),
            Span::raw(if tools.is_empty() {
                "(none)".to_string()
            } else {
                tools.join(", ")
            }),
        ]),
        Line::default(),
        heading("Allowed Capabilities:"),
        list(caps, "(none)", t.ok),
        Line::default(),
        heading("Explicitly Denied:"),
        list(denied, "(default deny)", t.err),
        Line::default(),
        heading("Allowed Command Profiles:"),
        list(profiles, "(none)", t.cyan),
        Line::default(),
        heading("Guarded Pi Runtime Isolation:"),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "--no-builtin-tools --no-extensions --no-skills --no-approve --offline",
                fg(t.cyan),
            ),
        ]),
        Line::from(vec![
            Span::raw("  "),
            muted("Scoped Bridge: "),
            Span::raw("harness-bridge.ts (127.0.0.1 ephemeral token)"),
            Span::styled(" | ", fg(t.faint)),
            muted("Mode: "),
            Span::styled(state.read_model.runtime_mode.clone(), fg(t.accent2)),
            Span::styled(" | ", fg(t.faint)),
            muted("Backend: "),
            Span::styled(
                if state.agent_backend == "native" {
                    "native (ohmyfave-agent)".to_string()
                } else {
                    "pi (guarded Pi CLI)".to_string()
                },
                fg(t.ok),
            ),
        ]),
    ]
}

fn draw_launcher_tab(frame: &mut Frame<'_>, area: Rect, state: &TuiState, density: LayoutDensity) {
    let t = theme();
    let wf_summary_line = if !state.workflows_enabled {
        "Workflows: DISABLED (--workflows-mode disabled); core role guardrails active.".to_string()
    } else {
        format!(
            "Engineering Workflows: {} bundled ({} active/recent runs) — press [/] to filter/run or [Enter] for {}",
            state.workflow_catalog.entries().len(),
            state.workflow_runs.len(),
            if state.agent_backend == "native" {
                "Agent"
            } else {
                "Pi"
            }
        )
    };

    if density == LayoutDensity::Narrow {
        let mut lines = vec![
            styled_line(&format!(
                "Selected Role: {}",
                state
                    .selected_role()
                    .map(|r| r.role.as_str())
                    .unwrap_or("none")
            )),
            styled_line(&wf_summary_line),
            Line::default(),
        ];
        lines.extend(role_detail_lines(state));
        let p = Paragraph::new(lines)
            .block(focus_panel("OhMyFAVE Role Policy & Pi Guard Contract"))
            .wrap(Wrap { trim: false });
        frame.render_widget(p, area);
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(32), Constraint::Percentage(68)])
        .split(area);

    let items: Vec<ListItem<'_>> = state
        .roles
        .iter()
        .enumerate()
        .map(|(i, rp)| {
            let name = rp.role.to_string();
            let c = role_color(&name);
            if i == state.selected_role_idx {
                ListItem::new(Line::from(vec![
                    Span::styled(" ▸ ", bold(t.accent)),
                    Span::styled("● ", fg(c)),
                    Span::styled(name, bold(c)),
                ]))
                .style(Style::new().bg(t.sel_bg))
            } else {
                ListItem::new(Line::from(vec![
                    Span::raw("   "),
                    Span::styled("● ", fg(c)),
                    Span::styled(name, fg(t.text)),
                ]))
            }
        })
        .collect();

    let role_list =
        List::new(items).block(focus_panel("Select Agent Role").title_bottom(Line::styled(
            if cols[0].width >= 30 {
                " j/k select · Enter launch "
            } else {
                " j/k · Enter "
            },
            fg(t.muted),
        )));
    frame.render_widget(role_list, cols[0]);

    let right_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(cols[1]);

    let detail_widget = Paragraph::new(role_detail_lines(state))
        .block(panel("OhMyFAVE Role Policy & Pi Guard Contract"))
        .wrap(Wrap { trim: false });
    frame.render_widget(detail_widget, right_rows[0]);

    let wf_widget = Paragraph::new(launcher_workflow_lines(state, density))
        .block(panel("Engineering Workflows (Catalog & Active Runs)"))
        .wrap(Wrap { trim: false });
    frame.render_widget(wf_widget, right_rows[1]);
}

fn launcher_workflow_lines(state: &TuiState, density: LayoutDensity) -> Vec<Line<'static>> {
    let t = theme();
    if !state.workflows_enabled {
        return vec![
            Line::styled(
                "Engineering workflows disabled (--workflows-mode disabled).",
                fg(t.warn),
            ),
            Line::styled(
                "Role isolation and Pi tool guardrails remain enforced.",
                fg(t.muted),
            ),
        ];
    }
    let active_role = state.selected_role().map(|r| r.role);
    let entries = state.workflow_catalog.entries();
    let entry_spans = |e: &harness_workflow::ResolvedWorkflowEntry| -> Vec<Span<'static>> {
        let (mark, mark_c, cmd_style) = match active_role {
            Some(r) if e.definition.eligible_roles.contains(&r) => ("+", t.ok, bold(t.accent)),
            Some(_) => ("-", t.faint, fg(t.faint)),
            None => ("*", t.muted, bold(t.accent)),
        };
        vec![
            Span::styled(mark, bold(mark_c)),
            Span::styled(
                format!(" /{}", truncate_unicode(&e.resolved_command, 13)),
                cmd_style,
            ),
            Span::styled(
                format!(" ({})", truncate_unicode(&e.definition.category, 10)),
                fg(t.muted),
            ),
        ]
    };
    let mut lines = Vec::new();
    if density == LayoutDensity::Wide {
        let mid = entries.len().div_ceil(2);
        for i in 0..mid {
            let mut spans = entry_spans(entries[i]);
            if let Some(right) = entries.get(i + mid) {
                let w = Line::from(spans.clone()).width();
                spans.push(Span::raw(" ".repeat(32usize.saturating_sub(w) + 2)));
                spans.extend(entry_spans(right));
            }
            lines.push(Line::from(spans));
        }
    } else {
        for e in entries.iter().take(8) {
            lines.push(Line::from(entry_spans(e)));
        }
        if entries.len() > 8 {
            lines.push(styled_line(&format!(
                "  (+{} more; press `/` to browse all)",
                entries.len() - 8
            )));
        }
    }
    lines.push(Line::default());
    if let Some(latest) = state.workflow_runs.first() {
        lines.push(styled_line(&format!(
            "Latest Run: {} /{} [{:?}] — {}",
            latest.run_id,
            latest.resolved_command,
            latest.state,
            truncate_unicode(&latest.summary, 48)
        )));
    } else {
        lines.push(styled_line(
            "Controls: /workflows  /workflow-status  /workflow-resume  /workflow-cancel",
        ));
    }
    lines
}

// ---------------------------------------------------------------------------
// DAG, approvals, context, god mode, doctor
// ---------------------------------------------------------------------------

fn draw_dag_workspace_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &TuiState,
    density: LayoutDensity,
) {
    let mut left_lines = Vec::new();
    left_lines.push(format!(
        "Native Workflow Runs ({}):",
        state.workflow_runs.len()
    ));
    for wf in state.workflow_runs.iter().take(4) {
        let stages: String = wf
            .stages
            .iter()
            .map(|s| {
                let icon = match s.status {
                    StageStatus::Verified => "✓",
                    StageStatus::Running => "▶",
                    StageStatus::Blocked | StageStatus::Failed => "✗",
                    StageStatus::Skipped => "-",
                    StageStatus::Cancelled => "■",
                    StageStatus::Pending => "○",
                };
                format!("{}:[{icon}]", s.id)
            })
            .collect::<Vec<_>>()
            .join(" ");
        left_lines.push(format!(
            "  - {} /{} [{:?}|{:?}] arts={} | {}",
            wf.run_id,
            wf.resolved_command,
            wf.state,
            wf.verdict,
            wf.artifact_paths.len(),
            stages
        ));
    }
    if state.workflow_runs.is_empty() {
        left_lines.push(
            "  (no native workflow runs yet; press `/` or run `ohmyfave workflows run`)".into(),
        );
    }
    left_lines.push(String::new());
    left_lines.push(format!("Durable Runs ({}):", state.runs.len()));
    for r in state.runs.iter().take(6) {
        left_lines.push(format!(
            "  - {} | {} | {:?} | plan={}",
            r.id,
            r.role,
            r.status,
            r.plan_id.as_ref().map(|p| p.as_str()).unwrap_or("-")
        ));
    }
    if state.runs.is_empty() {
        left_lines.push("  (no runs yet; run `ohmyfave run --offline-demo`)".into());
    }
    left_lines.push(String::new());
    left_lines.push(format!("Tickets ({}):", state.tickets.len()));
    for t in state.tickets.iter().take(10) {
        let deps = if t.dependencies.is_empty() {
            "-".into()
        } else {
            t.dependencies
                .iter()
                .map(|d| d.as_str())
                .collect::<Vec<_>>()
                .join(",")
        };
        left_lines.push(format!(
            "  - {} [{:?}] {} deps=[{}] :: {}",
            t.id, t.status, t.role, deps, t.title
        ));
    }
    if state.tickets.is_empty() {
        left_lines.push("  (no tickets yet; run `ohmyfave plan --offline-mock`)".into());
    }

    let left_text = left_lines.join("\n");
    let center_text = render_stream_and_steering(state);
    let right_text = render_compact_side_inspector(state);

    match density {
        LayoutDensity::Wide => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(34),
                    Constraint::Percentage(38),
                    Constraint::Percentage(28),
                ])
                .split(area);
            frame.render_widget(report(&left_text, panel("Live Ticket DAG & Runs")), cols[0]);
            frame.render_widget(
                report(
                    &center_text,
                    focus_panel("Active Execution & Steering Queue"),
                ),
                cols[1],
            );
            frame.render_widget(
                report(&right_text, panel("Context / Approvals Sidecar")),
                cols[2],
            );
        }
        LayoutDensity::Medium => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
                .split(area);
            frame.render_widget(report(&left_text, panel("Live Ticket DAG & Runs")), cols[0]);
            frame.render_widget(
                report(
                    &format!("{center_text}\n\n{right_text}"),
                    focus_panel("Execution Stream & Sidecar"),
                ),
                cols[1],
            );
        }
        LayoutDensity::Narrow => {
            frame.render_widget(
                report(
                    &format!("{left_text}\n\n{}", truncate_unicode(&center_text, 400)),
                    panel("Live Ticket DAG (Compact)"),
                ),
                area,
            );
        }
    }
}

fn render_stream_and_steering(state: &TuiState) -> String {
    let mut lines = Vec::new();
    if let Some(worker) = state.read_model.selected_worker() {
        lines.push(format!(
            "Worker: {} | Role: {} | {} | Seq: {}",
            worker.session_id,
            worker.role,
            phase_badge(worker.phase),
            worker.last_seq
        ));
        lines.push(format!(
            "Ticket: {} | Base SHA: {} | Cand SHA: {}",
            worker.ticket_id.as_deref().unwrap_or("-"),
            worker.base_sha,
            worker.candidate_sha.as_deref().unwrap_or("-")
        ));
        if !worker.pending_steering.is_empty() {
            lines.push(format!(
                "Pending Steering Queue ({}):",
                worker.pending_steering.len()
            ));
            for item in worker.pending_steering.iter().take(4) {
                lines.push(format!("  - [{:?}] {}", item.mode, item.message));
            }
        }
        lines.push(String::new());
        lines.push("Stream Output (coalesced):".into());
        if worker.stream_buffer.is_empty() {
            lines.push("  (idle — awaiting Pi RPC output)".into());
        } else {
            lines.push(worker.stream_buffer.clone());
        }
    } else {
        lines.push("(No active Pi runtime workers attached.)".into());
    }
    lines.join("\n")
}

fn render_compact_side_inspector(state: &TuiState) -> String {
    let rm = &state.read_model;
    let mut lines = Vec::new();
    lines.push(format!(
        "Events Applied: {} (deduped={}, gaps={})",
        rm.total_events_applied, rm.deduped_events, rm.sequence_gaps
    ));
    if let Some(w) = rm.selected_worker() {
        lines.push(format!(
            "Active Tools ({}): {}",
            w.active_tools.len(),
            w.active_tools.join(", ")
        ));
        lines.push(format!(
            "Eligible Deferred ({}): {}",
            w.eligible_tools.len(),
            w.eligible_tools.join(", ")
        ));
        lines.push(format!(
            "Denied ({}): {}",
            w.denied_tools.len(),
            w.denied_tools.join(", ")
        ));
        lines.push(w.usage.format_label());
        lines.push(format!(
            "Compactions: {} {}",
            w.compaction_count,
            w.last_compaction_digest
                .as_deref()
                .map(|d| format!("[COMPACT 🗜 {}]", truncate_unicode(d, 12)))
                .unwrap_or_default()
        ));
    }
    lines.push(String::new());
    lines.push(format!("Critical Notices ({}):", rm.critical_notices.len()));
    for notice in rm.critical_notices.iter().rev().take(5) {
        let icon = match notice.kind {
            CriticalNoticeKind::Approval => "[APPROVAL ⏳]",
            CriticalNoticeKind::Error => "[ERR ✗]",
            CriticalNoticeKind::SequenceGap => "[GAP ⚠]",
            CriticalNoticeKind::Compaction => "[COMPACT 🗜]",
            CriticalNoticeKind::Verification => "[QA ✦]",
        };
        lines.push(format!("  {icon} #{} {}", notice.sequence, notice.summary));
    }
    lines.join("\n")
}

fn draw_approvals_tab(frame: &mut Frame<'_>, area: Rect, state: &TuiState, density: LayoutDensity) {
    let mut left = Vec::new();
    left.push(format!(
        "Verification Gate Results: {} | Audited Tool Events: {}",
        state.gate_results_count, state.tool_events_count
    ));
    left.push(String::new());
    left.push(format!("Operator Approvals ({}):", state.approvals.len()));
    for a in state.approvals.iter().take(10) {
        let consumed = if a.consumed_at.is_some() {
            "[CONSUMED ✓]"
        } else {
            "[ACTIVE ⏳]"
        };
        left.push(format!(
            "  - {} {consumed} op={} scope={} actor={}",
            a.id, a.operation_type, a.scope, a.actor
        ));
    }
    if state.approvals.is_empty() {
        left.push(
            "  (no operator approvals recorded yet; press [a] to record a scoped session grant)"
                .into(),
        );
    }
    let waiting_wf: Vec<_> = state
        .workflow_runs
        .iter()
        .filter(|r| r.state == WorkflowRunState::WaitingApproval)
        .collect();
    if !waiting_wf.is_empty() {
        left.push(String::new());
        left.push(format!(
            "Workflow Runs Awaiting Approval ({}):",
            waiting_wf.len()
        ));
        for w in waiting_wf.iter().take(4) {
            left.push(format!(
                "  - [WF WAIT ⏳] {} /{} ({}) — `/workflow-approve {}`",
                w.run_id,
                w.resolved_command,
                truncate_unicode(&w.summary, 36),
                w.run_id
            ));
        }
    }

    let mut right = Vec::new();
    right.push(format!(
        "PM Plan Revision Diffs ({}):",
        state.read_model.pm_diffs.len()
    ));
    if state.read_model.pm_diffs.is_empty() {
        right.push("  (no pending PM revision diffs)".into());
    } else {
        for diff in &state.read_model.pm_diffs {
            right.push(format!(
                "  rev {} -> rev {} [approval_required={}]: {}",
                diff.from_rev, diff.to_rev, diff.requires_approval, diff.summary
            ));
        }
    }

    if density == LayoutDensity::Narrow {
        frame.render_widget(
            report(
                &format!("{}\n\n{}", left.join("\n"), right.join("\n")),
                focus_panel("Approvals & Independent QA Gates"),
            ),
            area,
        );
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);
    frame.render_widget(
        report(
            &left.join("\n"),
            focus_panel("Approvals & Independent QA Gates"),
        ),
        cols[0],
    );
    frame.render_widget(
        report(&right.join("\n"), panel("PM Plan Revision Diffs")),
        cols[1],
    );
}

fn draw_context_inspector_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &TuiState,
    density: LayoutDensity,
) {
    let mut cap_lines = Vec::new();
    if let Some(w) = state.read_model.selected_worker() {
        cap_lines.push(format!(
            "Session: {} | Role: {} | Phase: {}",
            w.session_id,
            w.role,
            phase_badge(w.phase)
        ));
        cap_lines.push(format!("Usage: {}", w.usage.format_label()));
        cap_lines.push(format!(
            "Compactions: {} | Checkpoint Digest: {}",
            w.compaction_count,
            w.last_compaction_digest.as_deref().unwrap_or("(none)")
        ));
        cap_lines.push(String::new());
        cap_lines.push(format!("ACTIVE TOOLS ({}):", w.active_tools.len()));
        cap_lines.push(format!("  {}", join_or_none(&w.active_tools)));
        cap_lines.push(format!("ELIGIBLE DEFERRED ({}):", w.eligible_tools.len()));
        cap_lines.push(format!("  {}", join_or_none(&w.eligible_tools)));
        cap_lines.push(format!("DENIED BY POLICY ({}):", w.denied_tools.len()));
        cap_lines.push(format!("  {}", join_or_none(&w.denied_tools)));
    } else {
        cap_lines.push(
            "(No worker selected; launch or attach a session to inspect capabilities.)".into(),
        );
    }

    let mut timeline_lines = Vec::new();
    timeline_lines.push(format!(
        "Tool Timeline ({} records, [x] toggles expand):",
        state.read_model.tool_timeline.len()
    ));
    for rec in state.read_model.tool_timeline.iter().rev().take(12) {
        let marker = if rec.expanded { "▼" } else { "▶" };
        timeline_lines.push(format!(
            "  {marker} [{}] {}.{} — {}",
            rec.status, rec.server_id, rec.tool_name, rec.summary
        ));
        if rec.expanded && !rec.expanded_preview.is_empty() {
            timeline_lines.push(format!(
                "      result: {}",
                truncate_unicode(&rec.expanded_preview, 180)
            ));
        }
    }

    if density == LayoutDensity::Narrow {
        frame.render_widget(
            report(
                &format!("{}\n\n{}", cap_lines.join("\n"), timeline_lines.join("\n")),
                focus_panel("Context & Capability Inspector"),
            ),
            area,
        );
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);
    frame.render_widget(
        report(
            &cap_lines.join("\n"),
            focus_panel("Context, Usage & Tool Capabilities"),
        ),
        cols[0],
    );
    frame.render_widget(
        report(
            &timeline_lines.join("\n"),
            panel("Compact Sanitized Tool Timeline"),
        ),
        cols[1],
    );
}

fn draw_god_mode_tab(frame: &mut Frame<'_>, area: Rect, state: &TuiState, density: LayoutDensity) {
    let mut workers_lines = Vec::new();
    let focused_id = state.read_model.selected_worker_id.as_deref();
    workers_lines.push(format!(
        "Multi-Worker Dashboard ({} active) | Cancel Target: [{}]",
        state.read_model.workers.len(),
        state.read_model.cancel_target.label()
    ));
    for (id, w) in &state.read_model.workers {
        let marker = if focused_id == Some(id.as_str()) {
            "*FOCUS* "
        } else {
            "        "
        };
        workers_lines.push(format!(
            "{marker}{} | role={} | {} | ticket={} | seq={}",
            id,
            w.role,
            phase_badge(w.phase),
            w.ticket_id.as_deref().unwrap_or("-"),
            w.last_seq
        ));
    }
    if state.read_model.workers.is_empty() {
        workers_lines.push("  (no worker sessions registered in read model)".into());
    }

    if let Some(w) = state.read_model.selected_worker() {
        workers_lines.push(String::new());
        workers_lines.push(format!(
            "Focused Drilldown: {} (verdict={})",
            w.session_id,
            w.latest_verdict.as_deref().unwrap_or("pending")
        ));
        if !w.blockers.is_empty() {
            workers_lines.push(format!("Blockers: {}", w.blockers.join("; ")));
        }
    }

    let mut qa_lines = Vec::new();
    qa_lines.push(format!(
        "SHA-Bound QA Verification Matrix ({}):",
        state.read_model.qa_sha_matrix.len()
    ));
    for row in &state.read_model.qa_sha_matrix {
        let badge = match (row.stale, row.passed) {
            (true, _) => "[STALE ⚠]",
            (false, Some(true)) => "[PASS ✓]",
            (false, Some(false)) => "[FAIL ✗]",
            (false, None) => "[PENDING ⏳]",
        };
        qa_lines.push(format!(
            "  {} {} | profile={} | cand={} verified={}",
            badge,
            row.ticket_id,
            row.profile,
            row.candidate_sha,
            row.verified_sha.as_deref().unwrap_or("none")
        ));
    }

    if density == LayoutDensity::Narrow {
        frame.render_widget(
            report(
                &format!("{}\n\n{}", workers_lines.join("\n"), qa_lines.join("\n")),
                focus_panel("God Mode & SHA QA Matrix"),
            ),
            area,
        );
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(54), Constraint::Percentage(46)])
        .split(area);
    frame.render_widget(
        report(
            &workers_lines.join("\n"),
            focus_panel("God Mode Worker Drilldown"),
        ),
        cols[0],
    );
    frame.render_widget(
        report(
            &qa_lines.join("\n"),
            panel("Candidate-SHA Evidence & QA Matrix"),
        ),
        cols[1],
    );
}

fn draw_doctor_tab(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let t = theme();
    let d = &state.doctor;
    let body = format!(
        "Runtime Mode:       {}\n\
         Agent Backend:      {}\n\
         Workflows Mode:     {}\n\
         Git CLI:            {} ({})\n\
         Pi CLI (0.85.1):    {} ({})\n\
         Native Agent CLI:   {} ({})\n\
         Isolation Backend:  {} (verified={})\n\
         Vetted MCP Servers: {}\n\
         Loaded Skills:      {}\n\
         GITHUB_TOKEN set:   {}\n\
         LLM Key set:        {}\n\
         Providers ({}/{}):  {}\n\
         Event Recovery:     {:?} (deduped={}, gaps={})\n\n\
         Durable State Dir:  {}\n\
         Fail-Closed Rule:   Unverified host environments cannot execute live external writes.",
        state.read_model.runtime_mode,
        state.agent_backend,
        if state.workflows_enabled {
            format!(
                "enabled ({} bundled)",
                state.workflow_catalog.entries().len()
            )
        } else {
            "disabled (--workflows-mode disabled)".into()
        },
        if d.git_ok {
            "[OK ✓]"
        } else {
            "[MISSING ✗]"
        },
        d.git_detail,
        if d.pi_ok { "[OK ✓]" } else { "[CHECK ⚠]" },
        d.pi_detail,
        if d.native_agent_ok {
            "[OK ✓]"
        } else {
            "[CHECK ⚠]"
        },
        d.native_agent_detail,
        d.isolation_kind,
        d.isolation_verified,
        d.mcp_count,
        d.skills_count,
        d.github_token_present,
        d.llm_key_present,
        d.connected_providers.len(),
        d.providers_total,
        if d.connected_providers.is_empty() {
            "none (run /login)".to_string()
        } else {
            d.connected_providers.join(", ")
        },
        state.read_model.recovery,
        state.read_model.deduped_events,
        state.read_model.sequence_gaps,
        state.state_dir.display(),
    );
    let mut lines = vec![
        Line::styled("Environment & Security Readiness", bold(t.accent2)),
        Line::default(),
    ];
    lines.extend(styled(&body).lines);
    let p = Paragraph::new(lines)
        .block(focus_panel("Doctor & Fail-Closed Audit"))
        .wrap(Wrap { trim: false });
    frame.render_widget(p, area);
}

// ---------------------------------------------------------------------------
// Overlays
// ---------------------------------------------------------------------------

fn draw_slash_palette_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let t = theme();
    let popup = centered_rect(area, 78, 66);
    frame.render_widget(Clear, popup);
    let inner_w = popup.width.saturating_sub(2) as usize;
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" ❯ ", bold(t.accent)),
            Span::styled(format!("/{}", state.read_model.slash_filter), bold(t.text)),
            Span::styled("▍", fg(t.accent)),
        ]),
        Line::default(),
    ];
    let max_items = popup.height.saturating_sub(5) as usize;
    let entries = state.filtered_all_slash_commands();
    let cmd_w = entries
        .iter()
        .map(|e| e.command.chars().count())
        .max()
        .unwrap_or(0)
        .min(24);
    for entry in entries.iter().take(max_items.max(4)) {
        let cmd = entry.command.to_string();
        let pad = cmd_w.saturating_sub(cmd.chars().count());
        let desc_room = inner_w.saturating_sub(cmd_w + 6);
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(cmd, bold(t.accent)),
            Span::raw(" ".repeat(pad + 2)),
            Span::styled(truncate_unicode(&entry.description, desc_room), fg(t.muted)),
        ]));
    }
    if entries.is_empty() {
        lines.push(Line::styled(
            "   (no matching commands)",
            fg(t.faint).add_modifier(Modifier::ITALIC),
        ));
    }
    let widget = Paragraph::new(lines).block(
        framed("Slash Command & Workflow Palette", t.accent, t.accent).title_bottom(
            Line::styled(" type to filter · Enter run · Esc close ", fg(t.muted)).right_aligned(),
        ),
    );
    frame.render_widget(widget, popup);
}

fn draw_ui_prompt_modal(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some(ref modal) = state.read_model.active_modal else {
        return;
    };
    let t = theme();
    let popup = centered_rect(area, 76, 52);
    frame.render_widget(Clear, popup);
    let head = |label: &str, c: Color| {
        Line::from(vec![
            Span::styled(label.to_string(), bold(c)),
            Span::styled(format!(" ({})", modal.request_id), fg(t.faint)),
        ])
    };
    let key = |k: &str, c: Color| Span::styled(format!(" {k} "), pill(c));
    let muted = |s: &str| Span::styled(s.to_string(), fg(t.muted));
    let mut border = t.accent;
    let mut lines: Vec<Line<'static>> = Vec::new();
    match &modal.kind {
        UiPromptModalKind::Confirm { title, message } => {
            border = t.warn;
            lines.push(head("CONFIRM REQUIRED", t.warn));
            lines.push(Line::default());
            lines.push(Line::styled(title.clone(), bold(t.text)));
            lines.push(Line::default());
            lines.extend(message.lines().map(|l| Line::raw(l.to_string())));
            lines.push(Line::default());
            lines.push(Line::from(vec![
                key("y", t.ok),
                muted(" Confirm    "),
                key("n", t.err),
                muted(" Decline (Esc)"),
            ]));
        }
        UiPromptModalKind::Select { title, options } => {
            lines.push(head("SELECT", t.accent));
            lines.push(Line::default());
            lines.push(Line::styled(title.clone(), bold(t.text)));
            lines.push(Line::default());
            for (i, opt) in options.iter().enumerate() {
                if i == modal.selected_option_idx {
                    lines.push(
                        Line::from(vec![
                            Span::styled(" ▸ ", bold(t.accent)),
                            Span::styled(opt.clone(), bold(t.text)),
                        ])
                        .style(Style::new().bg(t.sel_bg)),
                    );
                } else {
                    lines.push(Line::from(vec![
                        Span::raw("   "),
                        Span::styled(opt.clone(), fg(t.muted)),
                    ]));
                }
            }
            lines.push(Line::default());
            lines.push(Line::from(vec![
                key("Enter", t.accent),
                muted(" Submit    "),
                key("Esc", t.border),
                muted(" Cancel"),
            ]));
        }
        UiPromptModalKind::Input { title, placeholder } => {
            lines.push(head("INPUT", t.accent));
            lines.push(Line::default());
            lines.push(Line::styled(title.clone(), bold(t.text)));
            lines.push(Line::from(vec![
                muted("Placeholder: "),
                Span::raw(placeholder.as_deref().unwrap_or("-").to_string()),
            ]));
            lines.push(Line::from(vec![
                muted("Value: "),
                Span::styled(modal.input_buffer.clone(), bold(t.text)),
                Span::styled("▍", fg(t.accent)),
            ]));
        }
        UiPromptModalKind::Editor { title, prefill } => {
            lines.push(head("EDITOR", t.accent));
            lines.push(Line::default());
            lines.push(Line::styled(title.clone(), bold(t.text)));
            lines.push(Line::from(vec![
                muted("Prefill: "),
                Span::raw(prefill.as_deref().unwrap_or("-").to_string()),
            ]));
        }
    }
    let widget = Paragraph::new(lines)
        .block(framed("Pi Interactive UI Request", border, border))
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

fn centered_rect(r: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(v[1])[1]
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "(none)".into()
    } else {
        items.join(", ")
    }
}

pub fn render_snapshot_for_worker_test(w: &WorkerProjection) -> String {
    format!("{} {}", w.session_id, phase_badge(w.phase))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn styling_keeps_report_text_and_colors_badges_labels_and_roles() {
        let t = theme();
        let line = styled_line("Worker: s1 | Role: back-end | [RUN ▶] | Seq: 4");
        assert_eq!(
            text_of(&line),
            "Worker: s1 | Role: back-end | [RUN ▶] | Seq: 4"
        );
        fn find<'a>(l: &Line<'a>, s: &str) -> Option<Span<'a>> {
            l.spans.iter().find(|x| x.content == s).cloned()
        }
        assert_eq!(find(&line, "Worker:").unwrap().style.fg, Some(t.muted));
        assert_eq!(
            find(&line, "back-end").unwrap().style.fg,
            Some(role_color("back-end"))
        );
        assert_eq!(find(&line, "[RUN ▶]").unwrap().style.fg, Some(t.accent));

        let heading = styled_line("Tickets (2):");
        assert_eq!(heading.spans[0].style.fg, Some(t.accent2));
        let hint = styled_line("  (no runs yet; run `ohmyfave run --offline-demo`)");
        assert_eq!(hint.spans[0].style.fg, Some(t.faint));

        let bullet = styled_line("  - apr-1 [CONSUMED ✓] op=x role=testing");
        assert_eq!(text_of(&bullet), "  • apr-1 [CONSUMED ✓] op=x role=testing");
        assert_eq!(find(&bullet, "[CONSUMED ✓]").unwrap().style.fg, Some(t.ok));
        assert_eq!(
            find(&bullet, "testing").unwrap().style.fg,
            Some(role_color("testing"))
        );

        let focus = styled_line("*FOCUS* sess-a | role=back-end");
        assert_eq!(text_of(&focus), "*FOCUS* sess-a | role=back-end");
        let code = styled_line("Run `ohmyfave plan` first");
        assert_eq!(
            find(&code, "`ohmyfave plan`").unwrap().style.fg,
            Some(t.cyan)
        );
        assert_eq!(
            text_of(&styled_line("Usage: est. (chars_div_4): 512 tok")),
            "Usage: est. (chars_div_4): 512 tok"
        );
    }

    #[test]
    fn left_truncation_keeps_the_path_tail() {
        assert_eq!(truncate_left("/a/b", 10), "/a/b");
        let s = truncate_left("/home/user/projects/very/long/workspace", 16);
        assert!(s.starts_with('…') && s.ends_with("workspace"));
        assert!(Line::from(s.as_str()).width() <= 16);
    }
}
