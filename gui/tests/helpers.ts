import { mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { request } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveOhmyfaveBin } from '../server/cli.ts';

export const FAKE_CLI = join(dirname(fileURLToPath(import.meta.url)), 'fixtures', 'fake-ohmyfave.mjs');

export function tempDir(label: string): { path: string; cleanup: () => void } {
  const path = realpathSync(mkdtempSync(join(tmpdir(), `omf-gui-${label}-`)));
  return { path, cleanup: () => rmSync(path, { recursive: true, force: true }) };
}

export function readFakeLog(file: string): Array<{ argv: string[]; cwd: string; startedAt: number; endedAt: number }> {
  try {
    return readFileSync(file, 'utf8')
      .trim()
      .split('\n')
      .filter(Boolean)
      .map((l) => JSON.parse(l) as { argv: string[]; cwd: string; startedAt: number; endedAt: number });
  } catch {
    return [];
  }
}

export interface RawResponse {
  status: number;
  headers: Record<string, string | string[] | undefined>;
  text: string;
  json: any;
}

/** Raw HTTP request so tests can control Host, Origin and other headers that fetch() forbids. */
export function rawRequest(
  port: number,
  options: { method?: string; path?: string; headers?: Record<string, string>; body?: string | Buffer },
): Promise<RawResponse> {
  return new Promise((resolve, reject) => {
    const req = request(
      {
        host: '127.0.0.1',
        port,
        method: options.method ?? 'GET',
        path: options.path ?? '/',
        headers: { host: `127.0.0.1:${port}`, ...(options.headers ?? {}) },
      },
      (res) => {
        const chunks: Buffer[] = [];
        res.on('data', (c: Buffer) => chunks.push(c));
        res.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8');
          let json: unknown;
          try {
            json = JSON.parse(text);
          } catch {
            json = undefined;
          }
          resolve({ status: res.statusCode ?? 0, headers: res.headers, text, json });
        });
      },
    );
    req.on('error', reject);
    if (options.body !== undefined) req.write(options.body);
    req.end();
  });
}

/** Authenticated JSON API call. */
export function api(
  port: number,
  token: string,
  method: string,
  path: string,
  body?: unknown,
): Promise<RawResponse> {
  const headers: Record<string, string> = { authorization: `Bearer ${token}` };
  let payload: string | undefined;
  if (body !== undefined) {
    payload = JSON.stringify(body);
    headers['content-type'] = 'application/json';
  }
  return rawRequest(port, { method, path, headers, ...(payload !== undefined ? { body: payload } : {}) });
}

/** The real ohmyfave binary, when installed; integration tests skip without it. */
export const REAL_BIN = resolveOhmyfaveBin(process.env.OHMYFAVE_BIN);
