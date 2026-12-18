// Bottom panel: Terminal, Output (every ohmyfave command the GUI ran) and
// Problems (workflow runs and role runs that need attention).

import type { JSX } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { socket, type TerminalInfo } from './socket.ts';
import {
  activeTerminal,
  cliLog,
  notify,
  panelTab,
  panelVisible,
  ROLE_INFO,
  selectedRole,
  showManager,
  type PanelTab,
} from './state.ts';
import { TerminalView } from './terminal.tsx';
import { copyText, Icon, timeAgo, useApi } from './ui.tsx';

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

function terminalIcon(t: TerminalInfo): string {
  return t.kind === 'shell' ? 'terminal' : t.kind === 'agent' ? 'hubot' : 'dashboard';
}

function TerminalPanel({ visible }: { visible: boolean }): JSX.Element {
  const list = useTerminals();
  const active = list.find((t) => t.id === activeTerminal.value) ?? list.at(-1);
  useEffect(() => {
    if (visible && list.length === 0) void newTerminal('shell');
  }, [visible, list.length === 0]);
  return (
    <div class="terminal-panel">
      <div class="terminal-views">
        {list.map((t) => (
          <TerminalView key={t.id} id={t.id} visible={visible && t.id === active?.id} />
        ))}
      </div>
      <div class="terminal-list">
        {list.map((t) => (
          <div
            key={t.id}
            class={`terminal-item ${t.id === active?.id ? 'active' : ''}`}
            onClick={() => (activeTerminal.value = t.id)}
            title={`${t.command}\n${t.cwd}`}
          >
            <Icon name={terminalIcon(t)} />
            <span class="ellipsis grow">{t.title}</span>
            {t.exited ? <span class="muted small">exit {t.exitCode}</span> : null}
            <button
              class="icon-btn"
              aria-label={`Kill ${t.title}`}
              title="Kill terminal"
              onClick={(e) => {
                e.stopPropagation();
                socket.kill(t.id);
              }}
            >
              <Icon name="trash" />
            </button>
          </div>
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
              title={`Launch guarded Pi agent (${ROLE_INFO[selectedRole.value]?.label ?? selectedRole.value})`}
              aria-label="Launch guarded Pi agent"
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
