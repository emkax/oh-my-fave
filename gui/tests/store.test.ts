import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { GitReader, parsePorcelainV2 } from '../server/git.ts';
import { buildInbox, type WorkflowRun } from '../server/routes/harness.ts';
import { StoreReader } from '../server/store.ts';
import { Workspace } from '../server/workspace.ts';
import { tempDir } from './helpers.ts';

const MIGRATIONS = join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'crates', 'harness-store', 'migrations');
const state = tempDir('store');
const repo = tempDir('git');
after(() => {
  state.cleanup();
  repo.cleanup();
});

function seed(): void {
  const db = new DatabaseSync(join(state.path, 'harness.db'));
  db.exec(readFileSync(join(MIGRATIONS, '0001_initial.sql'), 'utf8'));
  db.exec(readFileSync(join(MIGRATIONS, '0002_post_mvp.sql'), 'utf8'));
  db.exec("INSERT INTO schema_migrations VALUES (1, '2026-12-18T00:00:00Z'), (2, '2026-12-18T00:00:00Z')");
  db.exec("INSERT INTO projects VALUES ('proj-local', 'proj-local', '/w', '2026-12-18T00:00:00Z'), ('other', 'other', '/o', '2026-12-18T00:00:00Z')");
  const payload = {
    requirements: [{ id: 'REQ-001' }, { id: 'REQ-002' }],
    acceptance_criteria: [{ id: 'AC-001' }],
    open_decisions: [],
    tickets: [
      { id: 'TKT-001', title: 'API', role: 'back-end', priority: 'P1', status: 'draft', dependencies: [], description: 'd', scope: { write_paths: ['server/**'], read_paths: [] }, acceptance_ids: ['AC-001'] },
      { id: 'TKT-002', title: 'QA', role: 'testing', priority: 'P0', status: 'draft', dependencies: ['TKT-001'], description: 'q', scope: { write_paths: ['tests/**'], read_paths: ['server/**'] }, acceptance_ids: [] },
    ],
  };
  const plan = db.prepare('INSERT INTO plan_revisions VALUES (?, ?, ?, ?, ?, ?, ?)');
  plan.run('proj-local', 'plan-demo', 1, 'a'.repeat(64), 'approved', JSON.stringify(payload), '2026-12-18T01:00:00Z');
  plan.run('proj-local', 'plan-two', 1, 'b'.repeat(64), 'draft', JSON.stringify(payload), '2026-12-18T02:00:00Z');
  plan.run('other', 'plan-secret', 1, 'c'.repeat(64), 'draft', '{}', '2026-12-18T03:00:00Z');
  db.prepare('INSERT INTO tickets VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)').run('proj-local', 'TKT-001', 'plan-demo', 1, 2, 'back-end', 'running', '{}', '2026-12-18T01:00:00Z');
  const run = db.prepare('INSERT INTO runs VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)');
  run.run('run-a', 'proj-local', 'plan-demo', 'back-end', 'running', 1, 0, '2026-12-18T01:00:00Z', '2026-12-18T01:00:00Z');
  run.run('run-b', 'proj-local', null, 'testing', 'failed', 2, 0, '2026-12-18T02:00:00Z', '2026-12-18T02:00:00Z');
  run.run('run-c', 'proj-local', null, 'reviewer', 'completed', 2, 0, '2026-12-18T03:00:00Z', '2026-12-18T03:00:00Z');
  run.run('run-x', 'other', null, 'god-mode', 'running', 1, 0, '2026-12-18T04:00:00Z', '2026-12-18T04:00:00Z');
  db.prepare('INSERT INTO tool_events (project_id, run_id, session_id, ticket_id, role, correlation_id, tool_name, decision, reason_code, latency_ms, policy_revision, created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)').run(
    'proj-local', 'run-a', 'sess-1', 'TKT-001', 'back-end', 'corr-1', 'write_file', 'deny', 'DENY_PROTECTED_PATH', 3, 0, '2026-12-18T01:05:00Z',
  );
  db.close();
}

test('store reader returns nothing before the workspace is initialized', () => {
  const r = new StoreReader(() => join(state.path, 'missing'), () => 'proj-local');
  assert.equal(r.initialized(), false);
  assert.deepEqual(r.runs(), []);
  assert.deepEqual(r.plans(), []);
  assert.equal(r.summary().initialized, false);
});

test('store reader is project scoped, read-only and overlays live ticket status', () => {
  seed();
  const dbFile = join(state.path, 'harness.db');
  const before = statSync(dbFile).mtimeMs;
  const r = new StoreReader(() => state.path, () => 'proj-local');

  const runs = r.runs();
  assert.deepEqual(runs.map((x) => x.id), ['run-c', 'run-b', 'run-a']);
  assert.ok(!runs.some((x) => x.id === 'run-x'), 'other project runs are not visible');

  const plans = r.plans();
  assert.deepEqual(plans.map((p) => p.planId), ['plan-two', 'plan-demo']);
  const demo = plans.find((p) => p.planId === 'plan-demo')!;
  assert.equal(demo.ticketCount, 2);
  assert.equal(demo.requirementCount, 2);
  assert.equal(demo.tickets[0]?.status, 'running', 'tickets table status overrides the payload');
  assert.deepEqual(demo.tickets[1]?.dependencies, ['TKT-001']);
  assert.deepEqual(r.ticketStatuses('plan-demo'), { 'TKT-001': 'running' });

  const audit = r.audit();
  assert.equal(audit.toolEvents.length, 1);
  assert.equal(audit.toolEvents[0]?.reasonCode, 'DENY_PROTECTED_PATH');

  const summary = r.summary();
  assert.equal(summary.schemaVersion, 2);
  assert.equal(summary.counts.runs, 3);
  assert.equal(statSync(dbFile).mtimeMs, before, 'the database file is not modified');

  // The connection is opened read-only: writes through the same mode fail.
  const ro = new DatabaseSync(dbFile, { readOnly: true });
  assert.throws(() => ro.exec("DELETE FROM runs"), /readonly/i);
  ro.close();
});

