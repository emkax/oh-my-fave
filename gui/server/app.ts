// Shared server state: the open workspace, GUI settings, the CLI runner and
// an in-process event bus that the WebSocket layer forwards to clients.

import { realpathSync, statSync } from 'node:fs';
import { isAbsolute, join, resolve } from 'node:path';
import { CliRunner, resolveNativeAgentBin, resolveOhmyfaveBin, type CliContext, type CliInvocation } from './cli.ts';
import { loadSettings, pushRecent, saveSettings, type Settings } from './settings.ts';
import { ValidationError } from './validate.ts';

export type ServerEvent =
  | { type: 'cli.invocation'; invocation: CliInvocation }
  | { type: 'workspace.changed'; workspace: string }
  | { type: 'settings.changed'; settings: Settings }
  | { type: 'state.changed'; reason: string }
  | { type: 'fs.changed'; path: string }
  | { type: 'term.exit'; id: string; exitCode: number | null };

export class EventBus {
  private readonly listeners = new Set<(e: ServerEvent) => void>();

  subscribe(fn: (e: ServerEvent) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  publish(event: ServerEvent): void {
    for (const fn of this.listeners) {
      try {
        fn(event);
      } catch {
        // A broken listener must not stop delivery to the others.
      }
    }
  }
}

export interface AppConfig {
  workspace: string;
  /** Explicit ohmyfave path. Launch configuration only, never settable over HTTP. */
  bin?: string | undefined;
  /** Explicit ohmyfave-agent path. Launch configuration only, never settable over HTTP. */
  agentBin?: string | undefined;
  binPrefixArgs?: string[];
  /** Fixed state dir. Default: <workspace>/.harness-state, which matches the CLI default. */
  stateDir?: string | undefined;
  project?: string | undefined;
  configDir: string;
  cliTimeoutMs?: number;
  /** Do not write the settings file (tests). */
  persistSettings?: boolean;
}

/** Resolves a user-supplied directory to a canonical absolute path or throws. */
export function canonicalDirectory(input: string, base = process.cwd()): string {
  if (typeof input !== 'string' || input.length === 0 || input.length > 4096 || input.includes('\0')) {
    throw new ValidationError('path must be a non-empty string');
  }
  const abs = isAbsolute(input) ? input : resolve(base, input);
  let real: string;
  try {
    real = realpathSync(abs);
  } catch {
    throw new ValidationError(`folder does not exist: ${input}`);
  }
  if (!statSync(real).isDirectory()) throw new ValidationError(`not a folder: ${input}`);
  return real;
}

export class App {
  readonly events = new EventBus();
  readonly cli: CliRunner;
  readonly bin: string | undefined;
  readonly agentBin: string | undefined;
  private readonly config: AppConfig;
  private readonly binPrefixArgs: string[];
  private ws: string;
  private settingsValue: Settings;

  constructor(config: AppConfig) {
    this.config = config;
    this.binPrefixArgs = config.binPrefixArgs ?? [];
    this.bin = config.binPrefixArgs ? config.bin : resolveOhmyfaveBin(config.bin);
    this.ws = canonicalDirectory(config.workspace);
    this.agentBin = resolveNativeAgentBin(config.agentBin, process.env.PATH ?? '', this.bin, this.ws);
    this.settingsValue = loadSettings(config.configDir);
    if (config.project) this.settingsValue.project = config.project;
    this.settingsValue.recentWorkspaces = pushRecent(this.settingsValue.recentWorkspaces, this.ws);
    this.persist();
    this.cli = new CliRunner(() => this.cliContext(), {
      ...(config.cliTimeoutMs ? { timeoutMs: config.cliTimeoutMs } : {}),
      onInvocation: (invocation) => this.events.publish({ type: 'cli.invocation', invocation }),
    });
  }

  get workspace(): string {
    return this.ws;
  }

  get stateDir(): string {
    return this.config.stateDir ? resolve(this.config.stateDir) : join(this.ws, '.harness-state');
  }

  get settings(): Settings {
    return { ...this.settingsValue, recentWorkspaces: [...this.settingsValue.recentWorkspaces] };
  }

  cliContext(): CliContext {
    return {
      // An unresolved binary falls back to the bare name; spawning then fails
      // with a clear "binary not found" error instead of crashing the server.
      bin: this.bin ?? 'ohmyfave',
      binPrefixArgs: this.binPrefixArgs,
      workspace: this.ws,
      stateDir: this.stateDir,
      project: this.settingsValue.project,
      runtimeMode: this.settingsValue.runtimeMode,
      workflowsMode: this.settingsValue.workflowsMode,
      agentBackend: this.settingsValue.agentBackend,
    };
  }

  openWorkspace(input: string): string {
    const next = canonicalDirectory(input, this.ws);
    this.ws = next;
    this.settingsValue.recentWorkspaces = pushRecent(this.settingsValue.recentWorkspaces, next);
    this.persist();
    this.events.publish({ type: 'workspace.changed', workspace: next });
    return next;
  }

  updateSettings(patch: Partial<Omit<Settings, 'recentWorkspaces'>>): Settings {
    this.settingsValue = { ...this.settingsValue, ...patch };
    this.persist();
    const settings = this.settings;
    this.events.publish({ type: 'settings.changed', settings });
    return settings;
  }

  private persist(): void {
    if (this.config.persistSettings === false) return;
    try {
      saveSettings(this.config.configDir, this.settingsValue);
    } catch {
      // Settings are a convenience; failing to save must not break the GUI.
    }
  }
}
