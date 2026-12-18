// Loopback-only HTTP server for the GUI.
// Security layers, in order:
//   1. Bind 127.0.0.1 only.
//   2. Host header must be 127.0.0.1:<port> or localhost:<port> (DNS rebinding).
//   3. /api/*: Origin (when sent) must be this server; Sec-Fetch-Site must
//      not be cross-site; Authorization: Bearer <per-launch token> required.
//   4. JSON bodies need Content-Type application/json and are size-capped.
//   5. No CORS headers; strict CSP and nosniff on every response.

import { randomBytes, timingSafeEqual } from 'node:crypto';
import { createReadStream, statSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import type { Duplex } from 'node:stream';
import { extname, join, normalize, sep } from 'node:path';
import { httpStatusForCli, type CliResult } from './cli.ts';
import { ValidationError } from './validate.ts';

export class ApiError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
    this.name = 'ApiError';
  }
}

export interface ApiRequest {
  method: string;
  path: string;
  params: Record<string, string>;
  query: URLSearchParams;
  body: unknown;
  raw: IncomingMessage;
}

export interface ApiResponse {
  status?: number;
  body: unknown;
}

export type Handler = (req: ApiRequest) => Promise<ApiResponse> | ApiResponse;

interface Route {
  method: string;
  pattern: RegExp;
  keys: string[];
  handler: Handler;
  maxBodyBytes: number;
}

export const DEFAULT_MAX_BODY = 1024 * 1024;

export class Router {
  private readonly routes: Route[] = [];

  add(method: string, path: string, handler: Handler, options: { maxBodyBytes?: number } = {}): void {
    const keys: string[] = [];
    const source = path
      .split('/')
      .map((part) => {
        if (part.startsWith(':')) {
          keys.push(part.slice(1));
          return '([^/]+)';
        }
        return part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      })
      .join('/');
    this.routes.push({
      method,
      pattern: new RegExp(`^${source}$`),
      keys,
      handler,
      maxBodyBytes: options.maxBodyBytes ?? DEFAULT_MAX_BODY,
    });
  }

  get(path: string, handler: Handler): void {
    this.add('GET', path, handler);
  }

  post(path: string, handler: Handler, options?: { maxBodyBytes?: number }): void {
    this.add('POST', path, handler, options);
  }

  put(path: string, handler: Handler, options?: { maxBodyBytes?: number }): void {
    this.add('PUT', path, handler, options);
  }

  match(method: string, path: string): { route: Route; params: Record<string, string> } | 'method' | undefined {
    let pathMatched = false;
    for (const route of this.routes) {
      const m = route.pattern.exec(path);
      if (!m) continue;
      pathMatched = true;
      if (route.method !== method) continue;
      const params: Record<string, string> = {};
      route.keys.forEach((key, i) => {
        try {
          params[key] = decodeURIComponent(m[i + 1] ?? '');
        } catch {
          throw new ValidationError(`invalid URL encoding in ${key}`);
        }
      });
      return { route, params };
    }
    return pathMatched ? 'method' : undefined;
  }
}

/** Standard JSON envelope for a CLI-backed endpoint. */
export function fromCli(result: CliResult, transform?: (data: unknown) => unknown): ApiResponse {
  const payload = result.data !== undefined ? result.data : result.text;
  return {
    status: httpStatusForCli(result),
    body: {
      ok: result.ok,
      data: result.ok && transform ? transform(payload) : payload,
      error: result.error,
      exitCode: result.exitCode,
      cli: result.invocation.display,
    },
  };
}

export function ok(data: unknown, extra: Record<string, unknown> = {}): ApiResponse {
  return { status: 200, body: { ok: true, data, ...extra } };
}

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ttf': 'font/ttf',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.map': 'application/json; charset=utf-8',
};

export function securityHeaders(port: number): Record<string, string> {
  const ws = `ws://127.0.0.1:${port} ws://localhost:${port}`;
  return {
    'Content-Security-Policy': [
      "default-src 'self'",
      "script-src 'self'",
      // Monaco and xterm.js set inline style attributes at runtime.
      "style-src 'self' 'unsafe-inline'",
      "img-src 'self' data: blob:",
      "font-src 'self' data:",
      "worker-src 'self' blob:",
      `connect-src 'self' ${ws}`,
      "object-src 'none'",
      "base-uri 'none'",
      "form-action 'none'",
      "frame-ancestors 'none'",
    ].join('; '),
    'X-Content-Type-Options': 'nosniff',
    'X-Frame-Options': 'DENY',
    'Referrer-Policy': 'no-referrer',
    'Cross-Origin-Opener-Policy': 'same-origin',
    'Cross-Origin-Resource-Policy': 'same-origin',
    'Permissions-Policy': 'camera=(), microphone=(), geolocation=(), usb=(), serial=()',
  };
}