test('porcelain v2 parser handles branch info, renames, untracked and spaces', () => {
  const out = [
    '# branch.oid 1234abcd',
    '# branch.head dev/emkaxacdotid',
    '# branch.upstream origin/dev/emkaxacdotid',
    '# branch.ab +2 -1',
    '1 .M N... 100644 100644 100644 aaa bbb src/main file.ts',
    '1 A. N... 000000 100644 100644 000 ccc new.ts',
    '2 R. N... 100644 100644 100644 ddd eee R100 renamed.ts',
    'old name.ts',
    'u UU N... 100644 100644 100644 100644 f1 f2 f3 conflict.ts',
    '? untracked dir/file.txt',
    '',
  ].join('\0');
  const s = parsePorcelainV2(out);
  assert.equal(s.branch, 'dev/emkaxacdotid');
  assert.equal(s.head, '1234abcd');
  assert.equal(s.ahead, 2);
  assert.equal(s.behind, 1);
  assert.deepEqual(
    s.changes.map((c) => [c.path, c.kind, c.staged, c.unstaged]),
    [
      ['src/main file.ts', 'modified', false, true],
      ['new.ts', 'added', true, false],
      ['renamed.ts', 'renamed', true, false],
      ['conflict.ts', 'conflict', false, true],
      ['untracked dir/file.txt', 'untracked', false, true],
    ],
  );
  assert.equal(s.changes[2]?.from, 'old name.ts');
});

test('git reader reports real repository status and HEAD content', async () => {
  const git = (...args: string[]) => execFileSync('git', args, { cwd: repo.path, stdio: 'pipe' });
  git('init', '-q', '-b', 'main');
  git('config', 'user.email', 't@example.com');
  git('config', 'user.name', 't');
  mkdirSync(join(repo.path, 'src'));
  writeFileSync(join(repo.path, 'src', 'a.ts'), 'one\n');
  git('add', '.');
  git('commit', '-q', '-m', 'init');
  writeFileSync(join(repo.path, 'src', 'a.ts'), 'two\n');
  writeFileSync(join(repo.path, 'b.ts'), 'new\n');

  const reader = new GitReader(new Workspace(() => repo.path));
  const status = await reader.status();
  assert.equal(status.repo, true);
  assert.equal(status.branch, 'main');
  assert.deepEqual(status.changes.map((c) => [c.path, c.kind]).sort(), [['b.ts', 'untracked'], ['src/a.ts', 'modified']]);
  assert.deepEqual(await reader.headContent('src/a.ts'), { path: 'src/a.ts', exists: true, content: 'one\n' });
  assert.equal((await reader.headContent('b.ts')).exists, false);
  await assert.rejects(() => reader.headContent('../x'));

  const notRepo = new GitReader(new Workspace(() => state.path));
  assert.equal((await notRepo.status()).repo, false);
});

test('inbox puts operator actions first and does not double-list workflow plans', () => {
  const wf = (over: Partial<WorkflowRun>): WorkflowRun => ({
    run_id: 'wf-x',
    workflow_id: 'plan',
    resolved_command: 'plan',
    state: 'succeeded',
    created_at: '2026-12-18T00:00:00Z',
    ...over,
  });
  const items = buildInbox(
    [
      wf({ run_id: 'wf-plan-1', state: 'waiting_approval', plan_id: 'plan-wf', wf_id: 'WF-02', summary: 'awaiting operator approval' }),
      wf({ run_id: 'wf-audit-1', resolved_command: 'audit', state: 'waiting_input', summary: 'usage /audit <scope>' }),
      wf({ run_id: 'wf-rel-1', resolved_command: 'release', state: 'blocked' }),
      wf({ run_id: 'wf-ok', state: 'succeeded' }),
    ],
    [
      { planId: 'plan-wf', revision: 1, digest: 'd', status: 'draft', createdAt: '2026-12-17T00:00:00Z', requirementCount: 1, acceptanceCount: 1, ticketCount: 1, openDecisionCount: 0, tickets: [] },
      { planId: 'plan-solo', revision: 1, digest: 'e', status: 'draft', createdAt: '2026-12-17T00:00:00Z', requirementCount: 3, acceptanceCount: 3, ticketCount: 3, openDecisionCount: 0, tickets: [] },
      { planId: 'plan-done', revision: 1, digest: 'f', status: 'approved', createdAt: '2026-12-17T00:00:00Z', requirementCount: 1, acceptanceCount: 1, ticketCount: 1, openDecisionCount: 0, tickets: [] },
    ],
    [
      { id: 'run-a', planId: null, role: 'back-end', status: 'running', revision: 1, policyRevision: 0, createdAt: '2026-12-17T00:00:00Z', updatedAt: '2026-12-17T00:00:00Z' },
      { id: 'run-b', planId: null, role: 'testing', status: 'completed', revision: 1, policyRevision: 0, createdAt: '2026-12-17T00:00:00Z', updatedAt: '2026-12-17T00:00:00Z' },
    ],
  );
  assert.deepEqual(
    items.map((i) => [i.kind, i.severity]),
    [
      ['workflow-approval', 'action'],
      ['workflow-input', 'action'],
      ['plan-approval', 'action'],
      ['workflow-attention', 'warning'],
      ['run-active', 'info'],
    ],
  );
  assert.ok(!items.some((i) => i.id.startsWith('plan:plan-wf')), 'plan approved via its workflow is not listed twice');
});
