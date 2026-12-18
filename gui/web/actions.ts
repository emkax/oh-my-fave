// Operator actions shared by the Inbox, Workflows, Plans, Runs and GitHub
// views. Each action shows exactly what will happen, asks for confirmation
// where the CLI requires --confirm-operator, then calls the API.

import { announceRun, runWorkflow, type WorkflowRun } from './agent.tsx';
import { api } from './api.ts';
import {
  bumpState,
  confirm,
  notify,
  prompt,
  ROLE_INFO,
  ROLES,
  selectedPlan,
  selectedRun,
  selectedWorkflowRun,
  showManager,
} from './state.ts';

export const SLUG = /^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}$/;
export const SLUG_HINT = "Use 1-64 letters, digits, '-' or '_' (not starting with '-').";
const sq = (s: string): string => `'${s.replace(/'/g, `'\\''`)}'`;

export interface PlanSummary {
  planId: string;
  revision: number;
  digest: string;
  status: string;
  createdAt: string;
  requirementCount: number;
  acceptanceCount: number;
  ticketCount: number;
  openDecisionCount: number;
  tickets: Array<{ id: string; title: string; role: string; priority: string | null; status: string; dependencies: string[] }>;
}

export async function initWorkspace(): Promise<boolean> {
  const ok = await confirm({
    title: 'Initialize this folder for OhMyFAVE?',
    body: 'Creates the to-create/ intake folders (requests, examples, generated) and the durable SQLite store in .harness-state/. Existing files are not changed.',
    cli: 'ohmyfave init --dir=.',
    confirmLabel: 'Initialize',
  });
  if (!ok) return false;
  const r = await api.post('/api/harness/init', {});
  if (r.ok) notify('success', 'Workspace initialized', 'Put a request in to-create/requests/, then generate a plan.', r.cli);
  else notify('error', 'Initialization failed', r.error, r.cli);
  return r.ok;
}

export async function generatePlan(): Promise<void> {
  const v = await prompt({
    title: 'Generate a plan from to-create/',
    body: 'The Project Manager pipeline reads to-create/requests and to-create/examples and drafts requirements, acceptance criteria, contracts and a ticket DAG into to-create/generated/<plan>/. Offline mode uses the deterministic fixture generator; live LLM planning needs provider credentials and a Pi session.',
    fields: [{ name: 'planId', label: 'Plan ID', value: 'plan-main', pattern: SLUG, patternHint: SLUG_HINT, required: true }],
    submitLabel: 'Generate draft plan',
    cli: (v) => `ohmyfave plan --dir=. --plan-id=${v.planId || '…'} --offline-mock`,
  });
  if (!v) return;
  const r = await api.post<{ plan_id: string; revision: number; ticket_count: number }>('/api/plans/generate', { planId: v.planId });
  if (r.ok && r.data) {
    notify('success', `Draft plan ${r.data.plan_id} created`, `${r.data.ticket_count} tickets. Review it, then approve.`, r.cli);
    selectedPlan.value = { planId: r.data.plan_id, revision: r.data.revision };
    showManager('plans');
  } else notify('error', 'Plan generation failed', r.error, r.cli);
}

export async function approvePlan(plan: { planId: string; revision: number; digest: string; ticketCount?: number }): Promise<boolean> {
  const ok = await confirm({
    title: `Approve plan ${plan.planId} rev ${plan.revision}?`,
    body: 'Approval freezes this exact revision. Specialist roles can then run its tickets. The control plane checks that the digest below matches the stored plan; a changed plan needs a new approval.',
    facts: [
      ['Plan', `${plan.planId} rev ${plan.revision}`],
      ['Digest', plan.digest],
      ...(plan.ticketCount !== undefined ? ([['Tickets', String(plan.ticketCount)]] as Array<[string, string]>) : []),
    ],
    cli: `ohmyfave plan approve ${plan.planId} --revision=${plan.revision} --digest=${plan.digest} --confirm-operator`,
    confirmLabel: 'Approve plan',
  });
  if (!ok) return false;
  const r = await api.post(`/api/plans/${encodeURIComponent(plan.planId)}/approve`, { revision: plan.revision, digest: plan.digest, confirm: true });
  if (r.ok) notify('success', `Plan ${plan.planId} approved`, 'Specialists can now run its tickets.', r.cli);
  else notify('error', 'Plan approval failed', r.error, r.cli);
  return r.ok;
}

export async function approveWorkflowRun(run: WorkflowRun): Promise<boolean> {
  const role = run.effective_role ?? 'god-mode';
  const ok = await confirm({
    title: `Approve /${run.resolved_command}?`,
    body: run.summary ?? 'The workflow is waiting for operator approval before it continues.',
    facts: [
      ['Run', run.run_id],
      ['Workflow', `/${run.resolved_command}${run.wf_id ? ` (${run.wf_id})` : ''}`],
      ['Role', ROLE_INFO[role]?.label ?? role],
      ...(run.plan_id ? ([['Plan', `${run.plan_id}${run.plan_revision ? ` rev ${run.plan_revision}` : ''}`]] as Array<[string, string]>) : []),
    ],
    cli: `ohmyfave workflows approve ${run.run_id} --dir=. --role=${role}`,
    confirmLabel: 'Approve',
  });
  if (!ok) return false;
  const r = await api.post<WorkflowRun>(`/api/workflow-runs/${encodeURIComponent(run.run_id)}/approve`, { role, confirm: true });
  if (r.ok) announceRun(r.data, r.cli);
  else notify('error', 'Approval failed', r.error, r.cli);
  return r.ok;
}

export async function resumeWorkflowRun(run: WorkflowRun): Promise<void> {
  const role = run.effective_role;
  const r = await api.post<WorkflowRun>(`/api/workflow-runs/${encodeURIComponent(run.run_id)}/resume`, role ? { role } : {});
  if (r.ok) announceRun(r.data, r.cli);
  else notify('error', 'Resume failed', r.error, r.cli);
}

export async function cancelWorkflowRun(run: WorkflowRun): Promise<void> {
  const v = await prompt({
    title: `Cancel /${run.resolved_command}?`,
    body: 'The run stops and is recorded as cancelled. Files it already produced are kept.',
    fields: [{ name: 'reason', label: 'Reason', value: 'cancelled from OhMyFAVE GUI', required: true }],
    submitLabel: 'Cancel run',
    cli: (v) => `ohmyfave workflows cancel ${run.run_id} --reason=${sq(v.reason ?? '')} --dir=.`,
  });
  if (!v) return;
  const r = await api.post<WorkflowRun>(`/api/workflow-runs/${encodeURIComponent(run.run_id)}/cancel`, { reason: v.reason, confirm: true });
  if (r.ok) notify('success', `/${run.resolved_command} cancelled`, undefined, r.cli);
  else notify('error', 'Cancel failed', r.error, r.cli);
}

/** waiting_input runs need arguments: re-run the same command with them. */
export async function provideWorkflowInput(run: WorkflowRun): Promise<void> {
  const role = run.effective_role ?? 'god-mode';
  const v = await prompt({
    title: `Provide input for /${run.resolved_command}`,
    body: run.summary ?? 'This workflow needs arguments.',
    fields: [
      { name: 'args', label: 'Arguments', multiline: true, required: true, placeholder: 'e.g. crates/harness-policy' },
      {
        name: 'cancelOld',
        label: 'Waiting run',
        value: 'yes',
        options: [
          { value: 'yes', label: `Cancel ${run.run_id} after starting the new run` },
          { value: 'no', label: 'Keep it' },
        ],
      },
    ],
    submitLabel: `Run /${run.resolved_command}`,
    cli: (v) => `ohmyfave workflows run --dir=. --role=${role} /${run.resolved_command}${v.args ? ` -- ${sq(v.args)}` : ''}`,
  });
  if (!v) return;
  const next = await runWorkflow(run.resolved_command, role, v.args ?? '');
  if (next && v.cancelOld === 'yes') {
    await api.post(`/api/workflow-runs/${encodeURIComponent(run.run_id)}/cancel`, { reason: `superseded by ${next.run_id}`, confirm: true });
  }
  if (next) {
    selectedWorkflowRun.value = next.run_id;
    bumpState();
  }
}

export async function startRoleRun(plans: PlanSummary[], initialRole?: string): Promise<void> {
  const approved = plans.filter((p) => p.status === 'approved');
  const v = await prompt({
    title: 'Start an offline role run',
    body: 'Records a durable run for the role in offline-demo mode, so you can follow it, resume it, cancel it and render its report. Live model execution is credential-gated. Roles other than Project Manager need an approved plan.',
    fields: [
      { name: 'role', label: 'Role', value: initialRole ?? 'back-end', options: ROLES.map((r) => ({ value: r, label: ROLE_INFO[r]?.label ?? r })) },
      {
        name: 'planId',
        label: 'Plan',
        value: approved[0]?.planId ?? '',
        options: [{ value: '', label: 'No plan (standalone)' }, ...approved.map((p) => ({ value: p.planId, label: `${p.planId} rev ${p.revision} (${p.ticketCount} tickets)` }))],
      },
      { name: 'ticket', label: 'Ticket (optional)', placeholder: 'TKT-001', pattern: /^TKT-[0-9]{3,9}$/, patternHint: 'Tickets look like TKT-001' },
    ],
    submitLabel: 'Start run',
    cli: (v) =>
      `ohmyfave run --role=${v.role} --offline-demo --dir=.${v.planId ? ` --plan=${v.planId}` : ''}${v.ticket ? ` --ticket=${v.ticket}` : ''}`,
  });
  if (!v) return;
  const r = await api.post<{ run_id: string }>('/api/runs', { role: v.role, planId: v.planId || undefined, ticket: v.ticket || undefined });
  if (r.ok && r.data) {
    notify('success', `Run ${r.data.run_id} started`, `${ROLE_INFO[v.role ?? '']?.label} in offline-demo mode`, r.cli);
    selectedRun.value = r.data.run_id;
    showManager('runs');
  } else notify('error', 'Run was not started', r.error, r.cli);
}

export async function cancelRoleRun(runId: string): Promise<void> {
  const ok = await confirm({
    title: `Cancel run ${runId}?`,
    body: 'The run is marked canceled in the durable store (compare-and-swap on its current revision).',
    cli: `ohmyfave runs cancel ${runId}`,
    confirmLabel: 'Cancel run',
    danger: true,
  });
  if (!ok) return;
  const r = await api.post(`/api/runs/${encodeURIComponent(runId)}/cancel`, { confirm: true });
  if (r.ok) notify('success', `Run ${runId} canceled`, undefined, r.cli);
  else notify('error', 'Cancel failed', r.error, r.cli);
}

export async function resumeRoleRun(runId: string): Promise<void> {
  const r = await api.post<{ run: { status: string }; recovery: unknown }>(`/api/runs/${encodeURIComponent(runId)}/resume`, {});
  if (r.ok) notify('success', `Run ${runId}: ${r.data?.run.status}`, r.data?.recovery ? 'Crash recovery reconciled the run against the current HEAD.' : undefined, r.cli);
  else notify('error', 'Resume failed', r.error, r.cli);
}

/** Records a digest-bound github_sync approval and applies the sync in one confirmed step. */
export async function syncToGithub(plan: { planId: string; revision: number; digest: string }, live: boolean): Promise<unknown> {
  const approvalId = `appr-gh-${crypto.randomUUID().replace(/-/g, '').slice(0, 10)}`;
  const ok = await confirm({
    title: live ? `Sync ${plan.planId} to GitHub (live)?` : `Sync ${plan.planId} to the mock GitHub adapter?`,
    body: live
      ? 'This creates or updates real GitHub issues and Project v2 items using GITHUB_TOKEN. A single-use approval bound to the plan digest is recorded first and consumed by the sync.'
      : 'Runs the full approval and outbox path against the in-memory mock adapter. Nothing is sent to GitHub. A single-use approval bound to the plan digest is recorded first and consumed by the sync.',
    facts: [
      ['Plan', `${plan.planId} rev ${plan.revision}`],
      ['Digest', plan.digest],
      ['Approval', `${approvalId} (github_sync, expires in 4 h)`],
    ],
    cli: `ohmyfave approvals approve --id=${approvalId} --operation=github_sync --plan-id=${plan.planId} --revision=${plan.revision} --digest=${plan.digest} --scope=github-project --confirm-operator && ohmyfave github sync ${plan.planId} --revision=${plan.revision} --approval-id=${approvalId}${live ? '' : ' --mock'}`,
    confirmLabel: live ? 'Sync to GitHub' : 'Run mock sync',
    danger: live,
    ...(live ? { typeToConfirm: plan.planId } : {}),
  });
  if (!ok) return undefined;
  const a = await api.post('/api/approvals', {
    id: approvalId,
    operation: 'github_sync',
    planId: plan.planId,
    revision: plan.revision,
    digest: plan.digest,
    scope: 'github-project',
    confirm: true,
  });
  if (!a.ok) {
    notify('error', 'Approval was not recorded', a.error, a.cli);
    return undefined;
  }
  const r = await api.post('/api/github/sync', { planId: plan.planId, revision: plan.revision, approvalId, mock: !live, confirm: true });
  if (r.ok) notify('success', live ? 'GitHub sync complete' : 'Mock GitHub sync complete', `Approval ${approvalId} consumed.`, r.cli);
  else notify('error', 'GitHub sync failed', r.error, r.cli);
  return r.ok ? r.data : undefined;
}

export async function instantiateTemplate(t: { id: string; name: string }): Promise<void> {
  const v = await prompt({
    title: `New plan from "${t.name}"`,
    body: 'Creates a validated draft plan whose ticket DAG comes from this template. Review and approve it like any other plan.',
    fields: [
      { name: 'title', label: 'Title', required: true, placeholder: 'Payments v1' },
      { name: 'planId', label: 'Plan ID', value: `plan-${t.id}`, pattern: SLUG, patternHint: SLUG_HINT, required: true },
    ],
    submitLabel: 'Create draft plan',
    cli: (v) => `ohmyfave templates instantiate ${t.id} --title=${sq(v.title ?? '')} --plan-id=${v.planId || '…'} --dir=.`,
  });
  if (!v) return;
  const r = await api.post<{ plan_id: string; tickets: number }>(`/api/templates/${encodeURIComponent(t.id)}/instantiate`, { title: v.title, planId: v.planId });
  if (r.ok && r.data) {
    notify('success', `Draft plan ${r.data.plan_id} created`, `${r.data.tickets} tickets from ${t.name}`, r.cli);
    selectedPlan.value = { planId: r.data.plan_id, revision: 1 };
    showManager('plans');
  } else notify('error', 'Template instantiation failed', r.error, r.cli);
}
