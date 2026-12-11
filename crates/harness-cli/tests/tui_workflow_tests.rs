use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use harness_cli::tui::read_model::{
    CriticalNoticeKind, MAX_STREAM_BUFFER_BYTES, PmRevisionDiff, RecoveryState, SteerMode,
    TuiEventReducer, UiPromptModal, UsageDisplay,
};
use harness_cli::tui::{TuiState, TuiTab, render_snapshot_lines};
use harness_core::{HarnessError, Role, RunId, SessionId, TicketId};
use harness_pi::{RuntimeEventEnvelope, RuntimeEventKind};
use harness_policy::Redactor;
use serde_json::json;
use uuid::Uuid;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("ohmyfave-tui-wf-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_event(
    event_id: &str,
    sequence: u64,
    session_id: &str,
    kind: RuntimeEventKind,
    payload: serde_json::Value,
) -> RuntimeEventEnvelope {
    RuntimeEventEnvelope {
        schema_version: 1,
        event_id: event_id.into(),
        sequence,
        run_id: RunId::new("run-tui-wf").unwrap(),
        task_id: Some(TicketId::new("TKT-301").unwrap()),
        session_id: SessionId::new(session_id).unwrap(),
        attempt_id: "att-1".into(),
        timestamp: Utc::now(),
        kind,
        payload,
    }
}

#[test]
fn tui_reducer_handles_dedupe_sequence_gaps_bursts_and_custom_ui_rejection() {
    let tmp = TempDir::new();
    let mut state = TuiState::load("proj-wf", &tmp.0, &tmp.0.join("state"), None).unwrap();
    let redactor = Redactor::default();

    // 1. Dedupe & sequence gap recovery.
    let e1 = make_event(
        "evt-1",
        1,
        "sess-be-1",
        RuntimeEventKind::TurnStarted,
        json!({ "role": "back-end", "base_sha": "abcdef1", "candidate_sha": "1234567" }),
    );
    assert!(TuiEventReducer::apply(
        &mut state.read_model,
        &e1,
        &redactor
    ));
    assert!(!TuiEventReducer::apply(
        &mut state.read_model,
        &e1,
        &redactor
    ));
    assert_eq!(state.read_model.deduped_events, 1);

    let gap = make_event(
        "evt-gap",
        7,
        "sess-be-1",
        RuntimeEventKind::MessageDelta,
        json!({ "role": "back-end", "delta": "hello " }),
    );
    assert!(TuiEventReducer::apply(
        &mut state.read_model,
        &gap,
        &redactor
    ));
    assert_eq!(state.read_model.sequence_gaps, 1);
    assert!(matches!(
        state.read_model.recovery,
        RecoveryState::NeedsResync {
            expected_seq: 2,
            observed_seq: 7
        }
    ));

    // 2. 1,000-event delta burst stays bounded and retains critical approval & error notices.
    let mut seq = 8;
    for i in 0..1000 {
        if i == 250 {
            let approval = make_event(
                "evt-crit-app",
                seq,
                "sess-be-1",
                RuntimeEventKind::ApprovalRequested,
                json!({ "role": "back-end", "summary": "Approve contract change" }),
            );
            TuiEventReducer::apply(&mut state.read_model, &approval, &redactor);
            seq += 1;
        }
        let delta = make_event(
            &format!("evt-d-{i}"),
            seq,
            "sess-be-1",
            RuntimeEventKind::MessageDelta,
            json!({
                "role": "back-end",
                "delta": format!("chunk-{i} 日本語 🚀 secret=ghp_1234567890abcdef1234567890\n")
            }),
        );
        TuiEventReducer::apply(&mut state.read_model, &delta, &redactor);
        seq += 1;
    }

    let worker = state.read_model.workers.get("sess-be-1").unwrap();
    assert!(worker.stream_buffer.len() <= MAX_STREAM_BUFFER_BYTES);
    assert!(!worker.stream_buffer.contains("ghp_1234567890abcdef"));
    assert!(worker.stream_buffer.contains("[REDACTED]"));
    assert!(
        state
            .read_model
            .critical_notices
            .iter()
            .any(|n| n.kind == CriticalNoticeKind::Approval
                && n.summary.contains("Approve contract"))
    );
    assert!(
        state
            .read_model
            .critical_notices
            .iter()
            .any(|n| n.kind == CriticalNoticeKind::SequenceGap)
    );

    // 3. UiPromptModal rejects unsupported/custom UI factories fail-closed, accepts Confirm.
    let bad_modal = UiPromptModal::from_raw_rpc(&json!({
        "type": "extension_ui_request",
        "id": "ui-custom",
        "method": "custom"
    }))
    .unwrap_err();
    assert!(matches!(bad_modal, HarnessError::PolicyDenied(_)));

    let ok_modal = UiPromptModal::from_raw_rpc(&json!({
        "id": "ui-confirm-1",
        "method": "confirm",
        "title": "Confirm Sync",
        "message": "Publish approved rev 2?"
    }))
    .unwrap();
    state.read_model.active_modal = Some(ok_modal);
    let modal_lines = render_snapshot_lines(&state, 100, 30).unwrap().join("\n");
    assert!(modal_lines.contains("CONFIRM REQUIRED"));
    assert!(modal_lines.contains("Confirm Sync"));
    state.read_model.active_modal = None;
}

