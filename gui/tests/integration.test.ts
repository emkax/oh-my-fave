// End-to-end: the GUI API driving the real ohmyfave binary through the full
// operator loop. Skipped when the binary is not installed.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { startGui, type RunningGui } from '../server/gui.ts';
import { api, REAL_BIN, tempDir } from './helpers.ts';

const skip = REAL_BIN ? false : 'ohmyfave binary not installed (set OHMYFAVE_BIN)';
const ws = tempDir('real-ws');
const cfg = tempDir('real-cfg');
let gui: RunningGui;
let port: number;
let token: string;

before(async () => {
  if (skip) return;
  execFileSync('git', ['init', '-q', '-b', 'main'], { cwd: ws.path });
  gui = await startGui({ workspace: ws.path, bin: REAL_BIN, configDir: cfg.path, cliTimeoutMs: 60_000 });
  port = gui.server.port;
  token = gui.server.token;
});
after(async () => {
  if (gui) await gui.close();
  ws.cleanup();
  cfg.cleanup();
});

const call = (method: string, path: string, body?: unknown) => api(port, token, method, path, body);

test('status, doctor and catalog reads before initialization leave the folder untouched', { skip }, async () => {
  const status = await call('GET', '/api/status');
  assert.equal(status.json.data.binFound, true);
  assert.equal(status.json.data.version.name, 'OhMyFAVE');
  assert.equal(status.json.data.initialized, false);

  const doctor = await call('GET', '/api/harness/doctor');
  assert.equal(doctor.status, 200, doctor.text);
  assert.equal(doctor.json.data.roles_loaded, 8);
  assert.equal(doctor.json.data.workflow_count, 15);
  assert.equal(doctor.json.data.storeProbe, 'temporary');

  const roles = await call('GET', '/api/roles');
  assert.equal(roles.json.data.length, 8);
  const workflows = await call('GET', '/api/workflows');
  assert.equal(workflows.json.data.count, 15);
  const templates = await call('GET', '/api/templates');
  assert.deepEqual(templates.json.data.map((t: { id: string }) => t.id).sort(), ['bugfix', 'feature', 'refactor']);
  const mcp = await call('GET', '/api/mcp?role=back-end');
  assert.ok(mcp.json.data.tools.length > 0);
  const snapshot = await call('GET', '/api/tui/snapshot?role=testing');
  assert.equal(snapshot.status, 200);
  assert.match(snapshot.json.data, /Agent Launcher/);

  assert.equal(existsSync(join(ws.path, '.harness-state')), false, 'nothing initialized the workspace implicitly');
});

test('init, plan, approve with digest, preview and mock-sync GitHub, run and report', { skip }, async () => {
  const init = await call('POST', '/api/harness/init', {});
  assert.equal(init.status, 200, init.text);
  assert.ok(existsSync(join(ws.path, 'to-create')));
  assert.equal((await call('GET', '/api/status')).json.data.initialized, true);

  const gen = await call('POST', '/api/plans/generate', { planId: 'plan-demo' });
  assert.equal(gen.status, 200, gen.text);
  assert.equal(gen.json.data.status, 'draft');
  const digest: string = gen.json.data.digest;

  const plans = await call('GET', '/api/plans');
  assert.equal(plans.json.data[0].planId, 'plan-demo');
  assert.equal(plans.json.data[0].ticketCount, 3);

  const review = await call('GET', '/api/plans/plan-demo');
  assert.equal(review.json.data.plan.digest, digest);
  assert.ok(review.json.data.plan.tickets.length >= 3);

  const inbox = await call('GET', '/api/inbox');
  assert.ok(inbox.json.data.some((i: { kind: string }) => i.kind === 'plan-approval'));

  const wrong = await call('POST', '/api/plans/plan-demo/approve', { digest: 'f'.repeat(64), confirm: true });
  assert.notEqual(wrong.status, 200, 'a wrong digest is rejected by the Rust control plane');

  const approve = await call('POST', '/api/plans/plan-demo/approve', { digest, confirm: true });
  assert.equal(approve.status, 200, approve.text);
  assert.equal(approve.json.data.status, 'approved');

  const preview = await call('POST', '/api/github/preview', { planId: 'plan-demo' });
  assert.equal(preview.status, 200, preview.text);
  assert.equal(preview.json.data.dry_run, true);
  assert.equal(preview.json.data.previews.length, 3);

  const noApproval = await call('POST', '/api/github/sync', { planId: 'plan-demo', approvalId: 'appr-missing', confirm: true });
  assert.notEqual(noApproval.status, 200);

  const appr = await call('POST', '/api/approvals', { id: 'appr-gh', operation: 'github_sync', planId: 'plan-demo', digest, scope: 'github-project', confirm: true });
  assert.equal(appr.status, 200, appr.text);
  const sync = await call('POST', '/api/github/sync', { planId: 'plan-demo', approvalId: 'appr-gh', mock: true, confirm: true });
  assert.equal(sync.status, 200, sync.text);
  const replay = await call('POST', '/api/github/sync', { planId: 'plan-demo', approvalId: 'appr-gh', mock: true, confirm: true });
  assert.equal(replay.status, 409, 'single-use approval cannot be replayed');
  assert.match(replay.json.error, /consumed/);

  const run = await call('POST', '/api/runs', { role: 'back-end', planId: 'plan-demo' });
  assert.equal(run.status, 200, run.text);
  const runId: string = run.json.data.run_id;
  const runs = await call('GET', '/api/runs');
  assert.ok(runs.json.data.some((r: { id: string }) => r.id === runId));

  const md = await call('GET', `/api/runs/${runId}/report?format=md`);
  assert.equal(md.status, 200, md.text);
  assert.match(md.json.data, /Traceability Matrix/);
  const exported = await call('POST', `/api/runs/${runId}/report/export`, { format: 'md' });
  assert.equal(exported.status, 200, exported.text);
  assert.match(readFileSync(join(ws.path, 'reports', `${runId}.md`), 'utf8'), /Traceability Matrix/);

  const cancel = await call('POST', `/api/runs/${runId}/cancel`, { confirm: true });
  assert.equal(cancel.status, 200, cancel.text);
  assert.equal(cancel.json.data.status, 'canceled');
});

