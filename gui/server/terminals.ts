// Pseudo-terminals for the bottom panel and the agent view.
//   shell : the user's shell in the workspace folder
//   tui   : the ohmyfave TUI (`ohmyfave tui --dir=<workspace>`)
//   agent : the TUI preselected on a role, then Enter is sent once the
//           launcher has rendered, which is the TUI's own guarded Pi launch
//           path (isolation flags and per-session gateway unchanged).
// Terminals outlive WebSocket connections so a reload can reattach and
// replay recent output.

import { randomBytes } from 'node:crypto';
import { existsSync } from 'node:fs';
import { createRequire } from 'node:module';
import type { IPty } from 'node-pty';
import type { App } from './app.ts';
import { globalArgs } from './cli.ts';
import { role as parseRole, ValidationError, type Role } from './validate.ts';

function loadNodePty(): typeof import('node-pty') {
  // Do not reference `require` here: esbuild's ESM output (dist/server/main.mjs)
  // replaces it with a shim that throws "Dynamic require is not supported".
  // `__filename` exists only in the CommonJS Electron bundle; the ESM server and
  // node --test use import.meta.url.
  const anchor = typeof __filename === 'string' ? __filename : import.meta.url;
  return createRequire(anchor)('node-pty') as typeof import('node-pty');
}

export type TerminalKind = 'shell' | 'tui' | 'agent';

export interface TerminalInfo {
  id: string;
  kind: TerminalKind;
  role: Role | null;
  title: string;
  /** Copy-pasteable command for the terminal (shell terminals show the shell path). */
  command: string;
  cwd: string;
  cols: number;
  rows: number;
  createdAt: string;
  exited: boolean;
  exitCode: number | null;
}

export interface TerminalSpawn {
  file: string;
  args: string[];
  cwd: string;
  env: NodeJS.ProcessEnv;
  cols: number;
  rows: number;
}

/** Minimal PTY surface so tests can inject a fake. */
export interface PtyLike {
  onData(cb: (data: string) => void): void;
  onExit(cb: (e: { exitCode: number; signal?: number | undefined }) => void): void;
  write(data: string): void;
  resize(cols: number, rows: number): void;
  kill(signal?: string): void;
  pause?(): void;
  resume?(): void;
}

export type PtyFactory = (spec: TerminalSpawn) => PtyLike;

export const MAX_TERMINALS = 16;
export const MAX_INPUT_CHARS = 64 * 1024;
const REPLAY_BYTES = 256 * 1024;
const AUTO_LAUNCH_MARKERS = ['Entertolaunchguarded', 'Enterlaunch', 'SelectAgentRole'];
const AUTO_LAUNCH_SCAN_LIMIT = 256 * 1024;
const ID = /^term-[0-9a-f]{12}$/;

// Environment variables that must not leak into user or agent terminals.
const STRIP_ENV = [/^ELECTRON_/, /^OHMYFAVE_GUI_/, /^NODE_OPTIONS$/, /^npm_/];

export function terminalEnv(base: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {};
  for (const [k, v] of Object.entries(base)) {
    if (v === undefined || STRIP_ENV.some((re) => re.test(k))) continue;
    env[k] = v;
  }
  env.TERM = 'xterm-256color';
  env.COLORTERM = 'truecolor';
  env.TERM_PROGRAM = 'OhMyFAVE';
  return env;
}

export function defaultShell(env: NodeJS.ProcessEnv = process.env): { file: string; args: string[] } {
  if (process.platform === 'win32') {
    const comspec =
      env.COMSPEC ||
      env.ComSpec ||
      Object.entries(env).find(([k]) => k.toLowerCase() === 'comspec')?.[1];
    return { file: comspec || 'cmd.exe', args: [] };
  }
  const candidates = [env.SHELL, '/bin/bash', '/bin/zsh', '/bin/sh'].filter((s): s is string => !!s);
  const file = candidates.find((s) => existsSync(s)) ?? '/bin/sh';
  return { file, args: ['-l'] };
}

/** Strips ANSI/VT escape sequences and all whitespace, for marker detection in TUI output. */
export function collapseTerminalText(data: string): string {
  return data
    .replace(/\x1b\[[0-9;?<>=!]*[ -\/]*[@-~]/g, '')
    .replace(/\x1b\][^\x07\x1b]*(\x07|\x1b\\)/g, '')
    .replace(/\x1b[@-_]/g, '')
    .replace(/\s+/g, '');
}

function clampInt(value: unknown, min: number, max: number, label: string): number {
  if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) {
    throw new ValidationError(`${label} must be an integer between ${min} and ${max}`);
  }
  return value;
}

