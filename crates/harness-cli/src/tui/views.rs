use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Tabs, Wrap};

use harness_pi::{PINNED_PI_VERSION, RuntimePhase};
use harness_workflow::{StageStatus, WorkflowRunState};

use crate::tui::read_model::{
    CriticalNoticeKind, RecoveryState, UiPromptModalKind, WorkerProjection,
};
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

pub fn draw_ui(frame: &mut Frame<'_>, state: &TuiState) {
    let area = frame.area();
    let density = LayoutDensity::from_width(area.width);

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(if density == LayoutDensity::Narrow {
                4
            } else {
                3
            }),
        ])
        .split(area);

    let recovery_badge = match &state.read_model.recovery {
        RecoveryState::Healthy => "[OK ✓]".to_string(),
        RecoveryState::Canceling { target } => format!("[CANCEL {} ■]", target.label()),
        RecoveryState::NeedsResync {
            expected_seq,
            observed_seq,
        } => format!("[GAP {expected_seq}->{observed_seq} ⚠]"),
        RecoveryState::Compacting => "[COMPACT 🗜]".to_string(),
        RecoveryState::Errored { .. } => "[ERR ✗]".to_string(),
    };

    let banner_detail = format!(
        "  v{} | Pi {} | mode={} | {} | Proj: {} | {}",
        env!("CARGO_PKG_VERSION"),
        PINNED_PI_VERSION,
        state.read_model.runtime_mode,
        recovery_badge,
        state.project_id,
        truncate_unicode(
            &state.workspace_dir.display().to_string(),
            area.width.saturating_sub(48).max(16) as usize
        )
    );

    let banner = Paragraph::new(Line::from(vec![
        Span::styled(
            " OhMyFAVE ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(banner_detail),
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Control Plane"),
    );
    frame.render_widget(banner, root[0]);

    let titles: Vec<Line<'_>> = TuiTab::ALL.iter().map(|t| Line::from(t.title())).collect();
    let tabs = Tabs::new(titles)
        .select(state.active_tab.index())
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .block(Block::default().borders(Borders::ALL).title("Views"));
    frame.render_widget(tabs, root[1]);

    match state.active_tab {
        TuiTab::Launcher => draw_launcher_tab(frame, root[2], state, density),
        TuiTab::DagTickets => draw_dag_workspace_tab(frame, root[2], state, density),
        TuiTab::ApprovalsQa => draw_approvals_tab(frame, root[2], state, density),
        TuiTab::DoctorAudit => draw_doctor_tab(frame, root[2], state),
        TuiTab::ContextTools => draw_context_inspector_tab(frame, root[2], state, density),
        TuiTab::GodModeQa => draw_god_mode_tab(frame, root[2], state, density),
    }

    let footer_text = if density == LayoutDensity::Narrow {
        format!(
            "{}\n[1-6/Tab] Views [j/k] Role [/] Palette [c] Cancel [q] Quit",
            truncate_unicode(&state.status_message, area.width.saturating_sub(4) as usize)
        )
    } else {
        format!(
            "{}\nKeys: [1-6/Tab] Views  [j/k] Select Role  [w] Cycle Worker  [/] Slash Palette  [x] Toggle Tool  [c] Cancel Target ({})  [Enter] Launch Pi  [o] Offline Check  [a] Approve  [r] Refresh  [q] Quit",
            state.status_message,
            state.read_model.cancel_target.label()
        )
    };

    let footer = Paragraph::new(footer_text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Status & Keys"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(footer, root[3]);

    if state.read_model.slash_palette_open {
        draw_slash_palette_overlay(frame, area, state);
    }
    if state.read_model.active_modal.is_some() {
        draw_ui_prompt_modal(frame, area, state);
    }
}

fn draw_launcher_tab(frame: &mut Frame<'_>, area: Rect, state: &TuiState, density: LayoutDensity) {
    let detail = if let Some(rp) = state.selected_role() {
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
        format!(
            "Role: {}\nDescription: {}\nSpawn Specialists: {} | Scoped Tools: {}\n\nAllowed Capabilities:\n  {}\n\nExplicitly Denied:\n  {}\n\nAllowed Command Profiles:\n  {}\n\nGuarded Pi Runtime Isolation:\n  --no-builtin-tools --no-extensions --no-skills --no-approve --offline\n  Scoped Bridge: harness-bridge.ts (127.0.0.1 ephemeral token) | Mode: {}",
            rp.role,
            rp.description,
            rp.can_spawn_specialists,
            if tools.is_empty() {
                "(none)".into()
            } else {
                tools.join(", ")
            },
            if caps.is_empty() {
                "(none)".into()
            } else {
                caps.join(", ")
            },
            if denied.is_empty() {
                "(default deny)".into()
            } else {
                denied.join(", ")
            },
            if profiles.is_empty() {
                "(none)".into()
            } else {
                profiles.join(", ")
            },
            state.read_model.runtime_mode
        )
    } else {
        "No role profiles loaded.".into()
    };

    let wf_summary_line = if !state.workflows_enabled {
        "Workflows: DISABLED (--workflows-mode disabled); core role guardrails active.".to_string()
    } else {
        format!(
            "Engineering Workflows: {} bundled ({} active/recent runs) — press [/] to filter/run or [Enter] for Pi",
            state.workflow_catalog.entries().len(),
            state.workflow_runs.len()
        )
    };

    if density == LayoutDensity::Narrow {
        let p = Paragraph::new(format!(
            "Selected Role: {}\n{wf_summary_line}\n\n{detail}",
            state
                .selected_role()
                .map(|r| r.role.as_str())
                .unwrap_or("none")
        ))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("OhMyFAVE Role Policy & Pi Guard Contract"),
        )
        .wrap(Wrap { trim: true });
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
            let prefix = if i == state.selected_role_idx {
                "> "
            } else {
                "  "
            };
            let style = if i == state.selected_role_idx {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(format!("{prefix}{}", rp.role)).style(style)
        })
        .collect();

    let role_list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title("Select Agent Role"),
    );
    frame.render_widget(role_list, cols[0]);

    let right_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(cols[1]);

    let detail_widget = Paragraph::new(detail)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("OhMyFAVE Role Policy & Pi Guard Contract"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(detail_widget, right_rows[0]);

    let wf_body = render_launcher_workflows_panel(state, density);
    let wf_widget = Paragraph::new(wf_body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Engineering Workflows (Catalog & Active Runs)"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(wf_widget, right_rows[1]);
}

fn render_launcher_workflows_panel(state: &TuiState, density: LayoutDensity) -> String {
    if !state.workflows_enabled {
        return "Engineering workflows disabled (--workflows-mode disabled).\nRole isolation and Pi tool guardrails remain enforced."
            .into();
    }
    let active_role = state.selected_role().map(|r| r.role);
    let mut lines = Vec::new();
    let entries = state.workflow_catalog.entries();
    let format_entry = |e: &harness_workflow::ResolvedWorkflowEntry| {
        let mark = match active_role {
            Some(r) if e.definition.eligible_roles.contains(&r) => "+",
            Some(_) => "-",
            None => "*",
        };
        format!(
            "{mark} /{} ({})",
            truncate_unicode(&e.resolved_command, 13),
            truncate_unicode(&e.definition.category, 10)
        )
    };
    if density == LayoutDensity::Wide {
        let mid = entries.len().div_ceil(2);
        for i in 0..mid {
            let left = format_entry(entries[i]);
            let right = entries
                .get(i + mid)
                .map(|r| format_entry(r))
                .unwrap_or_default();
            if right.is_empty() {
                lines.push(left);
            } else {
                lines.push(format!("{left:<32}  {right}"));
            }
        }
    } else {
        for e in entries.iter().take(8) {
            lines.push(format_entry(e));
        }
        if entries.len() > 8 {
            lines.push(format!(
                "  (+{} more; press `/` to browse all)",
                entries.len() - 8
            ));
        }
    }
    lines.push(String::new());
    if let Some(latest) = state.workflow_runs.first() {
        lines.push(format!(
            "Latest Run: {} /{} [{:?}] — {}",
            latest.run_id,
            latest.resolved_command,
            latest.state,
            truncate_unicode(&latest.summary, 48)
        ));
    } else {
        lines.push(
            "Controls: /workflows  /workflow-status  /workflow-resume  /workflow-cancel".into(),
        );
    }
    lines.join("\n")
}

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
            frame.render_widget(
                Paragraph::new(left_lines.join("\n"))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("Live Ticket DAG & Runs"),
                    )
                    .wrap(Wrap { trim: true }),
                cols[0],
            );
            frame.render_widget(
                Paragraph::new(center_text)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("Active Execution & Steering Queue"),
                    )
                    .wrap(Wrap { trim: true }),
                cols[1],
            );
            frame.render_widget(
                Paragraph::new(right_text)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("Context / Approvals Sidecar"),
                    )
                    .wrap(Wrap { trim: true }),
                cols[2],
            );
        }
        LayoutDensity::Medium => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
                .split(area);
            frame.render_widget(
                Paragraph::new(left_lines.join("\n"))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("Live Ticket DAG & Runs"),
                    )
                    .wrap(Wrap { trim: true }),
                cols[0],
            );
            frame.render_widget(
                Paragraph::new(format!("{center_text}\n\n{right_text}"))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("Execution Stream & Sidecar"),
                    )
                    .wrap(Wrap { trim: true }),
                cols[1],
            );
        }
        LayoutDensity::Narrow => {
            frame.render_widget(
                Paragraph::new(format!(
                    "{}\n\n{}",
                    left_lines.join("\n"),
                    truncate_unicode(&center_text, 400)
                ))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("Live Ticket DAG (Compact)"),
                )
                .wrap(Wrap { trim: true }),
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
        lines.push("No active Pi runtime workers attached.".into());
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
            Paragraph::new(format!("{}\n\n{}", left.join("\n"), right.join("\n")))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("Approvals & Independent QA Gates"),
                )
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);
    frame.render_widget(
        Paragraph::new(left.join("\n"))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Approvals & Independent QA Gates"),
            )
            .wrap(Wrap { trim: true }),
        cols[0],
    );
    frame.render_widget(
        Paragraph::new(right.join("\n"))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("PM Plan Revision Diffs"),
            )
            .wrap(Wrap { trim: true }),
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
        cap_lines
            .push("No worker selected; launch or attach a session to inspect capabilities.".into());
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
            Paragraph::new(format!(
                "{}\n\n{}",
                cap_lines.join("\n"),
                timeline_lines.join("\n")
            ))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Context & Capability Inspector"),
            )
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);
    frame.render_widget(
        Paragraph::new(cap_lines.join("\n"))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Context, Usage & Tool Capabilities"),
            )
            .wrap(Wrap { trim: true }),
        cols[0],
    );
    frame.render_widget(
        Paragraph::new(timeline_lines.join("\n"))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Compact Sanitized Tool Timeline"),
            )
            .wrap(Wrap { trim: true }),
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
            Paragraph::new(format!(
                "{}\n\n{}",
                workers_lines.join("\n"),
                qa_lines.join("\n")
            ))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("God Mode & SHA QA Matrix"),
            )
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(54), Constraint::Percentage(46)])
        .split(area);
    frame.render_widget(
        Paragraph::new(workers_lines.join("\n"))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("God Mode Worker Drilldown"),
            )
            .wrap(Wrap { trim: true }),
        cols[0],
    );
    frame.render_widget(
        Paragraph::new(qa_lines.join("\n"))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Candidate-SHA Evidence & QA Matrix"),
            )
            .wrap(Wrap { trim: true }),
        cols[1],
    );
}

