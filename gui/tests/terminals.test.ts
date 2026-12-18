import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { WebSocket } from 'ws';
import { startGui, type RunningGui } from '../server/gui.ts';
import { collapseTerminalText, terminalEnv, type PtyFactory, type PtyLike, type TerminalSpawn } from '../server/terminals.ts';
import { stateSignature } from '../server/watcher.ts';
import { FAKE_CLI, REAL_BIN, tempDir } from './helpers.ts';

class FakePty implements PtyLike {
  static last: FakePty | undefined;
  readonly spec: TerminalSpawn;
  written: string[] = [];
  resized: Array<[number, number]> = [];
  killed = false;
  paused = false;
  private dataCb: (d: string) => void = () => undefined;
  private exitCb: (e: { exitCode: number }) => void = () => undefined;
  constructor(spec: TerminalSpawn) {
    this.spec = spec;
    FakePty.last = this;
  }
  onData(cb: (d: string) => void): void {
    this.dataCb = cb;
  }
  onExit(cb: (e: { exitCode: number }) => void): void {
    this.exitCb = cb;
  }
  write(d: string): void {
    this.written.push(d);
  }
  resize(c: number, r: number): void {
    this.resized.push([c, r]);
  }
  kill(): void {
    this.killed = true;
  }
  pause(): void {
    this.paused = true;
  }
  resume(): void {
    this.paused = false;
  }
  emit(d: string): void {
    this.dataCb(d);
  }
  exit(code: number): void {
    this.exitCb({ exitCode: code });
  }
}

const fakeFactory: PtyFactory = (spec) => new FakePty(spec);
const ws = tempDir('term-ws');
const cfg = tempDir('term-cfg');
let gui: RunningGui;

before(async () => {
  gui = await startGui({
    workspace: ws.path,
    bin: process.execPath,
    binPrefixArgs: [FAKE_CLI],
    configDir: cfg.path,
    ptyFactory: fakeFactory,
    watchIntervalMs: 100,
  });
});
after(async () => {
  await gui.close();
  ws.cleanup();
  cfg.cleanup();
});

interface Client {
  sock: WebSocket;
  next(pred?: (m: any) => boolean, timeoutMs?: number): Promise<any>;
  send(m: unknown): void;
  closed: Promise<{ code: number; reason: string }>;
}

function connect(port: number, origin: string | null = `http://127.0.0.1:${port}`): Client {
  const sock = new WebSocket(`ws://127.0.0.1:${port}/ws`, origin !== null ? { origin } : {});
  const queue: any[] = [];
  const waiters: Array<{ pred: (m: any) => boolean; resolve: (m: any) => void }> = [];
  sock.on('message', (raw) => {
    const m = JSON.parse(raw.toString());
    const i = waiters.findIndex((w) => w.pred(m));
    if (i >= 0) waiters.splice(i, 1)[0]!.resolve(m);
    else queue.push(m);
  });
  const closed = new Promise<{ code: number; reason: string }>((resolve) => {
    sock.on('close', (code, reason) => resolve({ code, reason: reason.toString() }));
    sock.on('error', () => undefined);
  });
  return {
    sock,
    closed,
    send: (m) => {
      const go = () => sock.send(JSON.stringify(m));
      if (sock.readyState === WebSocket.OPEN) go();
      else sock.once('open', go);
    },
    next: (pred = () => true, timeoutMs = 3000) =>
      new Promise((resolve, reject) => {
        const i = queue.findIndex(pred);
        if (i >= 0) {
          resolve(queue.splice(i, 1)[0]);
          return;
        }
        const timer = setTimeout(() => reject(new Error('timed out waiting for message')), timeoutMs);
        waiters.push({ pred, resolve: (m) => (clearTimeout(timer), resolve(m)) });
      }),
  };
}

async function authed(): Promise<Client> {
  const c = connect(gui.server.port);
  c.send({ t: 'auth', token: gui.server.token });
  const ready = await c.next((m) => m.t === 'ready');
  assert.equal(ready.workspace, ws.path);
  return c;
}

test('WebSocket requires a matching Origin at upgrade time', async () => {
  for (const origin of ['http://evil.example', null]) {
    const c = connect(gui.server.port, origin);
    const res = await new Promise<string>((resolve) => {
      c.sock.on('unexpected-response', (_req, r) => resolve(String(r.statusCode)));
      c.sock.on('open', () => resolve('open'));
      c.sock.on('error', () => resolve('error'));
    });
    assert.notEqual(res, 'open', `origin ${origin} must be refused`);
  }
});

test('WebSocket requires the token in the first message', async () => {
  const wrong = connect(gui.server.port);
  wrong.send({ t: 'auth', token: 'nope' });
  assert.equal((await wrong.closed).code, 4401);

  const skip = connect(gui.server.port);
  skip.send({ t: 'term.create', kind: 'shell' });
  assert.equal((await skip.closed).code, 4401);
  assert.equal(FakePty.last, undefined, 'no terminal was spawned before authentication');

  const garbage = connect(gui.server.port);
  garbage.sock.on('open', () => garbage.sock.send('not json'));
  assert.equal((await garbage.closed).code, 4400);
});