export function terminalId(value: unknown): string {
  if (typeof value !== 'string' || !ID.test(value)) throw new ValidationError('unknown terminal id');
  return value;
}

export const nodePtyFactory: PtyFactory = (spec) => {
  const pty = loadNodePty();
  const p: IPty = pty.spawn(spec.file, spec.args, {
    name: 'xterm-256color',
    cols: spec.cols,
    rows: spec.rows,
    cwd: spec.cwd,
    env: spec.env as Record<string, string>,
  });
  const cleanupWinConPty = (): void => {
    if (process.platform !== 'win32') return;
    const win = p as IPty & {
      _socket?: { destroy?: () => void };
      _agent?: {
        _conoutSocketWorker?: { dispose?: () => void };
        _inSocket?: { destroy?: () => void };
        _outSocket?: { destroy?: () => void };
      };
    };
    try {
      win._agent?._conoutSocketWorker?.dispose?.();
      win._agent?._inSocket?.destroy?.();
      win._agent?._outSocket?.destroy?.();
      win._socket?.destroy?.();
    } catch {
      // Best effort cleanup for node-pty Windows ConPTY worker handles after exit.
    }
  };
  return {
    onData: (cb) => void p.onData(cb),
    onExit: (cb) =>
      void p.onExit((e) => {
        cb(e);
        setTimeout(cleanupWinConPty, 50);
      }),
    write: (d) => p.write(d),
    resize: (c, r) => p.resize(c, r),
    kill: (s) => {
      p.kill(s);
      cleanupWinConPty();
    },
    pause: () => p.pause(),
    resume: () => p.resume(),
  };
};

interface Term {
  info: TerminalInfo;
  pty: PtyLike;
  replay: string[];
  replayBytes: number;
  listeners: Set<(data: string) => void>;
  autoLaunchPending: boolean;
  scanned: string;
}

export interface CreateTerminalRequest {
  kind: unknown;
  role?: unknown;
  cols?: unknown;
  rows?: unknown;
}

export class TerminalManager {
  private readonly app: App;
  private readonly factory: PtyFactory;
  private readonly terms = new Map<string, Term>();

  constructor(app: App, factory: PtyFactory = nodePtyFactory) {
    this.app = app;
    this.factory = factory;
  }

  list(): TerminalInfo[] {
    return [...this.terms.values()].map((t) => ({ ...t.info }));
  }

  /** Builds the spawn spec for a terminal. Exported for tests. */
  spawnSpec(kind: TerminalKind, role: Role | null, cols: number, rows: number): { spec: TerminalSpawn; title: string; command: string } {
    const cwd = this.app.workspace;
    const env = terminalEnv();
    if (kind === 'shell') {
      const sh = defaultShell(env);
      return { spec: { file: sh.file, args: sh.args, cwd, env, cols, rows }, title: sh.file.split(/[\\/]/).pop() ?? 'shell', command: sh.file };
    }
    const ctx = this.app.cliContext();
    const wantsNative =
      (ctx.binPrefixArgs?.length ?? 0) === 0 &&
      this.app.settings.agentBackend !== 'pi' &&
      Boolean(this.app.agentBin);
    if (kind === 'agent' && role && wantsNative && this.app.agentBin) {
      if (this.app.bin) {
        env.OHMYFAVE_BIN = this.app.bin;
      }
      env.HARNESS_INTERACTIVE_ROLE = role;
      const args = ['--role', role, '--cwd', cwd];
      return {
        spec: { file: this.app.agentBin, args, cwd, env, cols, rows },
        title: `Agent (native): ${role}`,
        command: `ohmyfave-agent --role ${role} --cwd .`,
      };
    }
    if (!this.app.bin) throw new ValidationError('ohmyfave binary not found; set --ohmyfave-bin or OHMYFAVE_BIN');
    const args = [...globalArgs(ctx, false), 'tui', `--dir=${cwd}`];
    if (role) args.push(`--role=${role}`);
    const display = ['ohmyfave', 'tui', '--dir=.', ...(role ? [`--role=${role}`] : [])].join(' ');
    const title = kind === 'agent' ? `Agent: ${role}` : 'OhMyFAVE TUI';
    return { spec: { file: ctx.bin, args: [...(ctx.binPrefixArgs ?? []), ...args], cwd, env, cols, rows }, title, command: display };
  }