fn draw_doctor_tab(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let d = &state.doctor;
    let body = format!(
        "Environment & Security Readiness\n\n\
         Runtime Mode:       {}\n\
         Workflows Mode:     {}\n\
         Git CLI:            {} ({})\n\
         Pi CLI (0.85.1):    {} ({})\n\
         Isolation Backend:  {} (verified={})\n\
         Vetted MCP Servers: {}\n\
         Loaded Skills:      {}\n\
         GITHUB_TOKEN set:   {}\n\
         LLM Key set:        {}\n\
         Event Recovery:     {:?} (deduped={}, gaps={})\n\n\
         Durable State Dir:  {}\n\
         Fail-Closed Rule:   Unverified host environments cannot execute live external writes.",
        state.read_model.runtime_mode,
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
        d.isolation_kind,
        d.isolation_verified,
        d.mcp_count,
        d.skills_count,
        d.github_token_present,
        d.llm_key_present,
        state.read_model.recovery,
        state.read_model.deduped_events,
        state.read_model.sequence_gaps,
        state.state_dir.display(),
    );

    let p = Paragraph::new(body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Doctor & Fail-Closed Audit"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(p, area);
}

fn draw_slash_palette_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let popup = centered_rect(area, 78, 66);
    frame.render_widget(Clear, popup);
    let mut lines = vec![
        format!("Filter: /{}", state.read_model.slash_filter),
        String::new(),
    ];
    let max_items = popup.height.saturating_sub(5) as usize;
    for entry in state
        .filtered_all_slash_commands()
        .into_iter()
        .take(max_items.max(4))
    {
        lines.push(format!(
            "  {} — {}",
            entry.command,
            truncate_unicode(&entry.description, popup.width.saturating_sub(24) as usize)
        ));
    }
    let widget = Paragraph::new(lines.join("\n"))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Slash Command & Workflow Palette (/ filter, Enter run, Esc close)"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(widget, popup);
}

