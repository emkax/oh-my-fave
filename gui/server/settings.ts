// Small persisted settings file for the GUI (not harness state).
// Location: $OHMYFAVE_GUI_CONFIG_DIR, else $XDG_CONFIG_HOME/ohmyfave-gui,
// else %APPDATA%\ohmyfave-gui on Windows, else ~/.config/ohmyfave-gui.

import { chmodSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import {
  AGENT_BACKENDS,
  RUNTIME_MODES,
  WORKFLOWS_MODES,
  type AgentBackend,
  type RuntimeMode,
  type WorkflowsMode,
} from './validate.ts';

export interface Settings {
  project: string;
  runtimeMode?: RuntimeMode | undefined;
  workflowsMode?: WorkflowsMode | undefined;
  agentBackend?: AgentBackend | undefined;
  recentWorkspaces: string[];
}

export const DEFAULT_SETTINGS: Settings = { project: 'proj-local', recentWorkspaces: [] };
const MAX_RECENT = 10;
const PROJECT = /^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}$/;

export function defaultConfigDir(env: NodeJS.ProcessEnv = process.env): string {
  if (env.OHMYFAVE_GUI_CONFIG_DIR) return env.OHMYFAVE_GUI_CONFIG_DIR;
  if (env.XDG_CONFIG_HOME) return join(env.XDG_CONFIG_HOME, 'ohmyfave-gui');
  if (process.platform === 'win32' && env.APPDATA) return join(env.APPDATA, 'ohmyfave-gui');
  return join(homedir(), '.config', 'ohmyfave-gui');
}

/** Parses stored settings, dropping anything malformed instead of failing startup. */
export function sanitizeSettings(raw: unknown): Settings {
  const out: Settings = { ...DEFAULT_SETTINGS, recentWorkspaces: [] };
  if (!raw || typeof raw !== 'object') return out;
  const r = raw as Record<string, unknown>;
  if (typeof r.project === 'string' && PROJECT.test(r.project)) out.project = r.project;
  if (typeof r.runtimeMode === 'string' && (RUNTIME_MODES as readonly string[]).includes(r.runtimeMode)) {
    out.runtimeMode = r.runtimeMode as RuntimeMode;
  }
  if (typeof r.workflowsMode === 'string' && (WORKFLOWS_MODES as readonly string[]).includes(r.workflowsMode)) {
    out.workflowsMode = r.workflowsMode as WorkflowsMode;
  }
  if (typeof r.agentBackend === 'string' && (AGENT_BACKENDS as readonly string[]).includes(r.agentBackend)) {
    out.agentBackend = r.agentBackend as AgentBackend;
  }
  if (Array.isArray(r.recentWorkspaces)) {
    out.recentWorkspaces = r.recentWorkspaces
      .filter((p): p is string => typeof p === 'string' && p.length > 0 && p.length < 4096)
      .slice(0, MAX_RECENT);
  }
  return out;
}

export function loadSettings(configDir: string): Settings {
  try {
    return sanitizeSettings(JSON.parse(readFileSync(join(configDir, 'settings.json'), 'utf8')));
  } catch {
    return { ...DEFAULT_SETTINGS, recentWorkspaces: [] };
  }
}

export function saveSettings(configDir: string, settings: Settings): void {
  mkdirSync(configDir, { recursive: true, mode: 0o700 });
  const file = join(configDir, 'settings.json');
  const tmp = `${file}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(settings, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, file);
  try {
    chmodSync(file, 0o600);
  } catch {
    // Best effort on platforms without POSIX permissions.
  }
}

export function pushRecent(list: string[], workspace: string): string[] {
  return [workspace, ...list.filter((p) => p !== workspace)].slice(0, MAX_RECENT);
}
