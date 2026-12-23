// Bottom panel: Terminal, Output (every ohmyfave command the GUI ran) and
// Problems (workflow runs and role runs that need attention).

import type { CSSProperties, JSX } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { socket, type TerminalInfo } from './socket.ts';
import {
  activeTerminal,
  cliLog,
  notify,
  paletteOpen,
  panelTab,
  panelVisible,
  ROLE_INFO,
  selectedRole,
  showManager,
  status,
  terminalFontSize,
  type PanelTab,
} from './state.ts';
import { clearTerminal, copyTerminal, FONT_MAX, FONT_MIN, focusTerminal, TerminalView, terminalMeta, zoomTerminals } from './terminal.tsx';
import { sessionState, statusInfo } from './status.ts';
import { copyText, Icon, RoleChip, timeAgo, useApi } from './ui.tsx';

export function useTerminals(): TerminalInfo[] {
  const [list, setList] = useState<TerminalInfo[]>(socket.terminals);
  useEffect(() => socket.onTerminals(setList), []);
  return list;
}

export async function newTerminal(kind: TerminalInfo['kind'], role?: string): Promise<void> {
  try {
    const t = await socket.createTerminal(kind, role ? { role } : {});
    activeTerminal.value = t.id;
    panelTab.value = 'terminal';
    panelVisible.value = true;
  } catch (e) {
    notify('error', 'Could not open terminal', e instanceof Error ? e.message : String(e));
  }
}

export function terminalIcon(t: TerminalInfo): string {
  return t.kind === 'shell' ? 'terminal' : t.kind === 'agent' ? 'hubot' : 'dashboard';
}

/** Short tab label: the role for agents, the shell name for shells. */
export function terminalLabel(t: TerminalInfo): string {
  if (t.kind === 'agent') return `${ROLE_INFO[t.role ?? '']?.label ?? t.role ?? 'Agent'} agent`;
  if (t.kind === 'tui') return 'OhMyFAVE TUI';
  return t.title;
}

/**
 * Which runtime an agent terminal will start, using the same rule as
 * server/terminals.ts: the native agent when the backend is not "pi" and the
 * ohmyfave-agent binary was found, otherwise the TUI launcher with guarded Pi.
 */
export function agentBackendLabel(): string {
  const st = status.value;
  return st?.settings.agentBackend !== 'pi' && Boolean(st?.nativeAgentFound) ? 'native Rust agent' : 'guarded Pi agent';
}

export function roleColor(t: TerminalInfo): string {
  return (t.role && ROLE_INFO[t.role]?.color) || (t.kind === 'shell' ? '#9ba8c6' : '#ed8747');
}

type TermStatus = ReturnType<typeof sessionState>;

function termStatus(t: TerminalInfo, unread: boolean): TermStatus {
  return sessionState(t, unread);
}

function StatusDot({ t }: { t: TerminalInfo }): JSX.Element {
  const st = termStatus(t, terminalMeta.value[t.id]?.unread ?? false);
  const info = statusInfo(st, 'session');
  const label = t.exited ? `${info.label} (exit ${t.exitCode})` : info.label;
  return <span class={`term-dot ${st}`} role="img" aria-label={label} title={`${label}. ${info.hint}`} />;
}

/** One terminal tab: status dot, kind icon, label, role badge, close. */
export function TermTab({ t, active, onSelect, pill }: { t: TerminalInfo; active: boolean; onSelect: () => void; pill?: boolean }): JSX.Element {
  const info = t.role ? ROLE_INFO[t.role] : undefined;
  return (
    <div
      role="tab"
      tabIndex={0}
      aria-selected={active}
      class={`term-tab ${active ? 'on' : ''} ${pill ? 'pill' : ''}`}
      style={{ '--role': roleColor(t) } as CSSProperties}
      onClick={onSelect}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          onSelect();
        }
      }}
      title={`${t.command}\n${t.cwd}`}
    >
      <StatusDot t={t} />
      <Icon name={terminalIcon(t)} />
      <span class="ellipsis">{terminalLabel(t)}</span>
      {info ? <span class="term-role">{info.short}</span> : null}
      <button
        class="icon-btn term-close"
        aria-label={t.exited ? `Close ${terminalLabel(t)}` : `Kill ${terminalLabel(t)}`}
        title={t.exited ? 'Close' : 'Kill terminal'}
        onClick={(e) => {
          e.stopPropagation();
          socket.kill(t.id);
        }}
      >
        <Icon name="close" />
      </button>
    </div>
  );
}

