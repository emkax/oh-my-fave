use std::collections::{BTreeMap, HashSet, VecDeque};

use chrono::{DateTime, Utc};
use harness_core::{HarnessError, Result, Role};
use harness_pi::{
    RpcUiRequest, RuntimeErrorKind, RuntimeEventEnvelope, RuntimeEventKind, RuntimePhase,
};
use harness_policy::Redactor;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_STREAM_BUFFER_BYTES: usize = 8192;
pub const MAX_TOOL_TIMELINE_RECORDS: usize = 128;
pub const MAX_CRITICAL_NOTICES: usize = 64;
pub const MAX_SEEN_EVENT_IDS: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerMode {
    Steer,
    FollowUp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringQueueItem {
    pub id: String,
    pub mode: SteerMode,
    pub message: String,
    pub queued_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactToolRecord {
    pub call_id: String,
    pub tool_name: String,
    pub server_id: String,
    pub status: String,
    pub summary: String,
    pub expanded_preview: String,
    pub expanded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriticalNoticeKind {
    Approval,
    Error,
    SequenceGap,
    Compaction,
    Verification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticalNotice {
    pub sequence: u64,
    pub kind: CriticalNoticeKind,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelTarget {
    CurrentTurn,
    Worker(String),
    AllWorkers,
}

impl CancelTarget {
    pub fn label(&self) -> String {
        match self {
            Self::CurrentTurn => "Current Turn".into(),
            Self::Worker(id) => format!("Worker({id})"),
            Self::AllWorkers => "All Workers".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RecoveryState {
    Healthy,
    Canceling {
        target: CancelTarget,
    },
    NeedsResync {
        expected_seq: u64,
        observed_seq: u64,
    },
    Compacting,
    Errored {
        kind: RuntimeErrorKind,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiPromptModalKind {
    Confirm {
        title: String,
        message: String,
    },
    Select {
        title: String,
        options: Vec<String>,
    },
    Input {
        title: String,
        placeholder: Option<String>,
    },
    Editor {
        title: String,
        prefill: Option<String>,
    },
}

/// Interactive Pi `extension_ui_request` modal; never auto-confirms and rejects `custom` factories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPromptModal {
    pub request_id: String,
    pub kind: UiPromptModalKind,
    pub selected_option_idx: usize,
    pub input_buffer: String,
}

impl UiPromptModal {
    pub fn from_raw_rpc(raw: &Value) -> Result<Self> {
        let req = RpcUiRequest::parse_from_raw(raw)?;
        Self::from_rpc_request(&req)
    }

    pub fn from_rpc_request(req: &RpcUiRequest) -> Result<Self> {
        let request_id = req.request_id().to_string();
        let kind = match req {
            RpcUiRequest::Confirm { title, message, .. } => UiPromptModalKind::Confirm {
                title: title.clone(),
                message: message.clone(),
            },
            RpcUiRequest::Select { title, options, .. } => UiPromptModalKind::Select {
                title: title.clone(),
                options: options.clone(),
            },
            RpcUiRequest::Input {
                title, placeholder, ..
            } => UiPromptModalKind::Input {
                title: title.clone(),
                placeholder: placeholder.clone(),
            },
            RpcUiRequest::Editor { title, prefill, .. } => UiPromptModalKind::Editor {
                title: title.clone(),
                prefill: prefill.clone(),
            },
            _ => {
                return Err(HarnessError::PolicyDenied(
                    "non-interactive or unsupported UI request cannot open approval modal".into(),
                ));
            }
        };
        Ok(Self {
            request_id,
            kind,
            selected_option_idx: 0,
            input_buffer: String::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UsageDisplay {
    EstimatedOnly {
        estimated_tokens: usize,
        estimator: String,
    },
    ProviderActual {
        input_tokens: u64,
        output_tokens: u64,
        total_tokens: u64,
        cost_label: String,
    },
}

impl UsageDisplay {
    pub fn format_label(&self) -> String {
        match self {
            Self::EstimatedOnly {
                estimated_tokens,
                estimator,
            } => format!("est. ({estimator}): {estimated_tokens} tok | billing: unavailable"),
            Self::ProviderActual {
                input_tokens,
                output_tokens,
                total_tokens,
                cost_label,
            } => format!(
                "actual: in={input_tokens} out={output_tokens} total={total_tokens} ({cost_label})"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerProjection {
    pub session_id: String,
    pub role: Role,
    pub ticket_id: Option<String>,
    pub phase: RuntimePhase,
    pub base_sha: String,
    pub candidate_sha: Option<String>,
    pub last_seq: u64,
    pub stream_buffer: String,
    pub pending_steering: Vec<SteeringQueueItem>,
    pub active_tools: Vec<String>,
    pub eligible_tools: Vec<String>,
    pub denied_tools: Vec<String>,
    pub compaction_count: u64,
    pub last_compaction_digest: Option<String>,
    pub usage: UsageDisplay,
    pub blockers: Vec<String>,
    pub latest_verdict: Option<String>,
}

impl WorkerProjection {
    pub fn new(session_id: impl Into<String>, role: Role) -> Self {
        Self {
            session_id: session_id.into(),
            role,
            ticket_id: None,
            phase: RuntimePhase::Prepare,
            base_sha: "unknown".into(),
            candidate_sha: None,
            last_seq: 0,
            stream_buffer: String::new(),
            pending_steering: Vec::new(),
            active_tools: Vec::new(),
            eligible_tools: Vec::new(),
            denied_tools: Vec::new(),
            compaction_count: 0,
            last_compaction_digest: None,
            usage: UsageDisplay::EstimatedOnly {
                estimated_tokens: 0,
                estimator: "chars_div_4".into(),
            },
            blockers: Vec::new(),
            latest_verdict: None,
        }
    }

    pub fn append_stream_bounded(&mut self, text: &str) {
        self.stream_buffer.push_str(text);
        if self.stream_buffer.len() > MAX_STREAM_BUFFER_BYTES {
            let cut = self.stream_buffer.len() - MAX_STREAM_BUFFER_BYTES;
            let mut boundary = cut;
            while boundary < self.stream_buffer.len()
                && !self.stream_buffer.is_char_boundary(boundary)
            {
                boundary += 1;
            }
            self.stream_buffer.drain(..boundary);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmRevisionDiff {
    pub from_rev: u32,
    pub to_rev: u32,
    pub summary: String,
    pub requires_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaQaMatrixRow {
    pub ticket_id: String,
    pub candidate_sha: String,
    pub verified_sha: Option<String>,
    pub profile: String,
    pub passed: Option<bool>,
    pub stale: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandEntry {
    pub command: &'static str,
    pub description: &'static str,
}

pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[
    SlashCommandEntry {
        command: "/login",
        description: "Connect an LLM provider (API key, OAuth, free tier, or import)",
    },
    SlashCommandEntry {
        command: "/logout",
        description: "Disconnect a saved LLM provider from auth.json",
    },
    SlashCommandEntry {
        command: "/providers",
        description: "Show connected LLM providers and status",
    },
    SlashCommandEntry {
        command: "/approve",
        description: "Record scoped operator approval for active plan/operation",
    },
    SlashCommandEntry {
        command: "/compact",
        description: "Trigger structured compaction checkpoint for selected session",
    },
    SlashCommandEntry {
        command: "/inspect",
        description: "Open Context & Tool Inspector view",
    },
    SlashCommandEntry {
        command: "/recover",
        description: "Acknowledge sequence gap or reconcile interrupted worker state",
    },
    SlashCommandEntry {
        command: "/steer",
        description: "Queue steering instruction onto selected active worker",
    },
    SlashCommandEntry {
        command: "/cancel",
        description: "Abort selected cancel target cleanly",
    },
    SlashCommandEntry {
        command: "/god",
        description: "Open God Mode multi-worker dashboard & SHA QA matrix",
    },
    SlashCommandEntry {
        command: "/quit",
        description: "Exit TUI cleanly",
    },
];

#[derive(Debug, Clone)]
pub struct TuiReadModel {
    pub workers: BTreeMap<String, WorkerProjection>,
    pub selected_worker_id: Option<String>,
    pub selected_ticket_idx: usize,
    pub tool_timeline: VecDeque<CompactToolRecord>,
    pub critical_notices: VecDeque<CriticalNotice>,
    pub active_modal: Option<UiPromptModal>,
    pub slash_palette_open: bool,
    pub slash_filter: String,
    pub recovery: RecoveryState,
    pub cancel_target: CancelTarget,
    pub pm_diffs: Vec<PmRevisionDiff>,
    pub qa_sha_matrix: Vec<ShaQaMatrixRow>,
    pub runtime_mode: String,
    pub total_events_applied: u64,
    pub deduped_events: u64,
    pub sequence_gaps: u64,
    seen_ids: VecDeque<String>,
    seen_set: HashSet<String>,
}

impl Default for TuiReadModel {
    fn default() -> Self {
        Self::new("specialized")
    }
}

impl TuiReadModel {
    pub fn new(runtime_mode: impl Into<String>) -> Self {
        Self {
            workers: BTreeMap::new(),
            selected_worker_id: None,
            selected_ticket_idx: 0,
            tool_timeline: VecDeque::new(),
            critical_notices: VecDeque::new(),
            active_modal: None,
            slash_palette_open: false,
            slash_filter: String::new(),
            recovery: RecoveryState::Healthy,
            cancel_target: CancelTarget::CurrentTurn,
            pm_diffs: Vec::new(),
            qa_sha_matrix: Vec::new(),
            runtime_mode: runtime_mode.into(),
            total_events_applied: 0,
            deduped_events: 0,
            sequence_gaps: 0,
            seen_ids: VecDeque::new(),
            seen_set: HashSet::new(),
        }
    }

    pub fn filtered_slash_commands(&self) -> Vec<SlashCommandEntry> {
        let q = self.slash_filter.trim().to_ascii_lowercase();
        SLASH_COMMANDS
            .iter()
            .copied()
            .filter(|entry| {
                q.is_empty()
                    || entry.command.to_ascii_lowercase().contains(&q)
                    || entry.description.to_ascii_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn selected_worker(&self) -> Option<&WorkerProjection> {
        self.selected_worker_id
            .as_deref()
            .and_then(|id| self.workers.get(id))
            .or_else(|| self.workers.values().next())
    }

    pub fn cycle_worker(&mut self, forward: bool) {
        let keys: Vec<String> = self.workers.keys().cloned().collect();
        if keys.is_empty() {
            return;
        }
        let curr_idx = self
            .selected_worker_id
            .as_ref()
            .and_then(|id| keys.iter().position(|k| k == id))
            .unwrap_or(0);
        let next_idx = if forward {
            (curr_idx + 1) % keys.len()
        } else if curr_idx == 0 {
            keys.len() - 1
        } else {
            curr_idx - 1
        };
        self.selected_worker_id = Some(keys[next_idx].clone());
    }

    pub fn cycle_cancel_target(&mut self) {
        self.cancel_target = match &self.cancel_target {
            CancelTarget::CurrentTurn => {
                if let Some(id) = &self.selected_worker_id {
                    CancelTarget::Worker(id.clone())
                } else {
                    CancelTarget::AllWorkers
                }
            }
            CancelTarget::Worker(_) => CancelTarget::AllWorkers,
            CancelTarget::AllWorkers => CancelTarget::CurrentTurn,
        };
    }

    pub fn toggle_latest_tool_expanded(&mut self) {
        if let Some(last) = self.tool_timeline.back_mut() {
            last.expanded = !last.expanded;
        }
    }

    pub fn push_steering_item(&mut self, mode: SteerMode, message: String) {
        if let Some(id) = self
            .selected_worker_id
            .clone()
            .or_else(|| self.workers.keys().next().cloned())
            && let Some(worker) = self.workers.get_mut(&id)
        {
            worker.pending_steering.push(SteeringQueueItem {
                id: format!("steer-{}", worker.pending_steering.len() + 1),
                mode,
                message,
                queued_at: Utc::now(),
            });
        }
    }

    fn record_seen_id(&mut self, event_id: &str) -> bool {
        if self.seen_set.contains(event_id) {
            self.deduped_events += 1;
            return false;
        }
        self.seen_set.insert(event_id.to_string());
        self.seen_ids.push_back(event_id.to_string());
        while self.seen_ids.len() > MAX_SEEN_EVENT_IDS {
            if let Some(evicted) = self.seen_ids.pop_front() {
                self.seen_set.remove(&evicted);
            }
        }
        true
    }

    fn push_critical_notice(&mut self, sequence: u64, kind: CriticalNoticeKind, summary: String) {
        self.critical_notices.push_back(CriticalNotice {
            sequence,
            kind,
            summary,
        });
        while self.critical_notices.len() > MAX_CRITICAL_NOTICES {
            self.critical_notices.pop_front();
        }
    }

    fn push_tool_record(&mut self, rec: CompactToolRecord) {
        if let Some(existing) = self
            .tool_timeline
            .iter_mut()
            .find(|t| t.call_id == rec.call_id)
        {
            *existing = rec;
            return;
        }
        self.tool_timeline.push_back(rec);
        while self.tool_timeline.len() > MAX_TOOL_TIMELINE_RECORDS {
            self.tool_timeline.pop_front();
        }
    }
}

/// Deterministic reducer projecting `RuntimeEventEnvelope`s into `TuiReadModel`.
pub struct TuiEventReducer;

impl TuiEventReducer {
    pub fn apply(
        model: &mut TuiReadModel,
        env: &RuntimeEventEnvelope,
        redactor: &Redactor,
    ) -> bool {
        if !model.record_seen_id(&env.event_id) {
            return false;
        }

        model.total_events_applied += 1;
        let sid = env.session_id.as_str().to_string();
        if model.selected_worker_id.is_none() {
            model.selected_worker_id = Some(sid.clone());
        }

        let role = env
            .payload
            .get("role")
            .and_then(|v| serde_json::from_value::<Role>(v.clone()).ok())
            .unwrap_or(Role::BackEnd);

        // Track sequence gap per worker before mutating worker record.
        let gap_detected = model
            .workers
            .get(&sid)
            .filter(|w| w.last_seq > 0 && env.sequence > w.last_seq + 1)
            .map(|w| (w.last_seq + 1, env.sequence));

        if let Some((expected_seq, observed_seq)) = gap_detected {
            model.sequence_gaps += 1;
            model.recovery = RecoveryState::NeedsResync {
                expected_seq,
                observed_seq,
            };
            model.push_critical_notice(
                env.sequence,
                CriticalNoticeKind::SequenceGap,
                format!(
                    "Sequence gap on {sid}: expected seq {expected_seq}, saw {observed_seq}; run /recover"
                ),
            );
        }

        let worker = model
            .workers
            .entry(sid.clone())
            .or_insert_with(|| WorkerProjection::new(&sid, role));
        worker.last_seq = env.sequence;
        if let Some(ref tid) = env.task_id {
            worker.ticket_id = Some(tid.as_str().to_string());
        }
        if let Some(sha) = env.payload.get("base_sha").and_then(Value::as_str) {
            worker.base_sha = sha.to_string();
        }
        if let Some(csha) = env.payload.get("candidate_sha").and_then(Value::as_str) {
            worker.candidate_sha = Some(csha.to_string());
        }

        match env.kind {
            RuntimeEventKind::SessionReady => {
                worker.phase = RuntimePhase::Prepare;
            }
            RuntimeEventKind::TurnStarted => {
                worker.phase = RuntimePhase::Execute;
            }
            RuntimeEventKind::MessageDelta => {
                let delta = env
                    .payload
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let scrubbed = redactor.redact_str(delta);
                worker.append_stream_bounded(&scrubbed);
            }
            RuntimeEventKind::ToolRequested | RuntimeEventKind::ToolStarted => {
                let call_id = env
                    .payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("call-unknown")
                    .to_string();
                let tool_name = env
                    .payload
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let server_id = env
                    .payload
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or("gateway")
                    .to_string();
                model.push_tool_record(CompactToolRecord {
                    call_id,
                    tool_name: tool_name.clone(),
                    server_id,
                    status: "running".into(),
                    summary: format!("executing {tool_name}"),
                    expanded_preview: String::new(),
                    expanded: false,
                });
            }
            RuntimeEventKind::ToolFinished => {
                let call_id = env
                    .payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("call-unknown")
                    .to_string();
                let tool_name = env
                    .payload
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let server_id = env
                    .payload
                    .get("server_id")
                    .and_then(Value::as_str)
                    .unwrap_or("gateway")
                    .to_string();
                let ok = env
                    .payload
                    .get("ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let raw_out = env
                    .payload
                    .get("output")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let scrubbed = redactor.redact_str(raw_out);
                let short_preview: String = scrubbed.chars().take(72).collect();
                model.push_tool_record(CompactToolRecord {
                    call_id,
                    tool_name: tool_name.clone(),
                    server_id,
                    status: if ok { "ok".into() } else { "failed".into() },
                    summary: format!(
                        "{tool_name} -> {}",
                        if ok { "completed" } else { "denied/failed" }
                    ),
                    expanded_preview: scrubbed,
                    expanded: !ok,
                });
                if !ok {
                    model.push_critical_notice(
                        env.sequence,
                        CriticalNoticeKind::Error,
                        format!("Tool {tool_name} failed: {short_preview}"),
                    );
                }
            }
            RuntimeEventKind::CapabilitiesChanged => {
                if let Some(arr) = env.payload.get("active_tools").and_then(Value::as_array) {
                    worker.active_tools = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect();
                }
                if let Some(arr) = env.payload.get("eligible_tools").and_then(Value::as_array) {
                    worker.eligible_tools = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect();
                }
                if let Some(arr) = env.payload.get("denied_tools").and_then(Value::as_array) {
                    worker.denied_tools = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect();
                }
            }
            RuntimeEventKind::ContextUpdated => {
                if let Some(est) = env.payload.get("estimated_tokens").and_then(Value::as_u64) {
                    worker.usage = UsageDisplay::EstimatedOnly {
                        estimated_tokens: est as usize,
                        estimator: "chars_div_4".into(),
                    };
                }
            }
            RuntimeEventKind::CompactionFinished => {
                worker.compaction_count += 1;
                if let Some(digest) = env.payload.get("checkpoint_digest").and_then(Value::as_str) {
                    worker.last_compaction_digest = Some(digest.to_string());
                }
                model.push_critical_notice(
                    env.sequence,
                    CriticalNoticeKind::Compaction,
                    format!("Compaction checkpoint saved on {sid}"),
                );
            }
            RuntimeEventKind::ApprovalRequested => {
                worker.phase = RuntimePhase::AwaitingApproval;
                let msg = redactor.redact_str(
                    env.payload
                        .get("summary")
                        .and_then(Value::as_str)
                        .unwrap_or("Approval required before external/shared mutation"),
                );
                model.push_critical_notice(
                    env.sequence,
                    CriticalNoticeKind::Approval,
                    format!("APPROVAL REQUIRED ({sid}): {msg}"),
                );
            }
            RuntimeEventKind::ApprovalResolved => {
                worker.phase = RuntimePhase::Execute;
            }
            RuntimeEventKind::UiRequestReceived => {
                if let Ok(modal) = UiPromptModal::from_raw_rpc(&env.payload) {
                    model.active_modal = Some(modal);
                } else {
                    model.push_critical_notice(
                        env.sequence,
                        CriticalNoticeKind::Error,
                        format!("Blocked unsupported/custom UI factory on {sid}"),
                    );
                }
            }
            RuntimeEventKind::TurnSettled => {
                worker.phase = RuntimePhase::Settled;
            }
            RuntimeEventKind::VerificationFinished => {
                let passed = env
                    .payload
                    .get("passed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sha = env
                    .payload
                    .get("git_sha")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let profile = env
                    .payload
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("unit")
                    .to_string();
                let ticket_id = env
                    .task_id
                    .as_ref()
                    .map(|t| t.as_str().to_string())
                    .unwrap_or_else(|| "TKT-?".into());
                worker.latest_verdict = Some(if passed {
                    format!("PASS ({profile} @ {sha})")
                } else {
                    format!("FAIL ({profile} @ {sha})")
                });
                model.qa_sha_matrix.push(ShaQaMatrixRow {
                    ticket_id: ticket_id.clone(),
                    candidate_sha: sha.clone(),
                    verified_sha: Some(sha.clone()),
                    profile,
                    passed: Some(passed),
                    stale: false,
                });
                model.push_critical_notice(
                    env.sequence,
                    CriticalNoticeKind::Verification,
                    format!(
                        "QA {} for {ticket_id} @ {sha}",
                        if passed { "PASSED" } else { "FAILED" }
                    ),
                );
            }
            RuntimeEventKind::TaskPhaseChanged => {
                if let Some(phase) = env
                    .payload
                    .get("phase")
                    .and_then(|v| serde_json::from_value::<RuntimePhase>(v.clone()).ok())
                {
                    worker.phase = phase;
                }
            }
            RuntimeEventKind::WorkerExited => {
                let code = env.payload.get("exit_code").and_then(Value::as_i64);
                if code != Some(0) {
                    worker.phase = RuntimePhase::Blocked;
                    model.recovery = RecoveryState::Errored {
                        kind: RuntimeErrorKind::DependencyUnavailable,
                        message: format!("worker {sid} exited abnormally ({code:?})"),
                    };
                }
            }
            RuntimeEventKind::UsageUpdated => {
                let input = env
                    .payload
                    .get("input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output = env
                    .payload
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let total = env
                    .payload
                    .get("total_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(input + output);
                let cost_label = env
                    .payload
                    .get("cost_label")
                    .and_then(Value::as_str)
                    .unwrap_or("billing: provider")
                    .to_string();
                worker.usage = UsageDisplay::ProviderActual {
                    input_tokens: input,
                    output_tokens: output,
                    total_tokens: total,
                    cost_label,
                };
            }
            RuntimeEventKind::ProtocolError => {
                worker.phase = RuntimePhase::Blocked;
                let msg = redactor.redact_str(
                    env.payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("runtime protocol error"),
                );
                model.recovery = RecoveryState::Errored {
                    kind: RuntimeErrorKind::ProtocolFailure,
                    message: msg.clone(),
                };
                model.push_critical_notice(
                    env.sequence,
                    CriticalNoticeKind::Error,
                    format!("ProtocolError on {sid}: {msg}"),
                );
            }
        }

        true
    }
}