test('workflows: role policy, approval gate, waiting input and artifacts', { skip }, async () => {
  const denied = await call('POST', '/api/workflows/run', { command: '/release', role: 'devops' });
  assert.equal(denied.status, 409);
  assert.match(denied.json.error, /policy denied/);

  const input = await call('POST', '/api/workflows/run', { command: 'audit', role: 'god-mode' });
  assert.equal(input.status, 200, input.text);
  assert.equal(input.json.data.state, 'waiting_input');

  const plan = await call('POST', '/api/workflows/run', { command: '/plan', role: 'project-manager', args: '--looks-like-a-flag but is a brief' });
  assert.equal(plan.status, 200, plan.text);
  assert.equal(plan.json.data.state, 'waiting_approval');
  assert.equal(plan.json.data.normalized_args, '--looks-like-a-flag but is a brief');
  const wfId: string = plan.json.data.run_id;

  const inbox = await call('GET', '/api/inbox');
  const kinds = inbox.json.data.map((i: { kind: string; ref: { runId?: string } }) => `${i.kind}:${i.ref.runId ?? ''}`);
  assert.ok(kinds.includes(`workflow-approval:${wfId}`));

  const approved = await call('POST', `/api/workflow-runs/${wfId}/approve`, { role: 'project-manager', confirm: true });
  assert.equal(approved.status, 200, approved.text);
  assert.equal(approved.json.data.state, 'succeeded');

  const onboard = await call('POST', '/api/workflows/run', { command: 'onboard', role: 'god-mode' });
  assert.equal(onboard.json.data.state, 'succeeded');
  const artifact: string = onboard.json.data.artifact_paths[0];
  const art = await call('GET', `/api/artifacts?path=${encodeURIComponent(artifact)}`);
  assert.equal(art.status, 200, art.text);
  assert.match(art.json.data.content, /PROJECT-CONTEXT/);

  const detail = await call('GET', `/api/workflow-runs/${wfId}`);
  assert.ok(Array.isArray(detail.json.data.events));
  assert.ok(detail.json.data.events.some((e: { event_type: string }) => e.event_type === 'approval_requested'));

  const list = await call('GET', '/api/workflow-runs');
  assert.ok(list.json.data.length >= 3);
  assert.ok(String(list.json.data[0].created_at) >= String(list.json.data.at(-1).created_at), 'newest first');
});

test('templates, skills scaffold and custom role validation', { skip }, async () => {
  const inst = await call('POST', '/api/templates/refactor/instantiate', { title: 'Split the store module', planId: 'plan-refactor' });
  assert.equal(inst.status, 200, inst.text);
  assert.equal(inst.json.data.template, 'refactor');

  const skills0 = await call('GET', '/api/skills');
  assert.deepEqual(skills0.json.data, []);
  const scaf = await call('POST', '/api/skills/scaffold', { name: 'gui-lint', role: 'reviewer', description: 'Lint helper' });
  assert.equal(scaf.status, 200, scaf.text);
  assert.ok(existsSync(join(ws.path, 'skills', 'gui-lint', 'SKILL.md')));
  const skills1 = await call('GET', '/api/skills');
  assert.deepEqual(skills1.json.data.map((s: { name: string }) => s.name), ['gui-lint']);

  const bad = await call('POST', '/api/roles/validate', { content: 'name = "x"\n' });
  assert.equal(bad.status, 400);
  assert.match(bad.json.error, /schema_version/);
});
