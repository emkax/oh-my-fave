// How every control-plane state is shown in the GUI. Pure, so node:test can
// import it.
//
// The values are the serde snake_case names of the Rust enums:
//   harness-workflow  WorkflowRunState, StageStatus, WorkflowOutcomeVerdict, GateVerdict
//   harness-core      TicketStatus, PlanStatus, RunStatus
// plus policy decisions, operator approvals and terminal sessions, which the
// GUI derives from store rows and PTY events.
//
// Rules:
// - The tone is the meaning (done, in progress, waiting on you, stopped...).
//   The icon and the label name the exact state, so color is never the only
//   signal.
// - A spinner means work is executing right now. Queued, ready and waiting
//   states never spin.
// - Blocked (a gate or precondition stopped it) and failed (it errored) use
//   different icons even though both are problems.
// - Unknown values are shown as unknown, with the raw value, rather than being
//   guessed into a tone.

export type Tone = 'ok' | 'active' | 'queued' | 'attention' | 'paused' | 'blocked' | 'failed' | 'off' | 'idle';

export type StatusKind = 'workflow' | 'stage' | 'verdict' | 'ticket' | 'plan' | 'run' | 'gate' | 'decision' | 'approval' | 'session' | 'outbox';

export interface StatusInfo {
  tone: Tone;
  /** Codicon name. */
  icon: string;
  label: string;
  /** True only while work is actually executing. */
  spin: boolean;
  /** One sentence explaining what the state means for the operator. */
  hint: string;
  /** False when the value is not a state this GUI knows. */
  known: boolean;
}

type Spec = readonly [tone: Tone, icon: string, label: string, hint: string];

export const TONES: readonly Tone[] = ['ok', 'active', 'queued', 'attention', 'paused', 'blocked', 'failed', 'off', 'idle'];

/** Literal colors for SVG and canvas; the same values as the status tokens in styles.css. */
export const TONE_HEX: Record<Tone, string> = {
  ok: '#4ade80',
  active: '#60a5fa',
  queued: '#93c5fd',
  attention: '#fbbf24',
  paused: '#cbd5e1',
  blocked: '#f87171',
  failed: '#f87171',
  off: '#8b8f98',
  idle: '#8b93a8',
};

/** Plain-language meaning of each tone, used by legends. */
export const TONE_LABEL: Record<Tone, string> = {
  ok: 'Done or allowed',
  active: 'Working now',
  queued: 'Waiting to start',
  attention: 'Needs you',
  paused: 'Paused',
  blocked: 'Blocked or denied',
  failed: 'Failed',
  off: 'Cancelled or skipped',
  idle: 'Not started',
};

const SPIN = new Set(['running', 'verifying', 'testing', 'in_flight']);

const COMMON: Record<string, Spec> = {
  pending: ['idle', 'circle-large-outline', 'Pending', 'Not started yet.'],
  queued: ['queued', 'clock', 'Queued', 'Waiting for a dependency or a free slot. Nothing is executing yet.'],
  running: ['active', 'loading', 'Running', 'Executing now.'],
  verifying: ['active', 'loading', 'Verifying', 'Checking results against the gates now.'],
  testing: ['active', 'loading', 'Testing', 'Tests are running against the integrated commit now.'],
  waiting_input: ['attention', 'comment-discussion', 'Needs input', 'Stopped until you provide the missing input.'],
  waiting_approval: ['attention', 'shield', 'Needs approval', 'Stopped at an approval gate until you approve or cancel.'],
  needs_approval: ['attention', 'shield', 'Needs approval', 'Needs an explicit operator approval before it can run.'],
  paused: ['paused', 'debug-pause', 'Paused', 'Stopped on purpose. Resume to continue.'],
  succeeded: ['ok', 'pass-filled', 'Succeeded', 'Finished and every stage passed.'],
  completed: ['ok', 'pass-filled', 'Completed', 'Finished.'],
  done: ['ok', 'pass-filled', 'Done', 'Finished and accepted.'],
  verified: ['ok', 'verified-filled', 'Verified', 'Checked against its gate and passed.'],
  passed: ['ok', 'pass-filled', 'Passed', 'The gate passed on this commit.'],
  approved: ['ok', 'check', 'Approved', 'Approved by the operator.'],
  blocked: ['blocked', 'circle-slash', 'Blocked', 'A gate or precondition stopped it. Fix the cause, then resume.'],
  failed: ['failed', 'error', 'Failed', 'Ended with an error.'],
  interrupted: ['failed', 'debug-disconnect', 'Interrupted', 'The process stopped unexpectedly. Resume re-checks revisions first.'],
  rejected: ['failed', 'thumbsdown', 'Rejected', 'Rejected; it will not continue.'],
  cancelled: ['off', 'stop-circle', 'Cancelled', 'Cancelled before it finished.'],
  canceled: ['off', 'stop-circle', 'Cancelled', 'Cancelled before it finished.'],
  skipped: ['off', 'debug-step-over', 'Skipped', 'Not needed for this run.'],
  superseded: ['off', 'history', 'Superseded', 'Replaced by a newer revision.'],
};