test('events are pushed to authenticated clients', async () => {
  const c = await authed();
  await fetch(`http://127.0.0.1:${gui.server.port}/api/harness/init`, {
    method: 'POST',
    headers: { authorization: `Bearer ${gui.server.token}` },
  });
  const ev = await c.next((m) => m.t === 'event' && m.event.type === 'state.changed');
  assert.equal(ev.event.reason, 'init');
  const inv = await c.next((m) => m.t === 'event' && m.event.type === 'cli.invocation');
  assert.match(inv.event.invocation.display, /^ohmyfave --json init --dir=\.$/);
  c.sock.close();
});

test('shell terminals spawn in the workspace without GUI secrets in the environment', async () => {
  process.env.OHMYFAVE_GUI_TEST_SECRET = 'leak';
  process.env.ELECTRON_RUN_AS_NODE = '1';
  const c = await authed();
  c.send({ t: 'term.create', kind: 'shell', cols: 100, rows: 20, reqId: 'r1' });
  const created = await c.next((m) => m.t === 'term.created');
  assert.equal(created.reqId, 'r1');
  assert.equal(created.term.kind, 'shell');
  const pty = FakePty.last!;
  assert.equal(pty.spec.cwd, ws.path);
  assert.equal(pty.spec.cols, 100);
  assert.equal(pty.spec.env.OHMYFAVE_GUI_TEST_SECRET, undefined);
  assert.equal(pty.spec.env.ELECTRON_RUN_AS_NODE, undefined);
  assert.equal(pty.spec.env.TERM, 'xterm-256color');
  assert.ok(!Object.values(pty.spec.env).includes(gui.server.token), 'the session token never reaches a terminal');
  delete process.env.OHMYFAVE_GUI_TEST_SECRET;
  delete process.env.ELECTRON_RUN_AS_NODE;

  pty.emit('hello\r\n');
  const data = await c.next((m) => m.t === 'term.data');
  assert.equal(data.data, 'hello\r\n');
  c.send({ t: 'term.input', id: created.term.id, data: 'ls\r' });
  c.send({ t: 'term.resize', id: created.term.id, cols: 80, rows: 24 });
  c.send({ t: 'ping' });
  await c.next((m) => m.t === 'pong');
  assert.deepEqual(pty.written, ['ls\r']);
  assert.deepEqual(pty.resized, [[80, 24]]);

  c.send({ t: 'term.resize', id: created.term.id, cols: 0, rows: 24 });
  assert.match((await c.next((m) => m.t === 'error')).error, /cols/);
  c.send({ t: 'term.input', id: 'term-000000000000', data: 'x' });
  assert.match((await c.next((m) => m.t === 'error')).error, /unknown terminal/);
  c.send({ t: 'term.create', kind: 'shell', role: 'god-mode' });
  assert.match((await c.next((m) => m.t === 'error')).error, /role/);

  c.send({ t: 'term.kill', id: created.term.id });
  await c.next((m) => m.t === 'term.list');
  assert.equal(pty.killed, true);
  c.sock.close();
});

test('TUI and agent terminals run ohmyfave with the workspace flags; agent presses Enter once', async () => {
  const c = await authed();
  c.send({ t: 'term.create', kind: 'tui' });
  const tui = await c.next((m) => m.t === 'term.created');
  const tuiPty = FakePty.last!;
  assert.equal(tuiPty.spec.file, process.execPath);
  assert.deepEqual(tuiPty.spec.args, [
    FAKE_CLI,
    `--state-dir=${join(ws.path, '.harness-state')}`,
    '--project=proj-local',
    'tui',
    `--dir=${ws.path}`,
  ]);
  assert.equal(tui.term.command, 'ohmyfave tui --dir=.');

  c.send({ t: 'term.create', kind: 'agent', role: 'back-end' });
  const agent = await c.next((m) => m.t === 'term.created');
  const agentPty = FakePty.last!;
  assert.equal(agent.term.title, 'Agent: back-end');
  assert.equal(agentPty.spec.args.at(-1), '--role=back-end');
  agentPty.emit('\x1b[2J\x1b[1;1HPress \x1b[1mEnter\x1b[0m to launch guarded interactive Pi');
  await new Promise((r) => setTimeout(r, 300));
  assert.deepEqual(agentPty.written, ['\r']);
  agentPty.emit('Enter to launch guarded interactive Pi');
  await new Promise((r) => setTimeout(r, 300));
  assert.deepEqual(agentPty.written, ['\r'], 'Enter is sent only once');

  c.send({ t: 'term.create', kind: 'agent' });
  assert.match((await c.next((m) => m.t === 'error')).error, /role/);

  agentPty.exit(0);
  const exit = await c.next((m) => m.t === 'event' && m.event.type === 'term.exit');
  assert.equal(exit.event.id, agent.term.id);
  await c.next((m) => m.t === 'event' && m.event.type === 'state.changed' && m.event.reason === 'terminal-exit');
  c.send({ t: 'term.kill', id: tui.term.id });
  c.send({ t: 'term.kill', id: agent.term.id });
  await c.next((m) => m.t === 'term.list' && m.terminals.length === 0);
  c.sock.close();
});

