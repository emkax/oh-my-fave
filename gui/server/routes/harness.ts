// Routes that map one-to-one onto ohmyfave CLI commands, plus read-model
// views and the Agent Manager inbox. Mutations always go through the CLI.

import { randomBytes } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { App } from '../app.ts';
import type { CliResult } from '../cli.ts';
import { ApiError, fromCli, ok, type ApiResponse, type Router } from '../http.ts';
import type { StoreReader } from '../store.ts';
import {
  bool,
  digest,
  freeText,
  objectBody,
  oneOf,
  operationName,
  optionalRole,
  optionalSlug,
  optionalTicketId,
  revision,
  role,
  slugId,
  ValidationError,
  workflowCommand,
  workflowName,
} from '../validate.ts';
import type { Workspace } from '../workspace.ts';

export interface WorkflowStage {
  id: string;
  kind: string;
  status: string;
  notes?: string;
  started_at?: string | null;
  finished_at?: string | null;
  artifact_paths?: string[];
}

export interface WorkflowRun {
  run_id: string;
  workflow_id: string;
  wf_id?: string;
  resolved_command: string;
  state: string;
  verdict?: string;
  summary?: string;
  effective_role?: string;
  plan_id?: string | null;
  plan_revision?: number | null;
  approval_id?: string | null;
  created_at: string;
  updated_at?: string;
  normalized_args?: string;
  artifact_paths?: string[];
  stages?: WorkflowStage[];
  error?: string | null;
}

export interface InboxItem {
  id: string;
  kind: 'workflow-approval' | 'workflow-input' | 'workflow-attention' | 'workflow-paused' | 'plan-approval' | 'run-active' | 'run-attention';
  severity: 'action' | 'warning' | 'info';
  title: string;
  detail: string;
  at: string;
  ref: Record<string, unknown>;
}

const ATTENTION_STATES = new Set(['blocked', 'failed', 'interrupted']);
const ACTIVE_RUN = new Set(['pending', 'running', 'paused']);
const ATTENTION_RUN = new Set(['blocked', 'failed']);

function requireConfirm(body: Record<string, unknown>, what: string): void {
  if (body.confirm !== true) {
    throw new ValidationError(`${what} needs explicit operator confirmation (confirm: true from the confirmation dialog)`);
  }
}

function newId(prefix: string): string {
  return `${prefix}-${randomBytes(6).toString('hex')}`;
}

export function sortRuns(runs: WorkflowRun[]): WorkflowRun[] {
  return [...runs].sort((a, b) => String(b.created_at).localeCompare(String(a.created_at)));
}

