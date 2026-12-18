import assert from 'node:assert/strict';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { CliRunner, displayCommand, httpStatusForCli, shellQuote, type CliContext } from '../server/cli.ts';
import { FAKE_CLI, readFakeLog, tempDir } from './helpers.ts';

const ws = tempDir('cli');
after(() => ws.cleanup());
const logFile = join(ws.path, 'fake.log');
process.env.FAKE_OHMYFAVE_LOG = logFile;

function ctx(over: Partial<CliContext> = {}): CliContext {
  return {
    bin: process.execPath,
    binPrefixArgs: [FAKE_CLI],
    workspace: ws.path,
    stateDir: join(ws.path, '.harness-state'),
    project: 'proj-local',
    ...over,
  };
}

test('passes global flags as --flag=value and runs in the workspace without a shell', async () => {
  const runner = new CliRunner(() => ctx({ runtimeMode: 'legacy-rpc', workflowsMode: 'disabled' }));
  const res = await runner.run(['workflows', 'run', '--role=god-mode', '/plan', '--', '$(touch pwned); --confirm-operator']);
  assert.equal(res.ok, true);
  const entry = readFakeLog(logFile).at(-1)!;
  assert.deepEqual(entry.argv, [
    '--json',
    `--state-dir=${join(ws.path, '.harness-state')}`,
    '--project=proj-local',
    '--runtime-mode=legacy-rpc',
    '--workflows-mode=disabled',
    'workflows',
    'run',
    '--role=god-mode',
    '/plan',
    '--',
    '$(touch pwned); --confirm-operator',
  ]);
  assert.equal(entry.cwd, ws.path);
});

test('maps the CLI error envelope and exit codes', async () => {
  const runner = new CliRunner(() => ctx());
  const v = await runner.run(['fake-validation']);
  assert.equal(v.ok, false);
  assert.equal(v.exitCode, 2);
  assert.match(v.error ?? '', /validation error/);
  assert.equal(httpStatusForCli(v), 400);

  const p = await runner.run(['fake-policy']);
  assert.equal(p.exitCode, 3);
  assert.match(p.error ?? '', /policy denied/);
  assert.equal(httpStatusForCli(p), 409);

  const n = await runner.run(['fake-notfound']);
  assert.equal(httpStatusForCli(n), 422);

  const g = await runner.run(['fake-garbage']);
  assert.equal(g.ok, false);
  assert.match(g.error ?? '', /non-JSON/);
});

test('text mode returns stdout and reports stderr errors', async () => {
  const runner = new CliRunner(() => ctx());
  const t = await runner.run(['fake-text'], { json: false });
  assert.equal(t.ok, true);
  assert.match(t.text ?? '', /plain text body/);
  assert.equal(readFakeLog(logFile).at(-1)!.argv.includes('--json'), false);

  const e = await runner.run(['fake-text-error'], { json: false });
  assert.equal(e.ok, false);
  assert.equal(e.error, 'not found: run run-missing');
});

test('missing binary yields a clear error and HTTP 503', async () => {
  const runner = new CliRunner(() => ctx({ bin: join(ws.path, 'does-not-exist'), binPrefixArgs: [] }));
  const res = await runner.run(['version']);
  assert.equal(res.ok, false);
  assert.equal(res.exitCode, null);
  assert.match(res.error ?? '', /binary not found/);
  assert.equal(httpStatusForCli(res), 503);
});

test('kills commands that exceed the timeout', async () => {
  const runner = new CliRunner(() => ctx(), { timeoutMs: 300 });
  const started = Date.now();
  const res = await runner.run(['fake-sleep', '20000']);
  assert.equal(res.ok, false);
  assert.match(res.error ?? '', /timed out/);
  assert.ok(Date.now() - started < 5000);
});

test('caps stdout size', async () => {
  const runner = new CliRunner(() => ctx(), { maxOutputBytes: 1024 });
  const res = await runner.run(['fake-big']);
  assert.equal(res.ok, false);
  assert.match(res.error ?? '', /exceeded 1024 bytes/);
});

test('serializes mutating commands but lets reads run concurrently', async () => {
  const runner = new CliRunner(() => ctx());
  const before = readFakeLog(logFile).length;
  await Promise.all([
    runner.run(['fake-sleep', '250'], { mutating: true }),
    runner.run(['fake-sleep', '250'], { mutating: true }),
  ]);
  const [a, b] = readFakeLog(logFile).slice(before);
  assert.ok(a && b);
  const [first, second] = a.startedAt <= b.startedAt ? [a, b] : [b, a];
  assert.ok(second.startedAt >= first.endedAt, 'second mutation must start after the first ends');

  const mid = readFakeLog(logFile).length;
  await Promise.all([runner.run(['fake-sleep', '400']), runner.run(['fake-sleep', '400'])]);
  const [c, d] = readFakeLog(logFile).slice(mid);
  assert.ok(c && d);
  const overlap = Math.min(c.endedAt, d.endedAt) - Math.max(c.startedAt, d.startedAt);
  assert.ok(overlap > 0, 'read-only commands should overlap');
});

test('records history and display command lines relative to the workspace', async () => {
  const seen: string[] = [];
  const runner = new CliRunner(() => ctx(), { onInvocation: (i) => seen.push(i.display) });
  await runner.run(['plan', `--dir=${ws.path}`, '--plan-id=plan-demo', '--offline-mock'], { mutating: true });
  const h = runner.history().at(-1)!;
  assert.equal(h.display, 'ohmyfave --json plan --dir=. --plan-id=plan-demo --offline-mock');
  assert.equal(h.mutating, true);
  assert.equal(h.ok, true);
  assert.deepEqual(seen, [h.display]);
});

test('display quoting is shell-safe', () => {
  assert.equal(shellQuote('plain-arg'), 'plain-arg');
  assert.equal(shellQuote("it's"), `'it'\\''s'`);
  assert.equal(shellQuote('$(x)'), `'$(x)'`);
  assert.equal(shellQuote(''), `''`);
  const line = displayCommand(
    { ...ctx(), stateDir: '/elsewhere/state', project: 'p2' },
    ['workflows', 'run', '/plan', '--', 'Add a todo list'],
    true,
  );
  assert.equal(line, "ohmyfave --json --state-dir=/elsewhere/state --project=p2 workflows run /plan -- 'Add a todo list'");
});
