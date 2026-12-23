// Application shell: title bar with the Editor / Agent Manager toggle,
// activity bar, side bar, editor area, agent panel, bottom panel and status bar.

import type { JSX } from 'preact';
import { useEffect } from 'preact/hooks';
import { AgentPanel } from './agent.tsx';
import { Overlays } from './dialogs.tsx';
import { EditorArea, requestCloseTab, saveFile } from './editor.tsx';
import { AgentManager, HarnessSideView, WorkflowsSideView } from './manager.tsx';
import { newTerminal, Panel, useInbox } from './panel.tsx';
import { ExplorerView, ScmView, SearchView } from './sidebar.tsx';
import {
  activeTab,
  agentPanelVisible,
  agentPanelWidth,
  connected,
  managerView,
  paletteOpen,
  panelHeight,
  panelTab,
  panelVisible,
  ROLE_INFO,
  selectedRole,
  settingsOpen,
  showManager,
  sideView,
  sideVisible,
  sideWidth,
  status,
  surface,
  tabs,
  toggleSurface,
  workspaceName,
  type SideView,
} from './state.ts';
import { Icon, Sash } from './ui.tsx';

const ACTIVITIES: Array<[SideView, string, string]> = [
  ['explorer', 'files', 'Explorer (Ctrl+Shift+E)'],
  ['search', 'search', 'Search (Ctrl+Shift+F)'],
  ['scm', 'source-control', 'Source Control (Ctrl+Shift+G)'],
  ['workflows', 'symbol-event', 'Workflows'],
  ['harness', 'sparkle', 'Skills & Slash Commands (Ctrl+Shift+K)'],
];

function TitleBar(): JSX.Element {
  const s = surface.value;
  const inboxCount = useInbox().filter((i) => i.severity === 'action').length;
  return (
    <header class="titlebar">
      <div class="titlebar-left">
        <span class="brand-lockup" title="OhMyFAVE by FAVE Solution">
          <img src="/favicon.svg" alt="" width="20" height="20" />
          <span class="brand">
            <span class="brand-oh">OhMy</span>
            <span class="brand-fave">FAVE</span>
          </span>
        </span>
        <button class="title-btn" onClick={() => (settingsOpen.value = true)} title="Open folder, project and runtime settings">
          <Icon name="folder-opened" /> {workspaceName.value}
        </button>
      </div>
      <button class="command-center" onClick={() => (paletteOpen.value = 'all')} title="Search files, /commands, #skills (Ctrl+K)">
        <Icon name="search" /> Search files, /commands, skills… <kbd>Ctrl</kbd>
        <kbd>K</kbd>
      </button>
      <div class="titlebar-right">
        <button class="title-pill" onClick={() => (paletteOpen.value = 'skills')} title="Skills & Slash Commands (Ctrl+Shift+K)">
          <Icon name="sparkle" /> Skills & /
        </button>
        <div class="surface-toggle" role="tablist" aria-label="Surface" title="Toggle surface (Ctrl+Shift+M)">
          <button role="tab" aria-selected={s === 'editor'} class={s === 'editor' ? 'on' : ''} onClick={() => (surface.value = 'editor')}>
            <Icon name="code" /> Editor
          </button>
          <button role="tab" aria-selected={s === 'manager'} class={s === 'manager' ? 'on' : ''} onClick={() => (surface.value = 'manager')}>
            <Icon name="organization" /> Agent Manager
            {inboxCount ? <span class="count action">{inboxCount}</span> : null}
          </button>
        </div>
        <button class="icon-btn" title="Settings" aria-label="Settings" onClick={() => (settingsOpen.value = true)}>
          <Icon name="settings-gear" />
        </button>
      </div>
    </header>
  );
}