fn draw_ui_prompt_modal(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some(ref modal) = state.read_model.active_modal else {
        return;
    };
    let popup = centered_rect(area, 76, 52);
    frame.render_widget(Clear, popup);
    let body = match &modal.kind {
        UiPromptModalKind::Confirm { title, message } => {
            format!(
                "CONFIRM REQUIRED ({})\n\n{}\n\n{}\n\n[y] Confirm  [n/Esc] Decline",
                modal.request_id, title, message
            )
        }
        UiPromptModalKind::Select { title, options } => {
            let mut opts = String::new();
            for (i, opt) in options.iter().enumerate() {
                let p = if i == modal.selected_option_idx {
                    "> "
                } else {
                    "  "
                };
                opts.push_str(&format!("{p}{opt}\n"));
            }
            format!(
                "SELECT ({})\n\n{title}\n\n{opts}\n[Enter] Submit  [Esc] Cancel",
                modal.request_id
            )
        }
        UiPromptModalKind::Input { title, placeholder } => {
            format!(
                "INPUT ({})\n\n{title}\nPlaceholder: {}\nValue: {}",
                modal.request_id,
                placeholder.as_deref().unwrap_or("-"),
                modal.input_buffer
            )
        }
        UiPromptModalKind::Editor { title, prefill } => {
            format!(
                "EDITOR ({})\n\n{title}\nPrefill: {}",
                modal.request_id,
                prefill.as_deref().unwrap_or("-")
            )
        }
    };
    let widget = Paragraph::new(body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Pi Interactive UI Request (Structured Modal)"),
        )
        .wrap(Wrap { trim: true });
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
