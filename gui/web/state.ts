// Client UI state, shared across components via signals.

import { computed, effect, signal } from '@preact/signals';
import { api, type ApiResult } from './api.ts';
import { socket, type CliInvocation, type ServerEvent } from './socket.ts';

export type Surface = 'editor' | 'manager';
export type SideView = 'explorer' | 'search' | 'scm' | 'agents' | 'workflows' | 'harness';
export type PanelTab = 'terminal' | 'output' | 'problems';
export type ManagerView =
  | 'inbox'
  | 'agents'
  | 'map'
  | 'workflows'
  | 'runs'
  | 'plans'
  | 'templates'
  | 'approvals'
  | 'skills'
  | 'context'
  | 'github'
  | 'health'
  | 'start';

export { ROLE_INFO, ROLES } from './roles.ts';

function stored<T>(key: string, fallback: T) {
  let initial = fallback;
  try {
    const raw = localStorage.getItem(`ohmyfave.ui.${key}`);
    if (raw !== null) initial = JSON.parse(raw) as T;
  } catch {
    // Ignore corrupt values.
  }
  const s = signal<T>(initial);
  effect(() => {
    try {
      localStorage.setItem(`ohmyfave.ui.${key}`, JSON.stringify(s.value));
    } catch {
      // Storage may be full or disabled.
    }
  });
  return s;
}

// --- Layout -------------------------------------------------------------------------
export const surface = stored<Surface>('surface', 'manager');
export const sideView = stored<SideView>('sideView', 'explorer');
export const sideVisible = stored('sideVisible', true);
export const sideWidth = stored('sideWidth', 280);
export const panelVisible = stored('panelVisible', true);
export const panelHeight = stored('panelHeight', 240);
export const terminalFontSize = stored('terminalFontSize', 13);
export const panelTab = stored<PanelTab>('panelTab', 'terminal');
export const agentPanelVisible = stored('agentPanelVisible', true);
export const agentPanelWidth = stored('agentPanelWidth', 340);
export const managerView = stored<ManagerView>('managerView', 'inbox');
export const selectedRole = stored('selectedRole', 'god-mode');
export const activeTerminal = signal<string | null>(null);

// Agent Manager selections, so one view can open an item in another.
export const selectedPlan = signal<{ planId: string; revision: number } | null>(null);
export const selectedWorkflowRun = signal<string | null>(null);
export const selectedRun = signal<string | null>(null);
export const workflowsTab = signal<'runs' | 'catalog'>('runs');
export const launcherCommand = signal<string | null>(null);
/** Skill selected in the Skills view (also set by the Agent Map and palette). */
export const selectedSkill = signal<string | null>(null);
/** Node selected in the Agent Map, as "<kind>:<id>". */
export const selectedMapNode = signal<string | null>(null);
export const mapLayers = stored('mapLayers', { skills: true, workflows: false, servers: false });
export const mapAutoRotate = stored<boolean | null>('mapAutoRotate', null);

// --- Server status --------------------------------------------------------------------
export interface Status {
  guiVersion: string;
  platform: string;
  bin: string | null;
  binFound: boolean;
  binError: string | null;
  agentBin?: string | null;
  nativeAgentFound?: boolean;
  version: { harness?: string; name?: string; pinned_pi_version?: string; runtime_mode?: string; agent_backend?: string } | null;
  workspace: string;
  stateDir: string;
  initialized: boolean;
  toCreate: boolean;
  skillsDir: boolean;
  settings: {
    project: string;
    runtimeMode?: string;
    workflowsMode?: string;
    agentBackend?: 'pi' | 'native';
    recentWorkspaces: string[];
  };
  roles: string[];
}
export const status = signal<Status | null>(null);
export const connected = signal(false);
export const workspaceName = computed(() => status.value?.workspace.split(/[\\/]/).filter(Boolean).pop() ?? 'OhMyFAVE');

export async function refreshStatus(): Promise<void> {
  const r = await api.get<Status>('/api/status');
  if (r.ok && r.data) status.value = r.data;
}

// --- Refresh bus: views reload when harness or file state changes -----------------------
export const stateVersion = signal(0);
export const fsVersion = signal(0);
export const cliLog = signal<CliInvocation[]>([]);

export function bumpState(): void {
  stateVersion.value++;
}

// --- Notifications ---------------------------------------------------------------------
export interface Toast {
  id: number;
  kind: 'info' | 'success' | 'error' | 'warning';
  title: string;
  detail?: string | undefined;
  cli?: string | undefined;
}
export const toasts = signal<Toast[]>([]);
let toastSeq = 0;

export function notify(kind: Toast['kind'], title: string, detail?: string, cli?: string): void {
  const id = ++toastSeq;
  toasts.value = [...toasts.value.slice(-4), { id, kind, title, detail, cli }];
  setTimeout(() => dismiss(id), kind === 'error' ? 12_000 : 6000);
}

export function dismiss(id: number): void {
  toasts.value = toasts.value.filter((t) => t.id !== id);
}

/** Shows a toast for an API result and returns it unchanged. */
export function report<T>(r: ApiResult<T>, success: string, failure = 'Action failed'): ApiResult<T> {
  if (r.ok) notify('success', success, undefined, r.cli);
  else notify('error', failure, r.error, r.cli);
  return r;
}

// --- Dialogs -----------------------------------------------------------------------------
export interface ConfirmRequest {
  title: string;
  /** Plain-language consequence of confirming. */
  body: string;
  /** Exact values the operator is approving (shown verbatim, e.g. digests). */
  facts?: Array<[string, string]>;
  cli?: string;
  confirmLabel: string;
  danger?: boolean;
  /** When set, the operator must type this value to enable the confirm button. */
  typeToConfirm?: string;
  resolve: (ok: boolean) => void;
}
export const confirmRequest = signal<ConfirmRequest | null>(null);

