import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { WebSocket } from 'ws';

const here = dirname(fileURLToPath(import.meta.url));
const guiRoot = resolve(here, '..');
const repoRoot = resolve(guiRoot, '..');
const serverEntry = join(guiRoot, 'dist', 'server', 'main.mjs');

if (!existsSync(serverEntry)) {
  throw new Error(`Built server missing at ${serverEntry}; run npm run build first`);
}

const binName = process.platform === 'win32' ? 'ohmyfave.exe' : 'ohmyfave';
const debugBin = join(repoRoot, 'target', 'debug', binName);
const env = { ...process.env };
if (existsSync(debugBin) && !env.OHMYFAVE_BIN) {
  env.OHMYFAVE_BIN = debugBin;
}

const tempWs = mkdtempSync(join(tmpdir(), 'ohmyfave-e2e-'));
const child = spawn(process.execPath, [serverEntry, tempWs, '--port', '0'], {
  cwd: guiRoot,
  env,
  stdio: ['ignore', 'pipe', 'pipe'],
});

async function waitForUrl() {
  return await new Promise((resolveUrl, reject) => {
    let buf = '';
    const timer = setTimeout(() => {
      reject(new Error(`Timed out waiting for GUI URL. Output:\n${buf}`));
    }, 10_000);
    const onChunk = (chunk) => {
      buf += chunk.toString();
      const match = buf.match(/listening on (http:\/\/127\.0\.0\.1:\d+\/#token=[^\s\r\n]+)/i);
      if (match) {
        clearTimeout(timer);
        resolveUrl(match[1]);
      }
    };
    child.stdout.on('data', onChunk);
    child.stderr.on('data', onChunk);
    child.once('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`GUI server exited early (${code}). Output:\n${buf}`));
    });
  });
}

try {
  const urlStr = await waitForUrl();
  const parsed = new URL(urlStr);
  const origin = parsed.origin;
  const token = new URLSearchParams(parsed.hash.slice(1)).get('token');
  assert.ok(token, 'session token must be in hash');

  // 1. Unauthenticated /api/status must fail closed (401)
  const unauth = await fetch(`${origin}/api/status`);
  assert.equal(unauth.status, 401);

  // 2. Root HTML includes strict CSP without unsafe-inline scripts
  const indexRes = await fetch(`${origin}/`);
  assert.equal(indexRes.status, 200);
  const csp = indexRes.headers.get('content-security-policy') ?? '';
  assert.ok(csp.includes("default-src 'self'"), `unexpected CSP: ${csp}`);
  assert.ok(csp.includes("script-src 'self'"), `unexpected script-src in CSP: ${csp}`);
  assert.ok(!/script-src[^;]*unsafe-inline/i.test(csp), `unexpected unsafe-inline in script-src: ${csp}`);

  // 3. Authenticated /api/status works
  const statusRes = await fetch(`${origin}/api/status`, {
    headers: { authorization: `Bearer ${token}` },
  });
  assert.equal(statusRes.status, 200);
  const statusJson = await statusRes.json();
  assert.equal(statusJson.ok, true);
  assert.ok(Array.isArray(statusJson.data.roles), 'roles list missing');

  // 4. Workflows catalog endpoint works when ohmyfave binary is available
  if (statusJson.data.binFound) {
    const wfRes = await fetch(`${origin}/api/workflows`, {
      headers: { authorization: `Bearer ${token}` },
    });
    assert.equal(wfRes.status, 200);
    const wfJson = await wfRes.json();
    assert.equal(wfJson.ok, true);
  }

  // 5. WebSocket handshake with { t: 'auth', token } -> receives 'ready', then
  //    the built server can open a real PTY (regression: node-pty must load in
  //    the ESM bundle, otherwise every terminal and /skill: run fails).
  await new Promise((resolveWs, rejectWs) => {
    const ws = new WebSocket(`${origin.replace('http', 'ws')}/ws`, { origin });
    const timeout = setTimeout(() => rejectWs(new Error('WS ready/terminal timeout')), 8000);
    ws.on('open', () => ws.send(JSON.stringify({ t: 'auth', token })));
    ws.on('message', (raw) => {
      const msg = JSON.parse(raw.toString());
      if (msg.t === 'ready') {
        ws.send(JSON.stringify({ t: 'term.create', reqId: 'smoke', kind: 'shell', cols: 80, rows: 24 }));
      } else if (msg.t === 'term.created' && msg.reqId === 'smoke') {
        ws.send(JSON.stringify({ t: 'term.kill', id: msg.term.id }));
        clearTimeout(timeout);
        ws.close();
        resolveWs();
      } else if (msg.t === 'error') {
        clearTimeout(timeout);
        rejectWs(new Error(`WS error: ${msg.error}`));
      }
    });
    ws.on('error', (err) => {
      clearTimeout(timeout);
      rejectWs(err);
    });
  });

  process.stdout.write(`GUI e2e smoke passed against ${origin}\n`);
} finally {
  child.kill('SIGTERM');
  await new Promise((r) => child.once('exit', r));
  rmSync(tempWs, { recursive: true, force: true });
}