const BY_KIND: Partial<Record<StatusKind, Record<string, Spec>>> = {
  ticket: {
    draft: ['idle', 'edit', 'Draft', 'Part of a plan that is not approved yet.'],
    approved: ['queued', 'check', 'Approved', 'Approved for work but not started.'],
    implementation_ready: ['queued', 'beaker', 'Ready for testing', 'Implementation finished; waiting for independent testing.'],
    review_ready: ['attention', 'eye', 'Ready for review', 'Tests passed; waiting for review.'],
  },
  plan: {
    draft: ['attention', 'edit', 'Draft', 'Not approved. Nothing is implemented until you approve this exact revision.'],
    approved: ['ok', 'pass-filled', 'Approved', 'This revision is frozen by its digest and specialists can work on it.'],
  },
  verdict: {
    pending: ['idle', 'circle-large-outline', 'Verdict pending', 'No verdict yet.'],
    clean_pass: ['ok', 'pass-filled', 'Clean pass', 'No findings.'],
    changes_requested: ['attention', 'request-changes', 'Changes requested', 'Findings need to be addressed.'],
    inconclusive: ['attention', 'question', 'Inconclusive', 'The evidence was not enough to decide. Review it yourself.'],
    ready: ['ok', 'rocket', 'Ready', 'Every release gate passed on this commit.'],
    not_ready: ['blocked', 'circle-slash', 'Not ready', 'At least one release gate did not pass.'],
  },
  decision: {
    allow: ['ok', 'check', 'Allowed', 'The policy engine allowed this call.'],
    deny: ['blocked', 'circle-slash', 'Denied', 'The policy engine refused this call.'],
  },
  approval: {
    active: ['ok', 'unlock', 'Active', 'Granted and not used yet. Single use; it expires.'],
    consumed: ['off', 'pass', 'Used', 'Consumed by the operation it was granted for.'],
    expired: ['off', 'watch', 'Expired', 'Expired before it was used.'],
  },
  session: {
    live: ['active', 'terminal', 'Running', 'The session process is running.'],
    activity: ['active', 'bell-dot', 'New output', 'The session printed output you have not looked at.'],
    exited: ['off', 'pass', 'Exited', 'The session ended normally.'],
    failed: ['failed', 'error', 'Exited with error', 'The session ended with a non-zero exit code.'],
  },
  outbox: {
    pending: ['queued', 'clock', 'Pending', 'Queued for publication to GitHub.'],
    in_flight: ['active', 'loading', 'Publishing', 'Being written to GitHub now.'],
    conflict: ['attention', 'git-merge', 'Conflict', 'GitHub was edited remotely. Review before overwriting.'],
  },
};

export function humanize(s: string | undefined | null): string {
  if (!s) return '';
  return s.replace(/[_-]+/g, ' ').replace(/^\w/, (c) => c.toUpperCase());
}

function normalize(state: string | undefined | null): string {
  return String(state ?? '')
    .trim()
    .replace(/([a-z])([A-Z])/g, '$1_$2')
    .replace(/[\s-]+/g, '_')
    .toLowerCase();
}

/** Tone, icon and label for a state value. `kind` picks context-specific meanings (a ticket "approved" is not done). */
export function statusInfo(state: string | undefined | null, kind?: StatusKind): StatusInfo {
  const key = normalize(state);
  if (!key) return { tone: 'idle', icon: 'circle-large-outline', label: 'No state', spin: false, hint: 'No state was reported.', known: false };
  const spec = (kind ? BY_KIND[kind]?.[key] : undefined) ?? COMMON[key];
  if (!spec) {
    return { tone: 'idle', icon: 'question', label: humanize(String(state)), spin: false, hint: `Unrecognised state "${String(state)}" reported by the control plane.`, known: false };
  }
  const [tone, icon, label, hint] = spec;
  return { tone, icon, label, spin: SPIN.has(key) && tone === 'active', hint, known: true };
}