export function buildInbox(
  workflowRuns: WorkflowRun[],
  plans: ReturnType<StoreReader['plans']>,
  runs: ReturnType<StoreReader['runs']>,
): InboxItem[] {
  const items: InboxItem[] = [];
  for (const r of workflowRuns) {
    const label = `/${r.resolved_command}${r.wf_id ? ` (${r.wf_id})` : ''}`;
    const ref = { runId: r.run_id, command: r.resolved_command, role: r.effective_role, planId: r.plan_id ?? null };
    const at = r.updated_at ?? r.created_at;
    if (r.state === 'waiting_approval') {
      items.push({ id: `wf:${r.run_id}`, kind: 'workflow-approval', severity: 'action', title: `${label} is waiting for your approval`, detail: r.summary ?? '', at, ref });
    } else if (r.state === 'waiting_input') {
      items.push({ id: `wf:${r.run_id}`, kind: 'workflow-input', severity: 'action', title: `${label} needs more input`, detail: r.summary ?? '', at, ref });
    } else if (ATTENTION_STATES.has(r.state)) {
      items.push({ id: `wf:${r.run_id}`, kind: 'workflow-attention', severity: 'warning', title: `${label} is ${r.state}`, detail: r.error ?? r.summary ?? '', at, ref });
    } else if (r.state === 'paused') {
      items.push({ id: `wf:${r.run_id}`, kind: 'workflow-paused', severity: 'info', title: `${label} is paused`, detail: r.summary ?? '', at, ref });
    }
  }
  // Plans drafted by a waiting workflow are approved through that workflow, not twice.
  const workflowPlans = new Set(workflowRuns.filter((r) => r.state === 'waiting_approval' && r.plan_id).map((r) => r.plan_id));
  for (const p of plans) {
    if (p.status !== 'draft' || workflowPlans.has(p.planId)) continue;
    items.push({
      id: `plan:${p.planId}:${p.revision}`,
      kind: 'plan-approval',
      severity: 'action',
      title: `Plan ${p.planId} rev ${p.revision} is a draft`,
      detail: `${p.requirementCount} requirements, ${p.acceptanceCount} acceptance criteria, ${p.ticketCount} tickets. Review and approve before specialists run.`,
      at: p.createdAt,
      ref: { planId: p.planId, revision: p.revision, digest: p.digest },
    });
  }
  for (const r of runs) {
    if (ACTIVE_RUN.has(r.status)) {
      items.push({ id: `run:${r.id}`, kind: 'run-active', severity: 'info', title: `${r.role} run ${r.id} is ${r.status}`, detail: r.planId ? `plan ${r.planId}` : 'standalone run', at: r.updatedAt, ref: { runId: r.id, role: r.role, status: r.status } });
    } else if (ATTENTION_RUN.has(r.status)) {
      items.push({ id: `run:${r.id}`, kind: 'run-attention', severity: 'warning', title: `${r.role} run ${r.id} ${r.status}`, detail: r.planId ? `plan ${r.planId}` : 'standalone run', at: r.updatedAt, ref: { runId: r.id, role: r.role, status: r.status } });
    }
  }
  const rank = { action: 0, warning: 1, info: 2 } as const;
  return items.sort((a, b) => rank[a.severity] - rank[b.severity] || String(b.at).localeCompare(String(a.at)));
}