export function tokensEqual(expected: string, provided: string | undefined): boolean {
  if (typeof provided !== 'string') return false;
  const a = Buffer.from(expected, 'utf8');
  const b = Buffer.from(provided, 'utf8');
  if (a.length !== b.length) return false;
  return timingSafeEqual(a, b);
}

export interface GuiServerOptions {
  router: Router;
  staticDir?: string | undefined;
  port?: number;
  token?: string;
  onUpgrade?: (req: IncomingMessage, socket: Duplex, head: Buffer) => void;
  log?: (message: string) => void;
}

export interface GuiServer {
  server: Server;
  port: number;
  token: string;
  /** Browser URL; the token travels in the fragment, which is never sent to servers or Referer headers. */
  url: string;
  allowedHosts: Set<string>;
  allowedOrigins: Set<string>;
  close(): Promise<void>;
}

function sendJson(res: ServerResponse, status: number, body: unknown, headers: Record<string, string>): void {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    ...headers,
    'Content-Type': 'application/json; charset=utf-8',
    'Cache-Control': 'no-store',
    'Content-Length': Buffer.byteLength(text),
  });
  res.end(text);
}

class BodyTooLarge extends ApiError {
  constructor(limit: number) {
    super(413, `request body exceeds ${limit} bytes`);
  }
}

/** Largest oversized body the server will read and discard to send a clean 413. */
const MAX_DISCARD_BYTES = 16 * 1024 * 1024;

function readBody(req: IncomingMessage, limit: number): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const declared = Number(req.headers['content-length'] ?? '0');
    if (Number.isFinite(declared) && declared > limit) {
      reject(new BodyTooLarge(limit));
      return;
    }
    const chunks: Buffer[] = [];
    let size = 0;
    let failed = false;
    req.on('data', (chunk: Buffer) => {
      if (failed) return;
      size += chunk.length;
      if (size > limit) {
        failed = true;
        chunks.length = 0;
        reject(new BodyTooLarge(limit));
        return;
      }
      chunks.push(chunk);
    });
    req.on('error', (e) => {
      if (!failed) reject(e);
    });
    req.on('end', () => {
      if (failed) return;
      if (size === 0) {
        resolve(undefined);
        return;
      }
      const type = String(req.headers['content-type'] ?? '').split(';')[0]?.trim().toLowerCase();
      if (type !== 'application/json') {
        reject(new ApiError(415, 'request body must be application/json'));
        return;
      }
      try {
        resolve(JSON.parse(Buffer.concat(chunks).toString('utf8')));
      } catch {
        reject(new ValidationError('request body is not valid JSON'));
      }
    });
  });
}

/**
 * Reads and drops the rest of a rejected request body so the client can
 * finish sending and read the error response. Bodies past the cap get the
 * connection closed instead.
 */
function discardBody(req: IncomingMessage): Promise<void> {
  if (req.readableEnded || req.destroyed) return Promise.resolve();
  return new Promise((resolve) => {
    let seen = 0;
    const cleanup = (): void => {
      req.off('data', onData);
      req.off('end', done);
      req.off('error', done);
      req.off('close', done);
    };
    const done = (): void => {
      cleanup();
      resolve();
    };
    const onData = (chunk: Buffer): void => {
      seen += chunk.length;
      if (seen > MAX_DISCARD_BYTES) {
        cleanup();
        req.socket.destroy();
        resolve();
      }
    };
    req.on('data', onData);
    req.on('end', done);
    req.on('error', done);
    req.on('close', done);
    req.resume();
  });
}

function serveStatic(
  staticDir: string | undefined,
  pathname: string,
  req: IncomingMessage,
  res: ServerResponse,
  headers: Record<string, string>,
): void {
  if (req.method !== 'GET' && req.method !== 'HEAD') {
    sendJson(res, 405, { ok: false, error: 'method not allowed' }, headers);
    return;
  }
  if (!staticDir) {
    sendJson(res, 404, { ok: false, error: 'web UI not built; run npm run build in gui/' }, headers);
    return;
  }
  const rel = pathname === '/' ? 'index.html' : pathname.slice(1);
  const resolved = normalize(join(staticDir, rel));
  if (resolved !== staticDir && !resolved.startsWith(staticDir + sep)) {
    sendJson(res, 404, { ok: false, error: 'not found' }, headers);
    return;
  }
  let file = resolved;
  let size: number;
  try {
    const st = statSync(file);
    if (!st.isFile()) throw new Error('not a file');
    size = st.size;
  } catch {
    // Single-page app: unknown non-asset paths get index.html.
    if (extname(rel) !== '') {
      sendJson(res, 404, { ok: false, error: 'not found' }, headers);
      return;
    }
    file = join(staticDir, 'index.html');
    try {
      size = statSync(file).size;
    } catch {
      sendJson(res, 404, { ok: false, error: 'web UI not built; run npm run build in gui/' }, headers);
      return;
    }
  }
  res.writeHead(200, {
    ...headers,
    'Content-Type': MIME[extname(file)] ?? 'application/octet-stream',
    'Content-Length': size,
    'Cache-Control': file.endsWith('index.html') ? 'no-store' : 'no-cache',
  });
  if (req.method === 'HEAD') {
    res.end();
    return;
  }
  createReadStream(file).pipe(res);
}