  create(req: CreateTerminalRequest): TerminalInfo {
    if (this.terms.size >= MAX_TERMINALS) {
      throw new ValidationError(`at most ${MAX_TERMINALS} terminals can be open; close one first`);
    }
    const kind = req.kind;
    if (kind !== 'shell' && kind !== 'tui' && kind !== 'agent') throw new ValidationError("kind must be 'shell', 'tui' or 'agent'");
    const role = kind === 'agent' ? parseRole(req.role) : req.role === undefined || req.role === null || req.role === '' ? null : parseRole(req.role);
    if (kind === 'shell' && role) throw new ValidationError('shell terminals do not take a role');
    const cols = req.cols === undefined ? 120 : clampInt(req.cols, 2, 1000, 'cols');
    const rows = req.rows === undefined ? 30 : clampInt(req.rows, 1, 500, 'rows');

    const { spec, title, command } = this.spawnSpec(kind, role, cols, rows);
    const pty = this.factory(spec);
    const id = `term-${randomBytes(6).toString('hex')}`;
    const usesNativeAgent =
      kind === 'agent' &&
      (this.app.cliContext().binPrefixArgs?.length ?? 0) === 0 &&
      this.app.settings.agentBackend !== 'pi' &&
      Boolean(this.app.agentBin);
    const term: Term = {
      info: { id, kind, role, title, command, cwd: spec.cwd, cols, rows, createdAt: new Date().toISOString(), exited: false, exitCode: null },
      pty,
      replay: [],
      replayBytes: 0,
      listeners: new Set(),
      autoLaunchPending: kind === 'agent' && !usesNativeAgent,
      scanned: '',
    };
    this.terms.set(id, term);

    pty.onData((data) => {
      term.replay.push(data);
      term.replayBytes += data.length;
      while (term.replayBytes > REPLAY_BYTES && term.replay.length > 1) {
        term.replayBytes -= term.replay.shift()!.length;
      }
      for (const fn of term.listeners) fn(data);
      if (term.autoLaunchPending) this.maybeAutoLaunch(term, data);
    });
    pty.onExit(({ exitCode }) => {
      term.info.exited = true;
      term.info.exitCode = exitCode;
      this.app.events.publish({ type: 'term.exit', id, exitCode });
      // A closed TUI or agent session may have changed harness state.
      if (kind !== 'shell') this.app.events.publish({ type: 'state.changed', reason: 'terminal-exit' });
    });
    return { ...term.info };
  }

  private maybeAutoLaunch(term: Term, data: string): void {
    term.scanned += collapseTerminalText(data);
    if (AUTO_LAUNCH_MARKERS.some((m) => term.scanned.includes(m))) {
      term.autoLaunchPending = false;
      term.scanned = '';
      // Give the TUI a moment to finish its first frame before pressing Enter.
      setTimeout(() => {
        if (!term.info.exited) term.pty.write('\r');
      }, 150).unref();
    } else if (term.scanned.length > AUTO_LAUNCH_SCAN_LIMIT) {
      term.autoLaunchPending = false;
      term.scanned = '';
    }
  }

  private get(idInput: unknown): Term {
    const term = this.terms.get(terminalId(idInput));
    if (!term) throw new ValidationError('unknown terminal id');
    return term;
  }

  /** Subscribes to output; returns the replay buffer and an unsubscribe function. */
  attach(idInput: unknown, onData: (data: string) => void): { info: TerminalInfo; replay: string; detach: () => void } {
    const term = this.get(idInput);
    term.listeners.add(onData);
    return { info: { ...term.info }, replay: term.replay.join(''), detach: () => term.listeners.delete(onData) };
  }

  write(idInput: unknown, data: unknown): void {
    const term = this.get(idInput);
    if (typeof data !== 'string' || data.length > MAX_INPUT_CHARS) throw new ValidationError('input must be a string of at most 64 KB');
    if (!term.info.exited) term.pty.write(data);
  }

  resize(idInput: unknown, cols: unknown, rows: unknown): void {
    const term = this.get(idInput);
    const c = clampInt(cols, 2, 1000, 'cols');
    const r = clampInt(rows, 1, 500, 'rows');
    term.info.cols = c;
    term.info.rows = r;
    if (!term.info.exited) {
      try {
        term.pty.resize(c, r);
      } catch {
        // The process may have exited between the check and the call.
      }
    }
  }

  kill(idInput: unknown): void {
    const term = this.get(idInput);
    this.terms.delete(term.info.id);
    term.listeners.clear();
    if (!term.info.exited) {
      try {
        term.pty.kill();
      } catch {
        // Already gone.
      }
    }
  }

  /** Flow control: stops reading from the PTY while a client is slow to receive. */
  setPaused(id: string, paused: boolean): void {
    const term = this.terms.get(id);
    if (!term || term.info.exited) return;
    if (paused) term.pty.pause?.();
    else term.pty.resume?.();
  }

  dispose(): void {
    for (const id of [...this.terms.keys()]) this.kill(id);
  }
}