function ActivityBar(): JSX.Element {
  const select = (v: SideView): void => {
    if (sideView.value === v && sideVisible.value) sideVisible.value = false;
    else {
      sideView.value = v;
      sideVisible.value = true;
    }
  };
  return (
    <nav class="activity-bar" aria-label="Views">
      {ACTIVITIES.map(([id, icon, label]) => (
        <button key={id} class={`activity ${sideVisible.value && sideView.value === id ? 'active' : ''}`} title={label} aria-label={label} onClick={() => select(id)}>
          <Icon name={icon} />
        </button>
      ))}
      <button class={`activity ${agentPanelVisible.value ? 'active' : ''}`} title="Agent panel (Ctrl+Alt+B)" aria-label="Agent panel" onClick={() => (agentPanelVisible.value = !agentPanelVisible.value)}>
        <Icon name="hubot" />
      </button>
      <div class="grow" />
      <button class="activity" title="Agent Manager (Ctrl+Shift+M)" aria-label="Agent Manager" onClick={() => showManager(managerView.value)}>
        <Icon name="organization" />
      </button>
      <button class="activity" title="Settings" aria-label="Settings" onClick={() => (settingsOpen.value = true)}>
        <Icon name="settings-gear" />
      </button>
    </nav>
  );
}

function SideBar(): JSX.Element {
  const v = sideView.value;
  return (
    <aside class="sidebar" style={{ width: `${sideWidth.value}px` }}>
      {v === 'explorer' ? <ExplorerView /> : null}
      {v === 'search' ? <SearchView /> : null}
      {v === 'scm' ? <ScmView /> : null}
      {v === 'workflows' ? <WorkflowsSideView /> : null}
      {v === 'harness' ? <HarnessSideView /> : null}
    </aside>
  );
}

function EditorSurface(): JSX.Element {
  return (
    <div class="workbench">
      <ActivityBar />
      {sideVisible.value ? (
        <>
          <SideBar />
          <Sash dir="vertical" onDrag={(d) => (sideWidth.value = Math.max(170, Math.min(640, sideWidth.value + d)))} />
        </>
      ) : null}
      <div class="main-column">
        <EditorArea />
        {panelVisible.value ? (
          <>
            <Sash dir="horizontal" onDrag={(d) => (panelHeight.value = Math.max(90, Math.min(window.innerHeight - 180, panelHeight.value - d)))} />
            <div style={{ height: `${panelHeight.value}px` }} class="panel-wrap">
              <Panel />
            </div>
          </>
        ) : null}
      </div>
      {agentPanelVisible.value ? (
        <>
          <Sash dir="vertical" onDrag={(d) => (agentPanelWidth.value = Math.max(260, Math.min(620, agentPanelWidth.value - d)))} />
          <aside style={{ width: `${agentPanelWidth.value}px` }} class="agent-aside">
            <AgentPanel />
          </aside>
        </>
      ) : null}
    </div>
  );
}

function StatusBar(): JSX.Element {
  const st = status.value;
  const role = ROLE_INFO[selectedRole.value];
  return (
    <footer class={`statusbar ${connected.value ? '' : 'offline'}`}>
      {!connected.value ? (
        <span class="status-item bad">
          <Icon name="debug-disconnect" /> Reconnecting…
        </span>
      ) : null}
      {st && !st.binFound ? (
        <button class="status-item bad" onClick={() => showManager('health')} title="Install or configure the ohmyfave binary">
          <Icon name="error" /> ohmyfave not found
        </button>
      ) : null}
      {st && !st.initialized ? (
        <button class="status-item warn" onClick={() => showManager('start')} title="Initialize this folder for OhMyFAVE">
          <Icon name="warning" /> Initialize workspace
        </button>
      ) : null}
      <button class="status-item status-slash" onClick={() => (paletteOpen.value = 'commands')} title="Open / Commands & Skills palette (Ctrl+K)">
        <code>/</code> Commands &amp; Skills
      </button>
      <div class="grow" />
      <button class="status-item" onClick={() => showManager('agents')} title={`Selected role: ${role?.label}. New agent sessions, skills and workflows use this role.`}>
        <span class="role-dot small" style={{ background: role?.color }} aria-hidden="true" /> Role: {role?.label}
      </button>
      <button
        class="status-item"
        onClick={() =>
          panelVisible.value && panelTab.value === 'terminal'
            ? (panelVisible.value = false)
            : ((panelTab.value = 'terminal'), (panelVisible.value = true))
        }
        title="Toggle terminal (Ctrl+`)"
      >
        <Icon name="terminal" />
      </button>
    </footer>
  );
}

