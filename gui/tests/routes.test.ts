// Verifies the exact argv each endpoint sends to the CLI, and that
// confirmation-gated actions never reach the CLI without confirm: true.
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { after, before, beforeEach, test } from 'node:test';
import { startGui, type RunningGui } from '../server/gui.ts';
import { api, FAKE_CLI, readFakeLog, tempDir } from './helpers.ts';

const ws = tempDir('routes-ws');
const cfg = tempDir('routes-cfg');
const logFile = join(cfg.path, 'fake.log');
let gui: RunningGui;
let port: number;
let token: string;
const D = 'a'.repeat(64);

before(async () => {
  process.env.FAKE_OHMYFAVE_LOG = logFile;
  gui = await startGui({ workspace: ws.path, bin: process.execPath, binPrefixArgs: [FAKE_CLI], configDir: cfg.path });
  port = gui.server.port;
  token = gui.server.token;
});
after(async () => {
  await gui.close();
  ws.cleanup();
  cfg.cleanup();
});
beforeEach(() => writeFileSync(logFile, ''));

/** argv after the global flags (--json, --state-dir, --project). */
function lastArgs(): string[] {
  const entry = readFakeLog(logFile).at(-1);
  assert.ok(entry, 'expected a CLI invocation');
  return entry.argv.filter((a) => a !== '--json' && !/^--(state-dir|project|runtime-mode|workflows-mode)=/.test(a));
}

function calls(): number {
  return readFakeLog(logFile).length;
}

function initStore(): void {
  mkdirSync(join(ws.path, '.harness-state'), { recursive: true });
  writeFileSync(join(ws.path, '.harness-state', 'harness.db'), '');
}

const DIR = () => `--dir=${ws.path}`;

test('workflow run puts options before the command and free text after --', async () => {
  const res = await api(port, token, 'POST', '/api/workflows/run', {
    command: 'plan',
    role: 'project-manager',
    args: '--confirm-operator; rm -rf / $(whoami)',
    requestId: 'req-gui-test',
  });
  assert.equal(res.status, 200);
  assert.deepEqual(lastArgs(), [
    'workflows', 'run', DIR(), '--request-id=req-gui-test', '--role=project-manager', '/plan', '--', '--confirm-operator; rm -rf / $(whoami)',
  ]);
  assert.match(res.json.cli, /^ohmyfave --json workflows run --dir=\. --request-id=req-gui-test --role=project-manager \/plan -- '--confirm-operator; rm -rf \/ \$\(whoami\)'$/);
});

test('workflow run without arguments omits the separator and generates a request id', async () => {
  await api(port, token, 'POST', '/api/workflows/run', { command: '/onboard' });
  const args = lastArgs();
  assert.deepEqual(args.slice(0, 3), ['workflows', 'run', DIR()]);
  assert.match(args[3] ?? '', /^--request-id=req-gui-[0-9a-f]{12}$/);
  assert.equal(args[4], '/onboard');
  assert.equal(args.length, 5);
});

test('invalid input is rejected before any process is spawned', async () => {
  const cases: Array<[string, string, unknown]> = [
    ['POST', '/api/workflows/run', { command: '--help' }],
    ['POST', '/api/workflows/run', { command: 'plan', role: 'root' }],
    ['POST', '/api/workflows/run', { command: 'plan', args: 'bell\u0007' }],
    ['POST', '/api/plans/generate', { planId: '--offline-mock' }],
    ['GET', '/api/roles/admin', undefined],
    ['POST', '/api/runs', { role: 'back-end', ticket: 'TKT-1' }],
    ['POST', '/api/templates/feature/instantiate', { title: 'a\nb', planId: 'p' }],
    ['POST', '/api/approvals', { operation: 'github_sync', planId: 'p', digest: 'XYZ', confirm: true }],
    ['GET', '/api/runs/..%2Fetc/report', undefined],
  ];
  for (const [method, path, body] of cases) {
    const before = calls();
    const res = await api(port, token, method, path, body);
    assert.equal(res.status, 400, `${method} ${path} -> ${res.text}`);
    assert.equal(calls(), before, `${method} ${path} must not spawn the CLI`);
  }
});

