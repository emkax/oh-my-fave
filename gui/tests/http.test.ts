import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { request } from 'node:http';
import { connect } from 'node:net';
import { join } from 'node:path';
import { after, before, test } from 'node:test';
import { startGui, type RunningGui } from '../server/gui.ts';
import { api, FAKE_CLI, rawRequest, tempDir } from './helpers.ts';

const ws = tempDir('http-ws');
const cfg = tempDir('http-cfg');
const web = tempDir('http-web');
let gui: RunningGui;
let port: number;
let token: string;

before(async () => {
  writeFileSync(join(web.path, 'index.html'), '<!doctype html><title>OhMyFAVE</title>');
  mkdirSync(join(web.path, 'assets'));
  writeFileSync(join(web.path, 'assets', 'app.js'), 'console.log(1)');
  writeFileSync(join(ws.path, 'secret.txt'), 'top secret');
  gui = await startGui({
    workspace: ws.path,
    bin: process.execPath,
    binPrefixArgs: [FAKE_CLI],
    configDir: cfg.path,
    staticDir: web.path,
  });
  port = gui.server.port;
  token = gui.server.token;
});

after(async () => {
  await gui.close();
  ws.cleanup();
  cfg.cleanup();
  web.cleanup();
});

test('binds loopback only and puts the token in the URL fragment', () => {
  const addr = gui.server.server.address();
  assert.ok(addr && typeof addr === 'object');
  assert.equal(addr.address, '127.0.0.1');
  assert.ok(token.length >= 43, 'token carries at least 256 bits');
  assert.equal(gui.server.url, `http://127.0.0.1:${port}/#token=${token}`);
});

test('rejects requests without a valid bearer token', async () => {
  const none = await rawRequest(port, { path: '/api/status' });
  assert.equal(none.status, 401);
  const wrong = await rawRequest(port, { path: '/api/status', headers: { authorization: 'Bearer nope' } });
  assert.equal(wrong.status, 401);
  const query = await rawRequest(port, { path: `/api/status?token=${token}` });
  assert.equal(query.status, 401, 'token is not accepted from the query string');
  const good = await api(port, token, 'GET', '/api/status');
  assert.equal(good.status, 200);
  assert.equal(good.json.ok, true);
  assert.equal(good.json.data.binFound, true);
  assert.equal(good.json.data.version.name, 'OhMyFAVE');
});

test('rejects foreign Host headers (DNS rebinding)', async () => {
  for (const host of ['evil.example', `evil.example:${port}`, `127.0.0.1:${port + 1}`]) {
    const res = await rawRequest(port, {
      path: '/api/status',
      headers: { host, authorization: `Bearer ${token}` },
    });
    assert.equal(res.status, 421, `host ${host}`);
  }
  const localhost = await rawRequest(port, {
    path: '/api/status',
    headers: { host: `localhost:${port}`, authorization: `Bearer ${token}` },
  });
  assert.equal(localhost.status, 200);
});

test('rejects requests with no Host header at all', async () => {
  // node:http always adds a Host header, so write the request by hand.
  const reply = await new Promise<string>((resolve, reject) => {
    const sock = connect(port, '127.0.0.1', () => {
      sock.write(`GET /api/status HTTP/1.1\r\nAuthorization: Bearer ${token}\r\nConnection: close\r\n\r\n`);
    });
    let data = '';
    sock.on('data', (c: Buffer) => (data += c.toString('utf8')));
    sock.on('end', () => resolve(data));
    sock.on('error', reject);
  });
  const status = Number(reply.split(' ')[1]);
  assert.ok(status === 400 || status === 421, `got ${status}`);
  assert.ok(!reply.includes('"binFound"'));
});

test('rejects cross-origin and cross-site API calls even with the token', async () => {
  const evil = await rawRequest(port, {
    path: '/api/status',
    headers: { origin: 'http://evil.example', authorization: `Bearer ${token}` },
  });
  assert.equal(evil.status, 403);
  const site = await rawRequest(port, {
    path: '/api/status',
    headers: { 'sec-fetch-site': 'cross-site', authorization: `Bearer ${token}` },
  });
  assert.equal(site.status, 403);
  const same = await rawRequest(port, {
    path: '/api/status',
    headers: { origin: `http://127.0.0.1:${port}`, 'sec-fetch-site': 'same-origin', authorization: `Bearer ${token}` },
  });
  assert.equal(same.status, 200);
  assert.equal(same.headers['access-control-allow-origin'], undefined, 'no CORS headers are ever sent');
});