export function stateTone(state: string | undefined | null, kind?: StatusKind): Tone {
  return statusInfo(state, kind).tone;
}

/** Normalizes a gateway decision string ("Allow", "RequireApproval", "Deny: ...") to allow | needs_approval | deny. */
export function decisionState(decision: string | undefined | null): 'allow' | 'needs_approval' | 'deny' {
  const d = String(decision ?? '').toLowerCase();
  if (d.startsWith('allow')) return 'allow';
  if (d.includes('approval')) return 'needs_approval';
  return 'deny';
}

/** State of a recorded operator approval at time `now`. */
export function approvalState(a: { consumed_at: string | null; expires_at: string }, now = Date.now()): 'active' | 'consumed' | 'expired' {
  if (a.consumed_at) return 'consumed';
  const exp = Date.parse(a.expires_at);
  if (!Number.isNaN(exp) && exp < now) return 'expired';
  return 'active';
}

/** State of a PTY session. */
export function sessionState(t: { exited: boolean; exitCode: number | null }, unread: boolean): 'live' | 'activity' | 'exited' | 'failed' {
  if (t.exited) return t.exitCode === 0 ? 'exited' : 'failed';
  return unread ? 'activity' : 'live';
}

export interface AgentActivityInput {
  /** Running PTY sessions for this role. */
  liveSessions: number;
  /** Workflow runs of this role waiting on the operator (approval or input). */
  waitingRuns: number;
  /** Workflow runs of this role executing now (running, verifying). */
  activeRuns: number;
  /** Workflow runs of this role accepted but not started (queued). */
  queuedRuns?: number;
  /** State of the most recent workflow run, if any. */
  lastState?: string | null | undefined;
}

export interface AgentActivity {
  tone: Tone;
  icon: string;
  label: string;
  spin: boolean;
  hint: string;
}

/**
 * One headline status for a role agent, in priority order: something waiting on
 * you, then work executing, then a problem with the last run, then idle. The
 * counts stay visible next to it, so nothing is hidden by the priority.
 */
export function agentActivity(i: AgentActivityInput): AgentActivity {
  if (i.waitingRuns > 0) {
    return { tone: 'attention', icon: 'bell-dot', label: 'Needs you', spin: false, hint: `${i.waitingRuns} workflow run${i.waitingRuns === 1 ? '' : 's'} waiting for your approval or input.` };
  }
  if (i.activeRuns > 0) {
    return { tone: 'active', icon: 'loading', label: 'Working', spin: true, hint: `${i.activeRuns} workflow run${i.activeRuns === 1 ? '' : 's'} executing now.` };
  }
  if (i.liveSessions > 0) {
    return { tone: 'active', icon: 'terminal', label: 'Session open', spin: false, hint: `${i.liveSessions} interactive session${i.liveSessions === 1 ? '' : 's'} running.` };
  }
  if ((i.queuedRuns ?? 0) > 0) {
    return { tone: 'queued', icon: 'clock', label: 'Queued', spin: false, hint: `${i.queuedRuns} workflow run${i.queuedRuns === 1 ? '' : 's'} accepted but not started.` };
  }
  const last = i.lastState ? statusInfo(i.lastState, 'workflow') : null;
  if (last && (last.tone === 'blocked' || last.tone === 'failed')) {
    return { tone: last.tone, icon: last.icon, label: `Last run ${last.label.toLowerCase()}`, spin: false, hint: `The most recent workflow run ended as ${last.label.toLowerCase()}.` };
  }
  if (last && last.tone === 'paused') {
    return { tone: 'paused', icon: last.icon, label: 'Run paused', spin: false, hint: 'The most recent workflow run is paused.' };
  }
  return { tone: 'idle', icon: 'circle-large-outline', label: 'Idle', spin: false, hint: 'No session open and no run in progress.' };
}

/** Workflow run states that still need an operator decision. */
export const WAITING_STATES = new Set(['waiting_approval', 'waiting_input']);
/** Workflow run states where the engine is executing. */
export const EXECUTING_STATES = new Set(['running', 'verifying']);
/** Workflow run states that are not finished (used for "active" counts and filters). */
export const UNFINISHED_STATES = new Set(['queued', 'running', 'verifying', 'waiting_input', 'waiting_approval', 'paused']);