export function registerHarnessRoutes(router: Router, app: App, store: StoreReader, workspace: Workspace): void {
  const dir = (): string => `--dir=${app.workspace}`;
  const skillsDir = (): string => join(app.workspace, 'skills');

  /** Runs a state-changing command and tells clients to refresh. */
  async function mutate(args: string[], reason: string, json = true): Promise<CliResult> {
    const res = await app.cli.run(args, { mutating: true, json });
    app.events.publish({ type: 'state.changed', reason });
    return res;
  }

  function requireInitialized(): void {
    if (!store.initialized()) {
      throw new ApiError(409, 'this folder is not initialized for OhMyFAVE yet; run Initialize workspace first');
    }
  }

  async function listWorkflowRuns(): Promise<{ result: CliResult; runs: WorkflowRun[] }> {
    const result = await app.cli.run<{ runs?: WorkflowRun[] }>(['workflows', 'status', dir()]);
    return { result, runs: result.ok ? sortRuns(result.data?.runs ?? []) : [] };
  }

  // --- Workspace setup and health -------------------------------------------------

  router.post('/api/harness/init', async () => fromCli(await mutate(['init', dir()], 'init')));

  router.get('/api/harness/doctor', async () => {
    const args = ['doctor', `--skills-dir=${skillsDir()}`];
    if (store.initialized()) {
      const res = await app.cli.run(args);
      return fromCli(res, (data) => ({ ...(data as object), storeProbe: 'workspace' }));
    }
    // `doctor` creates harness.db when it is missing. Before the operator
    // initializes the folder, probe against a throwaway state directory.
    const scratch = mkdtempSync(join(tmpdir(), 'ohmyfave-doctor-'));
    try {
      const res = await app.cli.run(args, { stateDir: join(scratch, 'state') });
      return fromCli(res, (data) => ({ ...(data as object), storeProbe: 'temporary' }));
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  });

  router.get('/api/harness/store', () => ok(store.summary()));

  router.get('/api/tui/snapshot', async (req) => {
    const r = optionalRole(req.query.get('role'));
    const args = ['tui', '--smoke-render', dir()];
    if (r) args.push(`--role=${r}`);
    return fromCli(await app.cli.run(args, { json: false }));
  });

  // --- Roles, MCP tools and skills ----------------------------------------------------

  router.get('/api/roles', async () => fromCli(await app.cli.run(['roles', 'list'])));

  router.get('/api/roles/:role', async (req) => fromCli(await app.cli.run(['roles', 'inspect', role(req.params.role)])));

  router.post('/api/roles/validate', async (req) => {
    const body = objectBody(req.body);
    if (typeof body.path === 'string' && body.path.length > 0) {
      const { abs } = workspace.resolveExisting(body.path);
      return fromCli(await app.cli.run(['roles', 'validate', abs]));
    }
    const content = freeText(body.content, 'content', { maxLen: 64 * 1024 });
    const scratch = mkdtempSync(join(tmpdir(), 'ohmyfave-role-'));
    try {
      const file = join(scratch, 'custom-role.toml');
      writeFileSync(file, content, { mode: 0o600 });
      return fromCli(await app.cli.run(['roles', 'validate', file]));
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  });

  router.get('/api/mcp', async (req) => {
    const r = optionalRole(req.query.get('role'));
    return fromCli(await app.cli.run(r ? ['mcp', 'list', `--role=${r}`] : ['mcp', 'list']));
  });

  router.get('/api/skills', async (req) => {
    const r = optionalRole(req.query.get('role'));
    const args = ['skills', 'list', `--skills-dir=${skillsDir()}`];
    if (r) args.push(`--role=${r}`);
    const res = await app.cli.run(args);
    if (!res.ok && /skills directory does not exist/.test(res.error ?? '')) {
      return { status: 200, body: { ok: true, data: [], note: 'This folder has no skills/ directory yet.', cli: res.invocation.display } };
    }
    return fromCli(res);
  });

  router.post('/api/skills/scaffold', async (req) => {
    const body = objectBody(req.body);
    const name = slugId(body.name, 'name');
    const r = role(body.role ?? 'back-end');
    const description = freeText(body.description ?? 'Custom scoped role skill package.', 'description', { maxLen: 500 });
    return fromCli(
      await mutate(['skills', 'scaffold', name, `--role=${r}`, `--description=${description}`, `--out=${skillsDir()}`], 'skills'),
    );
  });

  // --- Plans ----------------------------------------------------------------------------

  router.get('/api/plans', () => ok(store.plans()));

  router.post('/api/plans/generate', async (req) => {
    const body = objectBody(req.body);
    const planId = slugId(body.planId ?? 'plan-main', 'planId');
    return fromCli(await mutate(['plan', dir(), `--plan-id=${planId}`, '--offline-mock'], 'plan'));
  });

  router.get('/api/plans/:planId', async (req) => {
    const planId = slugId(req.params.planId, 'planId');
    const rev = revision(req.query.get('revision'));
    requireInitialized();
    const res = await app.cli.run(['plan', 'review', planId, `--revision=${rev}`]);
    return fromCli(res, (data) => ({ plan: data, ticketStatuses: store.ticketStatuses(planId) }));
  });

  router.post('/api/plans/:planId/approve', async (req) => {
    const body = objectBody(req.body);
    const planId = slugId(req.params.planId, 'planId');
    const rev = revision(body.revision);
    const d = digest(body.digest);
    requireConfirm(body, 'Approving a plan');
    return fromCli(
      await mutate(['plan', 'approve', planId, `--revision=${rev}`, `--digest=${d}`, '--confirm-operator'], 'plan-approve'),
    );
  });

  // --- Templates --------------------------------------------------------------------------

  router.get('/api/templates', async () => fromCli(await app.cli.run(['templates', 'list'])));

  router.get('/api/templates/:id', async (req) =>
    fromCli(await app.cli.run(['templates', 'inspect', slugId(req.params.id, 'template')])),
  );

  router.post('/api/templates/:id/instantiate', async (req) => {
    const body = objectBody(req.body);
    const id = slugId(req.params.id, 'template');
    const title = freeText(body.title, 'title', { maxLen: 200 });
    if (title.includes('\n')) throw new ValidationError('title must be a single line');
    const planId = slugId(body.planId ?? 'plan-template', 'planId');
    return fromCli(
      await mutate(['templates', 'instantiate', id, `--title=${title}`, `--plan-id=${planId}`, dir()], 'template'),
    );
  });

  // --- GitHub ------------------------------------------------------------------------------

  router.post('/api/github/preview', async (req) => {
    const body = objectBody(req.body);
    const planId = slugId(body.planId, 'planId');
    const rev = revision(body.revision);
    requireInitialized();
    return fromCli(await app.cli.run(['github', 'sync', planId, `--revision=${rev}`, '--dry-run']));
  });

  router.post('/api/github/sync', async (req) => {
    const body = objectBody(req.body);
    const planId = slugId(body.planId, 'planId');
    const rev = revision(body.revision);
    const approvalId = slugId(body.approvalId, 'approvalId');
    const mock = bool(body.mock, 'mock', true);
    requireConfirm(body, 'Syncing to GitHub');
    const args = ['github', 'sync', planId, `--revision=${rev}`, `--approval-id=${approvalId}`];
    if (mock) args.push('--mock');
    return fromCli(await mutate(args, 'github'));
  });

  // --- Approvals ---------------------------------------------------------------------------

  router.get('/api/approvals', async () => {
    if (!store.initialized()) return ok([]);
    return fromCli(await app.cli.run(['approvals', 'list']));
  });

  router.post('/api/approvals', async (req) => {
    const body = objectBody(req.body);
    const id = optionalSlug(body.id, 'id') ?? newId('appr-gui');
    const operation = operationName(body.operation);
    const planId = slugId(body.planId, 'planId');
    const rev = revision(body.revision);
    const d = digest(body.digest);
    const scope = operationName(body.scope ?? 'operator-gui', 'scope');
    requireConfirm(body, 'Recording an approval');
    return fromCli(
      await mutate(
        [
          'approvals',
          'approve',
          `--id=${id}`,
          `--operation=${operation}`,
          `--plan-id=${planId}`,
          `--revision=${rev}`,
          `--digest=${d}`,
          `--scope=${scope}`,
          '--confirm-operator',
        ],
        'approval',
      ),
    );
  });

  // --- Role runs (offline demo) -------------------------------------------------------------

  router.get('/api/runs', () => ok(store.runs()));

  router.post('/api/runs', async (req) => {
    const body = objectBody(req.body);
    const r = role(body.role);
    const plan = optionalSlug(body.planId, 'planId');
    const ticket = optionalTicketId(body.ticket);
    const args = ['run', `--role=${r}`, '--offline-demo', dir()];
    if (plan) args.push(`--plan=${plan}`);
    if (ticket) args.push(`--ticket=${ticket}`);
    return fromCli(await mutate(args, 'run'));
  });

  router.get('/api/runs/:runId', async (req) => {
    const runId = slugId(req.params.runId, 'runId');
    requireInitialized();
    return fromCli(await app.cli.run(['runs', 'status', runId]));
  });

  router.post('/api/runs/:runId/resume', async (req) =>
    fromCli(await mutate(['runs', 'resume', slugId(req.params.runId, 'runId'), dir()], 'run-resume')),
  );

  router.post('/api/runs/:runId/cancel', async (req) => {
    const body = objectBody(req.body);
    requireConfirm(body, 'Canceling a run');
    return fromCli(await mutate(['runs', 'cancel', slugId(req.params.runId, 'runId')], 'run-cancel'));
  });

  router.get('/api/runs/:runId/report', async (req) => {
    const runId = slugId(req.params.runId, 'runId');
    const format = oneOf(req.query.get('format') ?? 'md', ['md', 'json'] as const, 'format');
    requireInitialized();
    const res = await app.cli.run(['report', runId, `--format=${format}`], { json: format === 'json' });
    return fromCli(res);
  });

  router.post('/api/runs/:runId/report/export', async (req) => {
    const body = objectBody(req.body);
    const runId = slugId(req.params.runId, 'runId');
    const format = oneOf(body.format ?? 'md', ['md', 'json'] as const, 'format');
    const target = workspace.resolveForWrite(body.path ?? `reports/${runId}.${format}`);
    requireInitialized();
    const res = await mutate(['report', runId, `--format=${format}`, `--out=${target.abs}`], 'report', false);
    return fromCli(res, () => ({ path: target.rel }));
  });

  // --- Workflows ------------------------------------------------------------------------------

  router.get('/api/workflows', async (req) => {
    const r = optionalRole(req.query.get('role'));
    return fromCli(await app.cli.run(r ? ['workflows', 'list', `--role=${r}`] : ['workflows', 'list']));
  });

  router.get('/api/workflows/:name', async (req) =>
    fromCli(await app.cli.run(['workflows', 'inspect', workflowName(req.params.name)])),
  );

  router.post('/api/workflows/run', async (req) => {
    const body = objectBody(req.body);
    const command = workflowCommand(body.command);
    const r = optionalRole(body.role);
    const requestId = optionalSlug(body.requestId, 'requestId') ?? newId('req-gui');
    const text = freeText(body.args, 'args', { allowEmpty: true, maxLen: 8000 });
    // Options go before the command: everything after it is captured as
    // workflow arguments, and '--' keeps free text from parsing as flags.
    const args = ['workflows', 'run', dir(), `--request-id=${requestId}`];
    if (r) args.push(`--role=${r}`);
    args.push(command);
    if (text.trim().length > 0) args.push('--', text);
    return fromCli(await mutate(args, 'workflow-run'));
  });

  router.get('/api/workflow-runs', async () => {
    const { result, runs } = await listWorkflowRuns();
    if (!result.ok) return fromCli(result);
    return { status: 200, body: { ok: true, data: runs, cli: result.invocation.display } };
  });

  router.get('/api/workflow-runs/:runId', async (req) =>
    fromCli(await app.cli.run(['workflows', 'status', slugId(req.params.runId, 'runId'), dir()])),
  );

  router.post('/api/workflow-runs/:runId/approve', async (req) => {
    const body = objectBody(req.body);
    const runId = slugId(req.params.runId, 'runId');
    const r = optionalRole(body.role);
    requireConfirm(body, 'Approving a workflow run');
    const args = ['workflows', 'approve', runId, dir()];
    if (r) args.push(`--role=${r}`);
    return fromCli(await mutate(args, 'workflow-approve'));
  });

  router.post('/api/workflow-runs/:runId/resume', async (req) => {
    const body = objectBody(req.body);
    const runId = slugId(req.params.runId, 'runId');
    const r = optionalRole(body.role);
    const args = ['workflows', 'resume', runId, dir()];
    if (r) args.push(`--role=${r}`);
    return fromCli(await mutate(args, 'workflow-resume'));
  });

  router.post('/api/workflow-runs/:runId/cancel', async (req) => {
    const body = objectBody(req.body);
    const runId = slugId(req.params.runId, 'runId');
    const reason = freeText(body.reason ?? 'cancelled from OhMyFAVE GUI', 'reason', { maxLen: 500 });
    requireConfirm(body, 'Canceling a workflow run');
    return fromCli(await mutate(['workflows', 'cancel', runId, `--reason=${reason}`, dir()], 'workflow-cancel'));
  });

  router.get('/api/artifacts', (req) => ok(workspace.readArtifact(req.query.get('path'), app.stateDir)));

  // --- Audit and inbox -----------------------------------------------------------------------

  router.get('/api/audit', (req) => {
    const limit = Math.min(Math.max(Number(req.query.get('limit') ?? '100') || 100, 1), 1000);
    return ok(store.audit(limit));
  });

  router.get('/api/inbox', async (): Promise<ApiResponse> => {
    const { result, runs } = await listWorkflowRuns();
    const items = buildInbox(runs, store.plans(), store.runs());
    return ok(items, { workflowRunsOk: result.ok, workflowRunsError: result.ok ? undefined : result.error });
  });
}