test('sends security headers on API and static responses', async () => {
  for (const path of ['/', '/api/status']) {
    const res = await rawRequest(port, { path, headers: { authorization: `Bearer ${token}` } });
    const csp = String(res.headers['content-security-policy']);
    assert.match(csp, /default-src 'self'/);
    assert.match(csp, /script-src 'self'(;|$)/);
    assert.match(csp, /frame-ancestors 'none'/);
    assert.equal(res.headers['x-content-type-options'], 'nosniff');
    assert.equal(res.headers['x-frame-options'], 'DENY');
  }
});

test('requires JSON content type and caps body size', async () => {
  const form = await rawRequest(port, {
    method: 'POST',
    path: '/api/settings',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'text/plain' },
    body: '{"project":"x"}',
  });
  assert.equal(form.status, 415);
  const big = await rawRequest(port, {
    method: 'POST',
    path: '/api/settings',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: JSON.stringify({ project: 'x'.repeat(2 * 1024 * 1024) }),
  });
  assert.equal(big.status, 413);
  const bad = await rawRequest(port, {
    method: 'POST',
    path: '/api/settings',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: '{not json',
  });
  assert.equal(bad.status, 400);
});

test('caps chunked uploads that send no Content-Length', async () => {
  const status = await new Promise<number>((resolve, reject) => {
    const req = request(
      {
        host: '127.0.0.1',
        port,
        method: 'POST',
        path: '/api/settings',
        headers: {
          host: `127.0.0.1:${port}`,
          authorization: `Bearer ${token}`,
          'content-type': 'application/json',
          'transfer-encoding': 'chunked',
        },
      },
      (res) => {
        res.resume();
        resolve(res.statusCode ?? 0);
      },
    );
    req.on('error', reject);
    const chunk = Buffer.alloc(64 * 1024, 0x61);
    for (let i = 0; i < 32; i++) req.write(chunk); // 2 MiB total
    req.end();
  });
  assert.equal(status, 413);
  const after = await api(port, token, 'GET', '/api/status');
  assert.equal(after.status, 200, 'server keeps serving after a rejected upload');
});

test('unknown endpoints and wrong methods', async () => {
  assert.equal((await api(port, token, 'GET', '/api/nope')).status, 404);
  assert.equal((await api(port, token, 'DELETE', '/api/status')).status, 405);
});

test('settings validate input and persist', async () => {
  const bad = await api(port, token, 'POST', '/api/settings', { project: '../etc' });
  assert.equal(bad.status, 400);
  const badMode = await api(port, token, 'POST', '/api/settings', { runtimeMode: 'yolo' });
  assert.equal(badMode.status, 400);
  const good = await api(port, token, 'POST', '/api/settings', { project: 'proj-two', runtimeMode: 'legacy-rpc' });
  assert.equal(good.status, 200);
  assert.equal(good.json.data.project, 'proj-two');
  const cleared = await api(port, token, 'POST', '/api/settings', { project: 'proj-local', runtimeMode: null });
  assert.equal(cleared.json.data.runtimeMode, undefined);
});

test('workspace open requires an existing folder', async () => {
  const missing = await api(port, token, 'POST', '/api/workspace/open', { path: join(ws.path, 'nope') });
  assert.equal(missing.status, 400);
  const file = await api(port, token, 'POST', '/api/workspace/open', { path: join(ws.path, 'secret.txt') });
  assert.equal(file.status, 400);
  const sub = join(ws.path, 'sub');
  mkdirSync(sub);
  const res = await api(port, token, 'POST', '/api/workspace/open', { path: sub });
  assert.equal(res.status, 200);
  assert.equal(res.json.data.workspace, sub);
  await api(port, token, 'POST', '/api/workspace/open', { path: ws.path });
});

test('static files cannot escape the web root', async () => {
  const index = await rawRequest(port, { path: '/' });
  assert.equal(index.status, 200);
  assert.match(index.text, /OhMyFAVE/);
  const asset = await rawRequest(port, { path: '/assets/app.js' });
  assert.equal(asset.status, 200);
  assert.match(String(asset.headers['content-type']), /javascript/);
  for (const path of ['/../secret.txt', '/%2e%2e/secret.txt', '/assets/../../secret.txt', '/assets/missing.js']) {
    const res = await rawRequest(port, { path });
    assert.ok(!res.text.includes('top secret'), `leaked via ${path}`);
  }
  const spa = await rawRequest(port, { path: '/manager/inbox' });
  assert.equal(spa.status, 200, 'unknown routes fall back to index.html');
});

test('WebSocket upgrades from other origins are refused', async () => {
  const res = await rawRequest(port, {
    path: '/ws',
    headers: { connection: 'Upgrade', upgrade: 'websocket', origin: 'http://evil.example', 'sec-websocket-version': '13', 'sec-websocket-key': 'dGhlIHNhbXBsZSBub25jZQ==' },
  }).catch((e: Error) => ({ status: -1, text: e.message }) as const);
  assert.ok(res.status === 403 || res.status === -1);
});