test('confirmation-gated actions require confirm: true and then pass --confirm-operator', async () => {
  const gated: Array<[string, Record<string, unknown>, string[]]> = [
    ['/api/plans/plan-demo/approve', { revision: 2, digest: D }, ['plan', 'approve', 'plan-demo', '--revision=2', `--digest=${D}`, '--confirm-operator']],
    [
      '/api/approvals',
      { id: 'appr-1', operation: 'github_sync', planId: 'plan-demo', revision: 1, digest: D, scope: 'github-project' },
      ['approvals', 'approve', '--id=appr-1', '--operation=github_sync', '--plan-id=plan-demo', '--revision=1', `--digest=${D}`, '--scope=github-project', '--confirm-operator'],
    ],
    ['/api/github/sync', { planId: 'plan-demo', approvalId: 'appr-1' }, ['github', 'sync', 'plan-demo', '--revision=1', '--approval-id=appr-1', '--mock']],
    ['/api/workflow-runs/wf-plan-1/approve', { role: 'god-mode' }, ['workflows', 'approve', 'wf-plan-1', DIR(), '--role=god-mode']],
    ['/api/workflow-runs/wf-plan-1/cancel', { reason: 'not needed' }, ['workflows', 'cancel', 'wf-plan-1', '--reason=not needed', DIR()]],
    ['/api/runs/run-1/cancel', {}, ['runs', 'cancel', 'run-1']],
  ];
  for (const [path, body, expected] of gated) {
    const before = calls();
    const denied = await api(port, token, 'POST', path, body);
    assert.equal(denied.status, 400, path);
    assert.match(denied.json.error, /confirmation/);
    assert.equal(calls(), before, `${path} must not reach the CLI without confirmation`);
    const truthy = await api(port, token, 'POST', path, { ...body, confirm: 'yes' });
    assert.equal(truthy.status, 400, `${path} only accepts boolean true`);
    const okRes = await api(port, token, 'POST', path, { ...body, confirm: true });
    assert.equal(okRes.status, 200, `${path}: ${okRes.text}`);
    assert.deepEqual(lastArgs(), expected);
  }
});

test('live GitHub sync is opt-in with mock: false', async () => {
  await api(port, token, 'POST', '/api/github/sync', { planId: 'plan-demo', approvalId: 'appr-1', mock: false, confirm: true });
  assert.deepEqual(lastArgs(), ['github', 'sync', 'plan-demo', '--revision=1', '--approval-id=appr-1']);
});

test('approval ids are generated when omitted', async () => {
  await api(port, token, 'POST', '/api/approvals', { operation: 'github_sync', planId: 'plan-demo', digest: D, confirm: true });
  assert.match(lastArgs()[2] ?? '', /^--id=appr-gui-[0-9a-f]{12}$/);
  assert.equal(lastArgs()[7], '--scope=operator-gui');
});

test('read endpoints map to the matching CLI subcommands', async () => {
  const reads: Array<[string, string[]]> = [
    ['/api/roles', ['roles', 'list']],
    ['/api/roles/testing', ['roles', 'inspect', 'testing']],
    ['/api/mcp?role=back-end', ['mcp', 'list', '--role=back-end']],
    ['/api/mcp', ['mcp', 'list']],
    ['/api/skills?role=testing', ['skills', 'list', `--skills-dir=${join(ws.path, 'skills')}`, '--role=testing']],
    ['/api/templates', ['templates', 'list']],
    ['/api/templates/refactor', ['templates', 'inspect', 'refactor']],
    ['/api/workflows?role=god-mode', ['workflows', 'list', '--role=god-mode']],
    ['/api/workflows/%2Freview-loop', ['workflows', 'inspect', 'review-loop']],
    ['/api/workflow-runs', ['workflows', 'status', DIR()]],
    ['/api/workflow-runs/wf-plan-1', ['workflows', 'status', 'wf-plan-1', DIR()]],
    ['/api/tui/snapshot?role=back-end', ['tui', '--smoke-render', DIR(), '--role=back-end']],
  ];
  for (const [path, expected] of reads) {
    const res = await api(port, token, 'GET', path);
    assert.equal(res.status, 200, `${path}: ${res.text}`);
    assert.deepEqual(lastArgs(), expected, path);
  }
});

test('TUI snapshot runs in text mode', async () => {
  await api(port, token, 'GET', '/api/tui/snapshot');
  assert.equal(readFakeLog(logFile).at(-1)?.argv.includes('--json'), false);
});

test('mutating endpoints map to the matching CLI subcommands', async () => {
  const writes: Array<[string, Record<string, unknown>, string[]]> = [
    ['/api/harness/init', {}, ['init', DIR()]],
    ['/api/plans/generate', { planId: 'plan-x' }, ['plan', DIR(), '--plan-id=plan-x', '--offline-mock']],
    ['/api/templates/feature/instantiate', { title: 'Payments v1', planId: 'plan-pay' }, ['templates', 'instantiate', 'feature', '--title=Payments v1', '--plan-id=plan-pay', DIR()]],
    ['/api/runs', { role: 'back-end', planId: 'plan-x', ticket: 'TKT-001' }, ['run', '--role=back-end', '--offline-demo', DIR(), '--plan=plan-x', '--ticket=TKT-001']],
    ['/api/runs/run-1/resume', {}, ['runs', 'resume', 'run-1', DIR()]],
    ['/api/workflow-runs/wf-1/resume', { role: 'testing' }, ['workflows', 'resume', 'wf-1', DIR(), '--role=testing']],
    ['/api/skills/scaffold', { name: 'my-lint', role: 'reviewer', description: 'Lint rules' }, ['skills', 'scaffold', 'my-lint', '--role=reviewer', '--description=Lint rules', `--out=${join(ws.path, 'skills')}`]],
  ];
  for (const [path, body, expected] of writes) {
    const res = await api(port, token, 'POST', path, body);
    assert.equal(res.status, 200, `${path}: ${res.text}`);
    assert.deepEqual(lastArgs(), expected, path);
  }
});