/** Font / clear / copy actions for one terminal. */
export function TerminalTools({ t }: { t: TerminalInfo }): JSX.Element {
  const size = terminalFontSize.value;
  return (
    <>
      <span class="term-font" role="group" aria-label="Terminal font size">
        <button class="icon-btn" title="Smaller text" aria-label="Smaller text" disabled={size <= FONT_MIN} onClick={() => zoomTerminals(-1)}>
          <Icon name="zoom-out" />
        </button>
        <button class="term-font-size" title="Reset text size" aria-label={`Text size ${size}, reset`} onClick={() => zoomTerminals('reset')}>
          {size}px
        </button>
        <button class="icon-btn" title="Larger text" aria-label="Larger text" disabled={size >= FONT_MAX} onClick={() => zoomTerminals(1)}>
          <Icon name="zoom-in" />
        </button>
      </span>
      <button class="icon-btn" title="Copy selection, or all output (Ctrl+Shift+C copies a selection)" aria-label="Copy terminal output" onClick={() => copyTerminal(t.id)}>
        <Icon name="copy" />
      </button>
      <button
        class="icon-btn"
        title="Clear scrollback"
        aria-label="Clear terminal"
        onClick={() => {
          clearTerminal(t.id);
          focusTerminal(t.id);
        }}
      >
        <Icon name="clear-all" />
      </button>
    </>
  );
}

function TerminalBar({ t }: { t: TerminalInfo }): JSX.Element {
  const st = termStatus(t, false);
  const runSlash = (cmd: string): void => {
    socket.input(t.id, `${cmd}\r`);
    focusTerminal(t.id);
  };
  return (
    <div class="term-bar" style={{ '--role': roleColor(t) } as CSSProperties} title={t.command}>
      {t.role ? <RoleChip role={t.role} /> : <Icon name={terminalIcon(t)} class="term-bar-icon" />}
      <span class="term-cwd ellipsis" title={t.cwd}>
        <Icon name="folder" /> {shortCwd(t.cwd)}
      </span>
      {t.kind === 'agent' && !t.exited ? (
        <div class="row gap-sm">
          <button class="cmd-chip accent" onClick={() => runSlash('/login')} title="Connect a provider">
            /login
          </button>
          <button class="cmd-chip" onClick={() => runSlash('/map')} title="Workspace folder map">
            /map
          </button>
          <button class="cmd-chip accent2" onClick={() => (paletteOpen.value = 'skills')} title="Browse & run skills">
            Skills
          </button>
        </div>
      ) : null}
      <span class="grow" />
      {t.exited ? (
        <span class={`term-state ${st}`}>
          <span class={`term-dot ${st}`} aria-hidden="true" />
          Exited {t.exitCode}
        </span>
      ) : null}
      <TerminalTools t={t} />
    </div>
  );
}

function shortCwd(cwd: string): string {
  const parts = cwd.split('/').filter(Boolean);
  return parts.length > 2 ? `…/${parts.slice(-2).join('/')}` : cwd;
}

function TerminalPanel({ visible }: { visible: boolean }): JSX.Element {
  const list = useTerminals();
  const active = list.find((t) => t.id === activeTerminal.value) ?? list.at(-1);
  useEffect(() => {
    if (visible && list.length === 0) void newTerminal('shell');
  }, [visible, list.length === 0]);
  return (
    <div class="terminal-panel">
      {list.length ? (
        <div class="term-tabs" role="tablist" aria-label="Terminals">
          {list.map((t) => (
            <TermTab key={t.id} t={t} active={t.id === active?.id} onSelect={() => (activeTerminal.value = t.id)} />
          ))}
        </div>
      ) : null}
      {active ? <TerminalBar t={active} /> : null}
      <div class="terminal-views">
        {list.map((t) => (
          <TerminalView key={t.id} id={t.id} visible={visible && t.id === active?.id} />
        ))}
      </div>
    </div>
  );
}