export function confirm(req: Omit<ConfirmRequest, 'resolve'>): Promise<boolean> {
  return new Promise((resolve) => {
    confirmRequest.value = { ...req, resolve };
  });
}

export interface PromptField {
  name: string;
  label: string;
  value?: string;
  placeholder?: string;
  hint?: string;
  multiline?: boolean;
  options?: Array<{ value: string; label: string }>;
  pattern?: RegExp;
  patternHint?: string;
  required?: boolean;
}
export interface PromptRequest {
  title: string;
  body?: string;
  fields: PromptField[];
  submitLabel: string;
  /** Live preview of the equivalent CLI command for the current values. */
  cli?: (values: Record<string, string>) => string;
  resolve: (values: Record<string, string> | null) => void;
}
export const promptRequest = signal<PromptRequest | null>(null);

export function prompt(req: Omit<PromptRequest, 'resolve'>): Promise<Record<string, string> | null> {
  return new Promise((resolve) => {
    promptRequest.value = { ...req, resolve };
  });
}

export const paletteOpen = signal<null | 'all' | 'commands' | 'skills' | 'workflows' | 'files'>(null);
export const settingsOpen = signal(false);

// --- Editor tabs ---------------------------------------------------------------------------
export type EditorTab =
  | { kind: 'file'; id: string; path: string; title: string; preview?: boolean }
  | { kind: 'diff'; id: string; path: string; title: string }
  | { kind: 'artifact'; id: string; path: string; title: string }
  | { kind: 'report'; id: string; runId: string; title: string };

export const tabs = stored<EditorTab[]>('tabs', []);
export const activeTab = stored<string | null>('activeTab', null);
export const dirtyTabs = signal<Set<string>>(new Set());
export const revealLine = signal<{ path: string; line: number; column: number } | null>(null);

export function openTab(tab: EditorTab, options: { focusEditor?: boolean } = {}): void {
  const existing = tabs.value.find((t) => t.id === tab.id);
  if (!existing) {
    // A preview tab is replaced by the next preview, as in VS Code.
    const kept = tab.kind === 'file' && tab.preview ? tabs.value.filter((t) => !(t.kind === 'file' && t.preview && !dirtyTabs.value.has(t.id))) : tabs.value;
    tabs.value = [...kept, tab];
  } else if (existing.kind === 'file' && existing.preview && !(tab.kind === 'file' && tab.preview)) {
    tabs.value = tabs.value.map((t) => (t.id === tab.id ? { ...t, preview: false } : t));
  }
  activeTab.value = tab.id;
  if (options.focusEditor !== false) surface.value = 'editor';
}

export function openFile(path: string, options: { preview?: boolean; line?: number; column?: number } = {}): void {
  openTab({ kind: 'file', id: `file:${path}`, path, title: path.split('/').pop() ?? path, preview: options.preview ?? false });
  if (options.line) revealLine.value = { path, line: options.line, column: options.column ?? 1 };
}

export function openArtifact(path: string): void {
  openTab({ kind: 'artifact', id: `artifact:${path}`, path, title: path.split('/').pop() ?? path });
}

export function openDiff(path: string): void {
  openTab({ kind: 'diff', id: `diff:${path}`, path, title: `${path.split('/').pop()} (Working Tree)` });
}

export function openReport(runId: string): void {
  openTab({ kind: 'report', id: `report:${runId}`, runId, title: `Report ${runId}` });
}

export function closeTab(id: string): void {
  const idx = tabs.value.findIndex((t) => t.id === id);
  if (idx < 0) return;
  const next = tabs.value.filter((t) => t.id !== id);
  tabs.value = next;
  if (dirtyTabs.value.has(id)) {
    const d = new Set(dirtyTabs.value);
    d.delete(id);
    dirtyTabs.value = d;
  }
  if (activeTab.value === id) activeTab.value = next[Math.min(idx, next.length - 1)]?.id ?? null;
}

export function setDirty(id: string, dirty: boolean): void {
  if (dirtyTabs.value.has(id) === dirty) return;
  const d = new Set(dirtyTabs.value);
  if (dirty) d.add(id);
  else d.delete(id);
  dirtyTabs.value = d;
}

// --- Navigation helpers ------------------------------------------------------------------
export function showManager(view: ManagerView): void {
  managerView.value = view;
  surface.value = 'manager';
}

export function showPanel(tab: PanelTab): void {
  panelTab.value = tab;
  panelVisible.value = true;
}

export function toggleSurface(): void {
  surface.value = surface.value === 'editor' ? 'manager' : 'editor';
}

// --- Server events -----------------------------------------------------------------------
function onServerEvent(e: ServerEvent): void {
  switch (e.type) {
    case 'cli.invocation':
      cliLog.value = [...cliLog.value.slice(-499), e.invocation];
      break;
    case 'state.changed':
      bumpState();
      if (e.reason === 'init') void refreshStatus();
      break;
    case 'fs.changed':
      fsVersion.value++;
      break;
    case 'workspace.changed':
      tabs.value = [];
      activeTab.value = null;
      void refreshStatus();
      bumpState();
      fsVersion.value++;
      break;
    case 'settings.changed':
      void refreshStatus();
      bumpState();
      break;
    case 'term.exit':
      break;
  }
}

export function startClient(): void {
  socket.onEvent(onServerEvent);
  socket.onStatus((v) => {
    connected.value = v;
    if (v) {
      void refreshStatus();
      bumpState();
    }
  });
  socket.start();
  void refreshStatus();
  void api.get<CliInvocation[]>('/api/cli/history').then((r) => {
    if (r.ok && r.data) cliLog.value = r.data;
  });
}
