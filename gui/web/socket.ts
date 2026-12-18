// Reconnecting WebSocket client for server events and terminal I/O.

import { token } from './api.ts';

export interface TerminalInfo {
  id: string;
  kind: 'shell' | 'tui' | 'agent';
  role: string | null;
  title: string;
  command: string;
  cwd: string;
  cols: number;
  rows: number;
  createdAt: string;
  exited: boolean;
  exitCode: number | null;
}

export type ServerEvent =
  | { type: 'cli.invocation'; invocation: CliInvocation }
  | { type: 'workspace.changed'; workspace: string }
  | { type: 'settings.changed'; settings: unknown }
  | { type: 'state.changed'; reason: string }
  | { type: 'fs.changed'; path: string }
  | { type: 'term.exit'; id: string; exitCode: number | null };

export interface CliInvocation {
  id: number;
  display: string;
  startedAt: string;
  durationMs: number;
  exitCode: number | null;
  ok: boolean;
  error?: string;
  mutating: boolean;
}

type Listener<T> = (value: T) => void;

class Socket {
  private ws: WebSocket | undefined;
  private retry = 0;
  private pending: string[] = [];
  private readonly eventListeners = new Set<Listener<ServerEvent>>();
  private readonly statusListeners = new Set<Listener<boolean>>();
  private readonly termData = new Map<string, Set<Listener<string>>>();
  private readonly termAttached = new Map<string, Set<Listener<{ term: TerminalInfo; replay: string }>>>();
  private readonly created = new Map<string, (r: { term?: TerminalInfo; error?: string }) => void>();
  private readonly listListeners = new Set<Listener<TerminalInfo[]>>();
  private reqSeq = 0;
  connected = false;
  terminals: TerminalInfo[] = [];

  start(): void {
    const url = `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => ws.send(JSON.stringify({ t: 'auth', token }));
    ws.onmessage = (ev) => this.onMessage(JSON.parse(String(ev.data)));
    ws.onclose = (ev) => {
      this.setConnected(false);
      if (ev.code === 4401) return; // bad token: reconnecting will not help
      const delay = Math.min(10_000, 500 * 2 ** this.retry++);
      setTimeout(() => this.start(), delay);
    };
  }

  private setConnected(v: boolean): void {
    this.connected = v;
    for (const fn of this.statusListeners) fn(v);
  }

  private setTerminals(list: TerminalInfo[]): void {
    this.terminals = list;
    for (const fn of this.listListeners) fn(list);
  }

  private onMessage(m: any): void {
    switch (m.t) {
      case 'ready': {
        this.retry = 0;
        this.setConnected(true);
        this.setTerminals(m.terminals);
        for (const p of this.pending.splice(0)) this.ws?.send(p);
        // Re-attach terminals that views are still showing.
        for (const id of this.termData.keys()) this.send({ t: 'term.attach', id });
        break;
      }
      case 'event':
        if (m.event.type === 'term.exit') {
          this.setTerminals(this.terminals.map((t) => (t.id === m.event.id ? { ...t, exited: true, exitCode: m.event.exitCode } : t)));
        }
        for (const fn of this.eventListeners) fn(m.event);
        break;
      case 'term.created': {
        this.setTerminals([...this.terminals.filter((t) => t.id !== m.term.id), m.term]);
        const cb = m.reqId ? this.created.get(m.reqId) : undefined;
        if (cb) {
          this.created.delete(m.reqId);
          cb({ term: m.term });
        }
        break;
      }
      case 'term.attached':
        for (const fn of this.termAttached.get(m.term.id) ?? []) fn({ term: m.term, replay: m.replay });
        break;
      case 'term.data':
        for (const fn of this.termData.get(m.id) ?? []) fn(m.data);
        break;
      case 'term.list':
        this.setTerminals(m.terminals);
        break;
      case 'error': {
        const cb = m.reqId ? this.created.get(m.reqId) : undefined;
        if (cb) {
          this.created.delete(m.reqId);
          cb({ error: m.error });
        } else {
          console.warn('ohmyfave ws error:', m.error);
        }
        break;
      }
    }
  }

  send(msg: unknown): void {
    const text = JSON.stringify(msg);
    if (this.ws && this.ws.readyState === WebSocket.OPEN && this.connected) this.ws.send(text);
    else this.pending.push(text);
  }

  onEvent(fn: Listener<ServerEvent>): () => void {
    this.eventListeners.add(fn);
    return () => this.eventListeners.delete(fn);
  }

  onStatus(fn: Listener<boolean>): () => void {
    this.statusListeners.add(fn);
    return () => this.statusListeners.delete(fn);
  }

  onTerminals(fn: Listener<TerminalInfo[]>): () => void {
    this.listListeners.add(fn);
    return () => this.listListeners.delete(fn);
  }

  createTerminal(kind: TerminalInfo['kind'], options: { role?: string; cols?: number; rows?: number } = {}): Promise<TerminalInfo> {
    const reqId = `r${++this.reqSeq}`;
    return new Promise((resolve, reject) => {
      this.created.set(reqId, (r) => (r.term ? resolve(r.term) : reject(new Error(r.error ?? 'terminal failed'))));
      this.send({ t: 'term.create', kind, reqId, ...options });
    });
  }

  attachTerminal(
    id: string,
    onData: Listener<string>,
    onAttached: Listener<{ term: TerminalInfo; replay: string }>,
  ): () => void {
    const data = this.termData.get(id) ?? new Set();
    data.add(onData);
    this.termData.set(id, data);
    const att = this.termAttached.get(id) ?? new Set();
    att.add(onAttached);
    this.termAttached.set(id, att);
    this.send({ t: 'term.attach', id });
    return () => {
      data.delete(onData);
      att.delete(onAttached);
      if (data.size === 0) {
        this.termData.delete(id);
        this.termAttached.delete(id);
        this.send({ t: 'term.detach', id });
      }
    };
  }

  input(id: string, data: string): void {
    this.send({ t: 'term.input', id, data });
  }

  resize(id: string, cols: number, rows: number): void {
    this.send({ t: 'term.resize', id, cols, rows });
  }

  kill(id: string): void {
    this.send({ t: 'term.kill', id });
  }
}

export const socket = new Socket();