test('terminals survive reconnects and replay recent output', async () => {
  const a = await authed();
  a.send({ t: 'term.create', kind: 'shell' });
  const created = await a.next((m) => m.t === 'term.created');
  FakePty.last!.emit('line one\r\n');
  await a.next((m) => m.t === 'term.data');
  a.sock.close();
  await a.closed;
  FakePty.last!.emit('while away\r\n');

  const b = await authed();
  b.send({ t: 'term.attach', id: created.term.id });
  const attached = await b.next((m) => m.t === 'term.attached');
  assert.equal(attached.replay, 'line one\r\nwhile away\r\n');
  b.send({ t: 'term.kill', id: created.term.id });
  await b.next((m) => m.t === 'term.list');
  b.sock.close();
});

test('state watcher announces changes made outside the GUI', async () => {
  const c = await authed();
  const stateDir = join(ws.path, '.harness-state');
  mkdirSync(stateDir, { recursive: true });
  const before = stateSignature(stateDir, 'proj-local');
  writeFileSync(join(stateDir, 'harness.db'), 'changed by another process');
  assert.notEqual(stateSignature(stateDir, 'proj-local'), before);
  const ev = await c.next((m) => m.t === 'event' && m.event.type === 'state.changed' && m.event.reason === 'external', 2000);
  assert.equal(ev.event.reason, 'external');
  c.sock.close();
});

test('terminal environment helpers', () => {
  const env = terminalEnv({ PATH: '/bin', ELECTRON_X: '1', npm_config_x: '1', NODE_OPTIONS: '--inspect', HOME: '/h' });
  assert.deepEqual(Object.keys(env).sort(), ['COLORTERM', 'HOME', 'PATH', 'TERM', 'TERM_PROGRAM']);
  assert.equal(collapseTerminalText('\x1b[1mEnter\x1b[0m to  launch\x1b]0;title\x07'), 'Entertolaunch');
});

test('real ohmyfave TUI renders in a real PTY', { skip: REAL_BIN ? false : 'ohmyfave not installed' }, async () => {
  const realWs = tempDir('term-real');
  const realCfg = tempDir('term-real-cfg');
  const real = await startGui({ workspace: realWs.path, bin: REAL_BIN, configDir: realCfg.path });
  try {
    const c = connect(real.server.port);
    c.send({ t: 'auth', token: real.server.token });
    await c.next((m) => m.t === 'ready');
    c.send({ t: 'term.create', kind: 'tui', role: 'testing', cols: 120, rows: 40 });
    const created = await c.next((m) => m.t === 'term.created');
    let screen = '';
    for (;;) {
      const m = await c.next((x) => x.t === 'term.data', 8000);
      screen += collapseTerminalText(m.data);
      if (screen.includes('AgentLauncher') && screen.includes('Role:testing')) break;
    }
    c.send({ t: 'term.input', id: created.term.id, data: 'q' });
    const exit = await c.next((m) => m.t === 'event' && m.event.type === 'term.exit', 8000);
    assert.equal(exit.event.exitCode, 0);
    c.sock.close();
  } finally {
    await real.close();
    realWs.cleanup();
    realCfg.cleanup();
  }
});

test('real shell runs commands in the workspace', async () => {
  const realWs = tempDir('term-shell');
  const realCfg = tempDir('term-shell-cfg');
  const real = await startGui({ workspace: realWs.path, bin: REAL_BIN, configDir: realCfg.path });
  try {
    const c = connect(real.server.port);
    c.send({ t: 'auth', token: real.server.token });
    await c.next((m) => m.t === 'ready');
    c.send({ t: 'term.create', kind: 'shell' });
    const created = await c.next((m) => m.t === 'term.created');
    const cmd =
      process.platform === 'win32'
        ? 'echo cwd=%CD%& exit\r'
        : 'printf "cwd=%s\\n" "$PWD"; exit\r';
    c.send({ t: 'term.input', id: created.term.id, data: cmd });
    let out = '';
    for (;;) {
      const m = await c.next((x) => x.t === 'term.data' || (x.t === 'event' && x.event.type === 'term.exit'), 8000);
      if (m.t === 'event') break;
      out += m.data;
    }
    const escapedPath = realWs.path.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    assert.match(out, new RegExp(`cwd=${escapedPath}`, process.platform === 'win32' ? 'i' : ''));
    c.sock.close();
  } finally {
    await real.close();
    realWs.cleanup();
    realCfg.cleanup();
  }
});
