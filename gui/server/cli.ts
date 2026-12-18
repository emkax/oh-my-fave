// Adapter that drives the Rust control plane through the `ohmyfave` CLI.
// Every call spawns the binary with an argv array (never a shell), with
// stdin closed so the CLI never sees a TTY and can never prompt. The Rust
// CLI stays the single authority for policy, approvals and state.

import { spawn } from 'node:child_process';
import { accessSync, constants, realpathSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { delimiter, dirname, isAbsolute, join, relative, sep } from 'node:path';
import type { AgentBackend, RuntimeMode, WorkflowsMode } from './validate.ts';

export interface CliContext {
  /** Absolute path of the ohmyfave executable (or a test stand-in). */
  bin: string;
  /** Arguments placed before everything else, used by tests to run a fake CLI under node. */
  binPrefixArgs?: string[];
  /** Absolute workspace directory; also the child process cwd. */
  workspace: string;
  /** Absolute harness state directory. */
  stateDir: string;
  project: string;
  runtimeMode?: RuntimeMode | undefined;
  workflowsMode?: WorkflowsMode | undefined;
  agentBackend?: AgentBackend | undefined;
}

export interface CliInvocation {
  id: number;
  /** Copy-pasteable command line, relative to the workspace directory. */
  display: string;
  startedAt: string;
  durationMs: number;
  exitCode: number | null;
  ok: boolean;
  error?: string;
  mutating: boolean;
}

export interface CliResult<T = unknown> {
  ok: boolean;
  exitCode: number | null;
  data?: T;
  text?: string;
  error?: string;
  stderr: string;
  invocation: CliInvocation;
}

export interface RunOptions {
  /** Add --json and parse stdout as JSON (default true). */
  json?: boolean;
  /** Serialize with other state-changing calls (default false). */
  mutating?: boolean;
  timeoutMs?: number;
  /** Use this state directory for one call instead of the workspace one. */
  stateDir?: string;
}

export interface CliRunnerOptions {
  timeoutMs?: number;
  maxOutputBytes?: number;
  historySize?: number;
  onInvocation?: (inv: CliInvocation) => void;
}

const DEFAULT_TIMEOUT_MS = 120_000;
const DEFAULT_MAX_OUTPUT = 16 * 1024 * 1024;
const KILL_GRACE_MS = 3_000;
const SAFE_SHELL_WORD = /^[A-Za-z0-9_\/.,:=@%+-]+$/;

/** Quote one argument for a POSIX shell, only when needed. */
export function shellQuote(arg: string): string {
  if (arg.length > 0 && SAFE_SHELL_WORD.test(arg)) return arg;
  return `'${arg.replace(/'/g, `'\\''`)}'`;
}

function displayPath(abs: string, workspace: string): string {
  if (abs === workspace) return '.';
  if (abs.startsWith(workspace + sep)) return `./${relative(workspace, abs).split(sep).join('/')}`;
  return abs;
}

/** Rewrites absolute workspace paths in argv so the display is portable. */
function displayArg(arg: string, workspace: string): string {
  const eq = arg.indexOf('=');
  if (arg.startsWith('--') && eq > 0) {
    const value = arg.slice(eq + 1);
    if (isAbsolute(value)) return `${arg.slice(0, eq + 1)}${displayPath(value, workspace)}`;
    return arg;
  }
  return isAbsolute(arg) ? displayPath(arg, workspace) : arg;
}

export function globalArgs(ctx: CliContext, json: boolean): string[] {
  const out: string[] = [];
  if (json) out.push('--json');
  out.push(`--state-dir=${ctx.stateDir}`, `--project=${ctx.project}`);
  if (ctx.runtimeMode) out.push(`--runtime-mode=${ctx.runtimeMode}`);
  if (ctx.workflowsMode) out.push(`--workflows-mode=${ctx.workflowsMode}`);
  if (ctx.agentBackend) out.push(`--agent-backend=${ctx.agentBackend}`);
  return out;
}

/** Human-facing command line. Omits flags that equal the CLI defaults when run from the workspace. */
export function displayCommand(ctx: CliContext, args: string[], json: boolean): string {
  const parts = ['ohmyfave'];
  if (json) parts.push('--json');
  if (ctx.stateDir !== join(ctx.workspace, '.harness-state')) {
    parts.push(`--state-dir=${displayPath(ctx.stateDir, ctx.workspace)}`);
  }
  if (ctx.project !== 'proj-local') parts.push(`--project=${ctx.project}`);
  if (ctx.runtimeMode) parts.push(`--runtime-mode=${ctx.runtimeMode}`);
  if (ctx.workflowsMode) parts.push(`--workflows-mode=${ctx.workflowsMode}`);
  if (ctx.agentBackend) parts.push(`--agent-backend=${ctx.agentBackend}`);
  for (const a of args) parts.push(displayArg(a, ctx.workspace));
  return parts.map(shellQuote).join(' ');
}

function isExecutable(p: string): boolean {
  try {
    if (!statSync(p).isFile()) return false;
    accessSync(p, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * Finds the ohmyfave binary: an explicit path first, then PATH, then the
 * usual install locations (`~/.local/bin`, `~/.cargo/bin`).
 */
export function resolveOhmyfaveBin(explicit?: string, envPath = process.env.PATH ?? ''): string | undefined {
  if (explicit) {
    return isExecutable(explicit) ? realpathSync(explicit) : undefined;
  }
  const names = process.platform === 'win32' ? ['ohmyfave.exe', 'ohmyfave'] : ['ohmyfave'];
  const dirs = [
    ...envPath.split(delimiter).filter(Boolean),
    join(homedir(), '.local', 'bin'),
    join(homedir(), '.cargo', 'bin'),
  ];
  for (const dir of dirs) {
    for (const name of names) {
      const candidate = join(dir, name);
      if (isExecutable(candidate)) return realpathSync(candidate);
    }
  }
  return undefined;
}

/**
 * Finds the native Rust `ohmyfave-agent` binary: explicit override, sibling of
 * `ohmyfave`, local Cargo target directories, PATH, or user cargo/local bins.
 */
export function resolveNativeAgentBin(
  explicit?: string,
  envPath = process.env.PATH ?? '',
  ohmyfaveBin?: string,
  workspace?: string,
): string | undefined {
  const candidate = explicit || process.env.OHMYFAVE_AGENT_BIN;
  if (candidate) {
    return isExecutable(candidate) ? realpathSync(candidate) : undefined;
  }
  const names = process.platform === 'win32' ? ['ohmyfave-agent.exe', 'ohmyfave-agent'] : ['ohmyfave-agent'];
  const dirs = [
    ...(ohmyfaveBin ? [dirname(ohmyfaveBin)] : []),
    ...(workspace ? [join(workspace, 'target', 'debug'), join(workspace, 'target', 'release')] : []),
    join(process.cwd(), '..', 'target', 'debug'),
    join(process.cwd(), '..', 'target', 'release'),
    ...envPath.split(delimiter).filter(Boolean),
    join(homedir(), '.local', 'bin'),
    join(homedir(), '.cargo', 'bin'),
  ];
  for (const dir of dirs) {
    for (const name of names) {
      const p = join(dir, name);
      if (isExecutable(p)) return realpathSync(p);
    }
  }
  return undefined;
}

function firstLine(text: string, max = 400): string {
  const line = text.trim().split('\n')[0] ?? '';
  return line.length > max ? `${line.slice(0, max)}...` : line;
}

export class CliRunner {
  private readonly getContext: () => CliContext;
  private readonly timeoutMs: number;
  private readonly maxOutputBytes: number;
  private readonly historySize: number;
  private readonly onInvocation: ((inv: CliInvocation) => void) | undefined;
  private readonly log: CliInvocation[] = [];
  private nextId = 1;
  private mutationTail: Promise<unknown> = Promise.resolve();

  constructor(getContext: () => CliContext, options: CliRunnerOptions = {}) {
    this.getContext = getContext;
    this.timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    this.maxOutputBytes = options.maxOutputBytes ?? DEFAULT_MAX_OUTPUT;
    this.historySize = options.historySize ?? 200;
    this.onInvocation = options.onInvocation;
  }

  history(): CliInvocation[] {
    return [...this.log];
  }

  run<T = unknown>(args: string[], options: RunOptions = {}): Promise<CliResult<T>> {
    if (!options.mutating) return this.exec<T>(args, options);
    // State-changing commands run one at a time so two GUI actions never race
    // on the SQLite store or on compare-and-swap revisions.
    const next = this.mutationTail.then(
      () => this.exec<T>(args, options),
      () => this.exec<T>(args, options),
    );
    this.mutationTail = next.catch(() => undefined);
    return next;
  }

  private record(inv: CliInvocation): void {
    this.log.push(inv);
    if (this.log.length > this.historySize) this.log.splice(0, this.log.length - this.historySize);
    this.onInvocation?.(inv);
  }

  private exec<T>(args: string[], options: RunOptions): Promise<CliResult<T>> {
    const baseCtx = this.getContext();
    const ctx = options.stateDir ? { ...baseCtx, stateDir: options.stateDir } : baseCtx;
    const json = options.json ?? true;
    const timeoutMs = options.timeoutMs ?? this.timeoutMs;
    const argv = [...(ctx.binPrefixArgs ?? []), ...globalArgs(ctx, json), ...args];
    const started = Date.now();
    const base: CliInvocation = {
      id: this.nextId++,
      display: displayCommand(ctx, args, json),
      startedAt: new Date(started).toISOString(),
      durationMs: 0,
      exitCode: null,
      ok: false,
      mutating: options.mutating ?? false,
    };

    return new Promise((resolve) => {
      const out: Buffer[] = [];
      const err: Buffer[] = [];
      let outBytes = 0;
      let errBytes = 0;
      let overflow = false;
      let timedOut = false;
      let settled = false;
      let timer: NodeJS.Timeout | undefined;

      const finish = (exitCode: number | null, spawnError?: string): void => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        const stdout = Buffer.concat(out).toString('utf8');
        const stderr = Buffer.concat(err).toString('utf8');
        const result: CliResult<T> = {
          ok: false,
          exitCode,
          stderr,
          invocation: { ...base, exitCode, durationMs: Date.now() - started },
        };

        if (spawnError) {
          result.error = spawnError;
        } else if (timedOut) {
          result.error = `ohmyfave timed out after ${timeoutMs} ms`;
        } else if (overflow) {
          result.error = `ohmyfave output exceeded ${this.maxOutputBytes} bytes`;
        } else if (json) {
          const trimmed = stdout.trim();
          let parsed: unknown;
          try {
            parsed = trimmed.length ? JSON.parse(trimmed) : undefined;
          } catch {
            parsed = undefined;
          }
          const envelope = parsed as { ok?: unknown; error?: unknown } | undefined;
          if (parsed === undefined) {
            result.error = exitCode === 0
              ? `ohmyfave returned non-JSON output: ${firstLine(trimmed || stderr)}`
              : firstLine(stderr || trimmed) || `ohmyfave exited with code ${exitCode}`;
          } else if (envelope && typeof envelope === 'object' && envelope.ok === false) {
            result.error = typeof envelope.error === 'string' ? envelope.error : 'ohmyfave reported an error';
          } else if (exitCode !== 0) {
            result.data = parsed as T;
            result.error = `ohmyfave exited with code ${exitCode}`;
          } else {
            result.ok = true;
            result.data = parsed as T;
          }
        } else if (exitCode === 0) {
          result.ok = true;
          result.text = stdout;
        } else {
          result.error = firstLine(stderr.replace(/^error:\s*/, '')) || `ohmyfave exited with code ${exitCode}`;
        }

        result.invocation.ok = result.ok;
        if (result.error) result.invocation.error = result.error;
        this.record(result.invocation);
        resolve(result);
      };

      let child: ReturnType<typeof spawn>;
      try {
        child = spawn(ctx.bin, argv, {
          cwd: ctx.workspace,
          env: { ...process.env, NO_COLOR: '1' },
          stdio: ['ignore', 'pipe', 'pipe'],
          shell: false,
          windowsHide: true,
        });
      } catch (e) {
        // Synchronous spawn failures (for example an invalid cwd).
        const message = e instanceof Error ? e.message : String(e);
        finish(null, `could not start ohmyfave (${ctx.bin}): ${message}`);
        return;
      }

      timer = setTimeout(() => {
        timedOut = true;
        child.kill('SIGTERM');
        setTimeout(() => child.kill('SIGKILL'), KILL_GRACE_MS).unref();
      }, timeoutMs);

      child.stdout?.on('data', (chunk: Buffer) => {
        outBytes += chunk.length;
        if (outBytes > this.maxOutputBytes) {
          if (!overflow) {
            overflow = true;
            child.kill('SIGKILL');
          }
          return;
        }
        out.push(chunk);
      });
      child.stderr?.on('data', (chunk: Buffer) => {
        errBytes += chunk.length;
        if (errBytes <= 1024 * 1024) err.push(chunk);
      });
      child.on('error', (e: NodeJS.ErrnoException) => {
        const hint = e.code === 'ENOENT' ? 'binary not found' : e.message;
        finish(null, `could not start ohmyfave (${ctx.bin}): ${hint}`);
      });
      child.on('close', (code) => finish(code));
    });
  }
}

/** Maps a failed CLI result to an HTTP status code. */
export function httpStatusForCli(result: CliResult): number {
  if (result.ok) return 200;
  switch (result.exitCode) {
    case 2:
      return 400; // validation
    case 3:
      return 409; // policy denied, approval required, state conflict
    case 4:
      return 422; // not found, runtime, io
    case null:
      return 503; // binary missing, timeout, output overflow
    default:
      return 500;
  }
}