#[test]
fn tui_six_ux_scenarios_inspector_god_mode_focus_and_responsive_sizes() {
    let tmp = TempDir::new();
    let long_ws = tmp
        .0
        .join("deeply_nested_プロジェクト_🚀_workspace_with_long_name_for_truncation_test");
    fs::create_dir_all(&long_ws).unwrap();

    let mut state = TuiState::load(
        "proj-ux",
        &long_ws,
        &tmp.0.join("state"),
        Some(Role::BackEnd),
    )
    .unwrap();
    let redactor = Redactor::default();

    // Populate two concurrent workers and preserve focus on worker 1 while worker 2 streams.
    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-start",
            1,
            "sess-be-focus",
            RuntimeEventKind::TurnStarted,
            json!({ "role": "back-end", "base_sha": "aaaa111", "candidate_sha": "bbbb222" }),
        ),
        &redactor,
    );
    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-caps",
            2,
            "sess-be-focus",
            RuntimeEventKind::CapabilitiesChanged,
            json!({
                "role": "back-end",
                "active_tools": ["read_file", "search_tools"],
                "eligible_tools": ["docs_search"],
                "denied_tools": ["github_sync", "bash"]
            }),
        ),
        &redactor,
    );
    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-ctx",
            3,
            "sess-be-focus",
            RuntimeEventKind::ContextUpdated,
            json!({ "role": "back-end", "estimated_tokens": 512 }),
        ),
        &redactor,
    );
    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-tool",
            4,
            "sess-be-focus",
            RuntimeEventKind::ToolFinished,
            json!({
                "role": "back-end",
                "call_id": "tc-1",
                "tool_name": "read_file",
                "server_id": "local-workspace",
                "ok": true,
                "output": "token=sk-secretsecretsecret1234567890 ok"
            }),
        ),
        &redactor,
    );
    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-cmp",
            5,
            "sess-be-focus",
            RuntimeEventKind::CompactionFinished,
            json!({ "role": "back-end", "checkpoint_digest": "deadbeefcafe0123" }),
        ),
        &redactor,
    );
    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-qa",
            6,
            "sess-be-focus",
            RuntimeEventKind::VerificationFinished,
            json!({
                "role": "testing",
                "git_sha": "bbbb222",
                "profile": "backend-unit",
                "passed": true
            }),
        ),
        &redactor,
    );

    state.read_model.selected_worker_id = Some("sess-be-focus".into());
    for i in 1..=25u64 {
        TuiEventReducer::apply(
            &mut state.read_model,
            &make_event(
                &format!("w2-delta-{i}"),
                i,
                "sess-fe-bg",
                RuntimeEventKind::MessageDelta,
                json!({ "role": "front-end", "delta": "ui delta " }),
            ),
            &redactor,
        );
    }
    // Streaming from another worker never hijacks focus.
    assert_eq!(
        state.read_model.selected_worker_id.as_deref(),
        Some("sess-be-focus")
    );

    // Steering queue & cancel target cycle.
    state
        .read_model
        .push_steering_item(SteerMode::Steer, "Keep contract unchanged".into());
    state.read_model.cycle_cancel_target();
    state.read_model.pm_diffs.push(PmRevisionDiff {
        from_rev: 1,
        to_rev: 2,
        summary: "Added TKT-302 frontend health badge".into(),
        requires_approval: true,
    });

    // Context Inspector shows estimated usage until UsageUpdated switches to provider actual.
    state.active_tab = TuiTab::ContextTools;
    state.read_model.toggle_latest_tool_expanded();
    let inspector_est = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(inspector_est.contains("ACTIVE TOOLS"));
    assert!(inspector_est.contains("ELIGIBLE DEFERRED"));
    assert!(inspector_est.contains("DENIED BY POLICY"));
    assert!(inspector_est.contains("est. (chars_div_4): 512 tok"));
    assert!(inspector_est.contains("deadbeefcafe0123"));
    assert!(!inspector_est.contains("sk-secretsecretsecret"));

    TuiEventReducer::apply(
        &mut state.read_model,
        &make_event(
            "w1-usage",
            7,
            "sess-be-focus",
            RuntimeEventKind::UsageUpdated,
            json!({
                "role": "back-end",
                "input_tokens": 1200,
                "output_tokens": 300,
                "total_tokens": 1500,
                "cost_label": "provider verified"
            }),
        ),
        &redactor,
    );
    assert!(matches!(
        state.read_model.workers["sess-be-focus"].usage,
        UsageDisplay::ProviderActual { .. }
    ));
    let inspector_act = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(inspector_act.contains("actual: in=1200 out=300 total=1500"));

    // Approvals & PM revision diff view.
    state.active_tab = TuiTab::ApprovalsQa;
    let approvals = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(approvals.contains("rev 1 -> rev 2"));

    // God Mode multi-worker drilldown & QA SHA matrix view.
    state.active_tab = TuiTab::GodModeQa;
    let god = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(god.contains("*FOCUS* sess-be-focus"));
    assert!(god.contains("sess-fe-bg"));
    assert!(god.contains("[PASS ✓] TKT-301"));

    // Slash palette filter.
    state.read_model.slash_palette_open = true;
    state.read_model.slash_filter = "god".into();
    let palette = render_snapshot_lines(&state, 120, 35).unwrap().join("\n");
    assert!(palette.contains("/god"));
    state.read_model.slash_palette_open = false;
    state.read_model.slash_filter.clear();

    // Responsive snapshots across all 6 tabs at 120x35, 80x24, and 60x20.
    for (w, h) in [(120, 35), (80, 24), (60, 20)] {
        for tab in TuiTab::ALL {
            state.active_tab = tab;
            let lines = render_snapshot_lines(&state, w, h).unwrap();
            assert_eq!(lines.len(), h as usize);
            assert!(
                lines.iter().any(|l| l.contains("OhMyFAVE")),
                "missing header on {tab:?} at {w}x{h}"
            );
        }
    }
}