export async function startGuiServer(options: GuiServerOptions): Promise<GuiServer> {
  const token = options.token ?? randomBytes(32).toString('base64url');
  const log = options.log ?? (() => undefined);
  const staticDir = options.staticDir ? normalize(options.staticDir) : undefined;
  const allowedHosts = new Set<string>();
  const allowedOrigins = new Set<string>();
  let headers: Record<string, string> = {};

  const server = createServer((req, res) => {
    void handle(req, res);
  });

  async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const host = String(req.headers.host ?? '').toLowerCase();
    if (!allowedHosts.has(host)) {
      sendJson(res, 421, { ok: false, error: 'unexpected Host header' }, headers);
      return;
    }
    let url: URL;
    try {
      url = new URL(req.url ?? '/', `http://${host}`);
    } catch {
      sendJson(res, 400, { ok: false, error: 'bad request URL' }, headers);
      return;
    }

    if (!url.pathname.startsWith('/api/')) {
      serveStatic(staticDir, url.pathname, req, res, headers);
      return;
    }

    const origin = req.headers.origin;
    if (origin !== undefined && !allowedOrigins.has(origin)) {
      sendJson(res, 403, { ok: false, error: 'cross-origin requests are not allowed' }, headers);
      return;
    }
    const fetchSite = req.headers['sec-fetch-site'];
    if (fetchSite !== undefined && fetchSite !== 'same-origin' && fetchSite !== 'none') {
      sendJson(res, 403, { ok: false, error: 'cross-site requests are not allowed' }, headers);
      return;
    }
    const auth = String(req.headers.authorization ?? '');
    const provided = auth.startsWith('Bearer ') ? auth.slice(7) : undefined;
    if (!tokensEqual(token, provided)) {
      sendJson(res, 401, { ok: false, error: 'missing or invalid session token' }, headers);
      return;
    }

    const method = req.method ?? 'GET';
    try {
      const matched = options.router.match(method, url.pathname);
      if (matched === undefined) throw new ApiError(404, `no such endpoint: ${url.pathname}`);
      if (matched === 'method') throw new ApiError(405, `method ${method} not allowed`);
      const body =
        method === 'GET' || method === 'HEAD' ? undefined : await readBody(req, matched.route.maxBodyBytes);
      const out = await matched.route.handler({
        method,
        path: url.pathname,
        params: matched.params,
        query: url.searchParams,
        body,
        raw: req,
      });
      sendJson(res, out.status ?? 200, out.body, headers);
    } catch (e) {
      if (e instanceof ApiError || e instanceof ValidationError) {
        if (!req.readableEnded) {
          // The body was not (fully) read; drop it and close the connection
          // so leftover bytes are never parsed as a new request.
          await discardBody(req);
          if (req.socket.destroyed) return;
          res.setHeader('Connection', 'close');
        }
        sendJson(res, e.status, { ok: false, error: e.message }, headers);
      } else {
        log(`internal error on ${method} ${url.pathname}: ${e instanceof Error ? e.stack : String(e)}`);
        sendJson(res, 500, { ok: false, error: 'internal server error' }, headers);
      }
    }
  }

  server.on('upgrade', (req, socket, head) => {
    const host = String(req.headers.host ?? '').toLowerCase();
    const origin = req.headers.origin;
    if (!allowedHosts.has(host) || origin === undefined || !allowedOrigins.has(origin) || !options.onUpgrade) {
      socket.write('HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n');
      socket.destroy();
      return;
    }
    options.onUpgrade(req, socket, head);
  });

  // Requests must not hang forever on a slow client.
  server.requestTimeout = 5 * 60_000;
  server.headersTimeout = 30_000;

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(options.port ?? 0, '127.0.0.1', () => {
      server.off('error', reject);
      resolve();
    });
  });

  const port = (server.address() as AddressInfo).port;
  for (const h of [`127.0.0.1:${port}`, `localhost:${port}`]) {
    allowedHosts.add(h);
    allowedOrigins.add(`http://${h}`);
  }
  headers = securityHeaders(port);

  return {
    server,
    port,
    token,
    url: `http://127.0.0.1:${port}/#token=${token}`,
    allowedHosts,
    allowedOrigins,
    close: () =>
      new Promise<void>((resolve) => {
        server.closeAllConnections();
        server.close(() => resolve());
      }),
  };
}