function useShortcuts(): void {
  useEffect(() => {
    const h = (e: KeyboardEvent): void => {
      const mod = e.ctrlKey || e.metaKey;
      const k = e.key.toLowerCase();
      if (mod && e.shiftKey && k === 'k') {
        e.preventDefault();
        paletteOpen.value = 'skills';
      } else if (mod && !e.shiftKey && k === 'k') {
        e.preventDefault();
        paletteOpen.value = 'all';
      } else if (mod && e.shiftKey && k === 'm') {
        e.preventDefault();
        toggleSurface();
      } else if (mod && e.shiftKey && k === 'p') {
        e.preventDefault();
        paletteOpen.value = 'commands';
      } else if (mod && !e.shiftKey && k === 'p') {
        e.preventDefault();
        paletteOpen.value = 'files';
      } else if (e.key === 'F1') {
        e.preventDefault();
        paletteOpen.value = 'commands';
      } else if (mod && e.shiftKey && k === 'e') {
        e.preventDefault();
        surface.value = 'editor';
        sideView.value = 'explorer';
        sideVisible.value = true;
      } else if (mod && e.shiftKey && k === 'f') {
        e.preventDefault();
        surface.value = 'editor';
        sideView.value = 'search';
        sideVisible.value = true;
        setTimeout(() => document.getElementById('search-input')?.focus(), 0);
      } else if (mod && e.shiftKey && k === 'g') {
        e.preventDefault();
        surface.value = 'editor';
        sideView.value = 'scm';
        sideVisible.value = true;
      } else if (mod && !e.shiftKey && !e.altKey && k === 'b') {
        e.preventDefault();
        sideVisible.value = !sideVisible.value;
      } else if (mod && e.altKey && k === 'b') {
        e.preventDefault();
        agentPanelVisible.value = !agentPanelVisible.value;
      } else if (mod && (e.key === '`' || e.code === 'Backquote')) {
        e.preventDefault();
        surface.value = 'editor';
        if (e.shiftKey) void newTerminal('shell');
        else if (panelVisible.value && panelTab.value === 'terminal') panelVisible.value = false;
        else {
          panelTab.value = 'terminal';
          panelVisible.value = true;
        }
      } else if (mod && k === 'j') {
        e.preventDefault();
        panelVisible.value = !panelVisible.value;
      } else if (mod && k === 's') {
        const t = tabs.value.find((x) => x.id === activeTab.value);
        if (t?.kind === 'file') {
          e.preventDefault();
          void saveFile(t.path);
        }
      } else if (mod && k === 'w' && surface.value === 'editor') {
        const t = tabs.value.find((x) => x.id === activeTab.value);
        if (t) {
          e.preventDefault();
          void requestCloseTab(t);
        }
      } else if (mod && e.key === ',') {
        e.preventDefault();
        settingsOpen.value = true;
      }
    };
    window.addEventListener('keydown', h);
    return () => window.removeEventListener('keydown', h);
  }, []);
}

export function App(): JSX.Element {
  useShortcuts();
  const st = status.value;
  return (
    <div class="app">
      <TitleBar />
      {st && !st.binFound ? (
        <div class="global-banner">
          <Icon name="error" /> The ohmyfave binary was not found ({st.binError}). Install it with <code>cargo install --path crates/harness-cli --locked</code> or start the GUI with <code>--ohmyfave-bin</code>.
        </div>
      ) : null}
      <div class="surface">{surface.value === 'editor' ? <EditorSurface /> : <AgentManager />}</div>
      <StatusBar />
      <Overlays />
    </div>
  );
}