function OutputPanel(): JSX.Element {
  const log = [...cliLog.value].reverse();
  return (
    <div class="output-panel">
      {log.length === 0 ? <div class="muted pad">Commands the GUI runs against the ohmyfave control plane appear here.</div> : null}
      {log.map((i) => (
        <div key={i.id} class={`output-row ${i.ok ? '' : 'failed'}`}>
          <Icon name={i.ok ? 'pass' : 'error'} />
          <span class="muted small nowrap">{new Date(i.startedAt).toLocaleTimeString()}</span>
          <code class="grow ellipsis" title={i.display}>
            {i.display}
          </code>
          {i.mutating ? <span class="tag">change</span> : null}
          <span class="muted small nowrap">{i.durationMs} ms</span>
          {i.exitCode !== null ? <span class="muted small nowrap">exit {i.exitCode}</span> : null}
          {i.error ? <span class="error-text ellipsis" title={i.error}>{i.error}</span> : null}
          <button class="icon-btn" title="Copy command" aria-label="Copy command" onClick={() => copyText(i.display, 'Command copied')}>
            <Icon name="copy" />
          </button>
        </div>
      ))}
    </div>
  );
}

interface InboxItem {
  id: string;
  kind: string;
  severity: 'action' | 'warning' | 'info';
  title: string;
  detail: string;
  at: string;
}

export function useInbox(): InboxItem[] {
  const { data } = useApi<InboxItem[]>('/api/inbox');
  return data ?? [];
}

function ProblemsPanel(): JSX.Element {
  const items = useInbox().filter((i) => i.severity !== 'info');
  return (
    <div class="output-panel">
      {items.length === 0 ? <div class="muted pad">No problems. Workflow runs and role runs that need you will appear here.</div> : null}
      {items.map((i) => (
        <div key={i.id} class="output-row clickable" onClick={() => showManager('inbox')}>
          <Icon name={i.severity === 'action' ? 'bell-dot' : 'warning'} class={i.severity === 'action' ? 'tone-wait-fg' : 'tone-bad-fg'} />
          <span class="grow ellipsis">{i.title}</span>
          <span class="muted small ellipsis">{i.detail}</span>
          <span class="muted small nowrap">{timeAgo(i.at)}</span>
        </div>
      ))}
    </div>
  );
}

export function Panel(): JSX.Element {
  const tab = panelTab.value;
  const problems = useInbox().filter((i) => i.severity !== 'info').length;
  const tabsList: Array<[PanelTab, string, number?]> = [
    ['problems', 'Problems', problems],
    ['output', 'Output'],
    ['terminal', 'Terminal'],
  ];
  return (
    <div class="panel">
      <div class="panel-header">
        {tabsList.map(([id, label, count]) => (
          <button key={id} class={`panel-tab ${tab === id ? 'active' : ''}`} onClick={() => (panelTab.value = id)}>
            {label}
            {count ? <span class="count">{count}</span> : null}
          </button>
        ))}
        <div class="grow" />
        {tab === 'terminal' ? (
          <>
            <button class="icon-btn" title="New shell terminal" aria-label="New shell terminal" onClick={() => void newTerminal('shell')}>
              <Icon name="add" />
            </button>
            <button class="icon-btn" title="Open the OhMyFAVE TUI" aria-label="Open the OhMyFAVE TUI" onClick={() => void newTerminal('tui')}>
              <Icon name="dashboard" />
            </button>
            <button
              class="icon-btn"
              title={`Launch ${agentBackendLabel()} (${ROLE_INFO[selectedRole.value]?.label ?? selectedRole.value})`}
              aria-label={`Launch ${agentBackendLabel()}`}
              onClick={() => void newTerminal('agent', selectedRole.value)}
            >
              <Icon name="hubot" />
            </button>
          </>
        ) : null}
        <button class="icon-btn" title="Hide panel" aria-label="Hide panel" onClick={() => (panelVisible.value = false)}>
          <Icon name="close" />
        </button>
      </div>
      <div class="panel-body">
        <div style={{ display: tab === 'terminal' ? 'flex' : 'none' }} class="fill">
          <TerminalPanel visible={tab === 'terminal'} />
        </div>
        {tab === 'output' ? <OutputPanel /> : null}
        {tab === 'problems' ? <ProblemsPanel /> : null}
      </div>
    </div>
  );
}