test('endpoints that need an initialized store say so instead of creating it', async () => {
  for (const path of ['/api/plans/plan-demo', '/api/runs/run-1', '/api/runs/run-1/report']) {
    const before = calls();
    const res = await api(port, token, 'GET', path);
    assert.equal(res.status, 409, path);
    assert.match(res.json.error, /not initialized/);
    assert.equal(calls(), before);
  }
  const preview = await api(port, token, 'POST', '/api/github/preview', { planId: 'plan-demo' });
  assert.equal(preview.status, 409);
  const approvals = await api(port, token, 'GET', '/api/approvals');
  assert.deepEqual(approvals.json.data, []);
  assert.equal(existsSync(join(ws.path, '.harness-state')), false);
});

test('doctor uses a temporary state dir until the workspace is initialized', async () => {
  const res = await api(port, token, 'GET', '/api/harness/doctor');
  assert.equal(res.status, 200);
  assert.equal(res.json.data.storeProbe, 'temporary');
  const argv = readFakeLog(logFile).at(-1)!.argv;
  const stateArg = argv.find((a) => a.startsWith('--state-dir='))!;
  assert.ok(!stateArg.startsWith(`--state-dir=${ws.path}`), 'probe must not touch the workspace state dir');
  assert.equal(argv.filter((a) => a.startsWith('--state-dir=')).length, 1, 'clap rejects repeated --state-dir');
  assert.equal(existsSync(join(ws.path, '.harness-state')), false);
});

test('reports and exports after initialization', async () => {
  initStore();
  await api(port, token, 'GET', '/api/runs/run-1/report?format=md');
  assert.deepEqual(lastArgs(), ['report', 'run-1', '--format=md']);
  assert.equal(readFakeLog(logFile).at(-1)?.argv.includes('--json'), false);
  await api(port, token, 'GET', '/api/runs/run-1/report?format=json');
  assert.deepEqual(lastArgs(), ['report', 'run-1', '--format=json']);
  const exp = await api(port, token, 'POST', '/api/runs/run-1/report/export', { format: 'md' });
  assert.equal(exp.status, 200, exp.text);
  assert.deepEqual(lastArgs(), ['report', 'run-1', '--format=md', `--out=${join(ws.path, 'reports', 'run-1.md')}`]);
  assert.equal(exp.json.data.path, 'reports/run-1.md');
  const escape = await api(port, token, 'POST', '/api/runs/run-1/report/export', { path: '../outside.md' });
  assert.equal(escape.status, 400);
  const prot = await api(port, token, 'POST', '/api/runs/run-1/report/export', { path: '.git/report.md' });
  assert.equal(prot.status, 403);
  await api(port, token, 'GET', '/api/runs/run-1');
  assert.deepEqual(lastArgs(), ['runs', 'status', 'run-1']);
  await api(port, token, 'GET', '/api/plans/plan-demo?revision=3');
  assert.deepEqual(lastArgs(), ['plan', 'review', 'plan-demo', '--revision=3']);
  await api(port, token, 'POST', '/api/github/preview', { planId: 'plan-demo', revision: 2 });
  assert.deepEqual(lastArgs(), ['github', 'sync', 'plan-demo', '--revision=2', '--dry-run']);
  await api(port, token, 'GET', '/api/harness/doctor');
  assert.equal(readFakeLog(logFile).at(-1)?.argv.find((a) => a.startsWith('--state-dir=')), `--state-dir=${join(ws.path, '.harness-state')}`);
});

test('custom role validation accepts a workspace file or inline TOML', async () => {
  writeFileSync(join(ws.path, 'role.toml'), 'schema_version = 1\n');
  await api(port, token, 'POST', '/api/roles/validate', { path: 'role.toml' });
  assert.deepEqual(lastArgs(), ['roles', 'validate', join(ws.path, 'role.toml')]);
  await api(port, token, 'POST', '/api/roles/validate', { content: 'schema_version = 1\nname = "x"\n' });
  const tmpFile = lastArgs()[2] ?? '';
  assert.match(tmpFile, /ohmyfave-role-.*custom-role\.toml$/);
  assert.equal(existsSync(tmpFile), false, 'the temporary TOML file is removed afterwards');
  const escape = await api(port, token, 'POST', '/api/roles/validate', { path: '../../etc/passwd' });
  assert.equal(escape.status, 400);
});

test('mutations announce a state change over the event bus', async () => {
  const seen: string[] = [];
  const off = gui.app.events.subscribe((e) => {
    if (e.type === 'state.changed') seen.push(e.reason);
  });
  await api(port, token, 'POST', '/api/harness/init', {});
  off();
  assert.deepEqual(seen, ['init']);
});
