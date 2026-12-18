// Browser-side API client. The session token arrives in the URL fragment
// (#token=...), is moved to sessionStorage and removed from the address
// bar, and is sent only as an Authorization header.

const TOKEN_KEY = 'ohmyfave.token';

function readToken(): string {
  const hash = new URLSearchParams(location.hash.slice(1));
  const fromHash = hash.get('token');
  if (fromHash) {
    sessionStorage.setItem(TOKEN_KEY, fromHash);
    hash.delete('token');
    const rest = hash.toString();
    history.replaceState(null, '', `${location.pathname}${location.search}${rest ? `#${rest}` : ''}`);
    return fromHash;
  }
  return sessionStorage.getItem(TOKEN_KEY) ?? '';
}

export const token = readToken();

export interface ApiResult<T = any> {
  ok: boolean;
  data?: T;
  error?: string;
  exitCode?: number | null;
  /** Equivalent ohmyfave command line, when the endpoint ran the CLI. */
  cli?: string;
  note?: string;
  status: number;
}

export class ApiFailure extends Error {
  readonly result: ApiResult;
  constructor(result: ApiResult) {
    super(result.error ?? `request failed (${result.status})`);
    this.result = result;
  }
}

async function request<T>(method: string, path: string, body?: unknown): Promise<ApiResult<T>> {
  const headers: Record<string, string> = { authorization: `Bearer ${token}` };
  if (body !== undefined) headers['content-type'] = 'application/json';
  let res: Response;
  try {
    res = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  } catch (e) {
    return { ok: false, status: 0, error: `cannot reach the OhMyFAVE GUI server (${e instanceof Error ? e.message : e})` };
  }
  let json: any;
  try {
    json = await res.json();
  } catch {
    json = { ok: false, error: `unexpected response (${res.status})` };
  }
  return { ...json, ok: res.ok && json.ok !== false, status: res.status };
}

export const api = {
  get: <T = any>(path: string) => request<T>('GET', path),
  post: <T = any>(path: string, body: unknown = {}) => request<T>('POST', path, body),
  put: <T = any>(path: string, body: unknown) => request<T>('PUT', path, body),
};

/** Like api.get but throws ApiFailure, for loaders that show an error state. */
export async function load<T = any>(path: string): Promise<T> {
  const r = await api.get<T>(path);
  if (!r.ok) throw new ApiFailure(r);
  return r.data as T;
}

export function q(params: Record<string, string | number | undefined | null>): string {
  const s = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== '') s.set(k, String(v));
  const out = s.toString();
  return out ? `?${out}` : '';
}
