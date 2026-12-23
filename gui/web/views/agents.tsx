// Agent Manager > Agents: the eight roles as agents, plus live sessions.
// A live session is a real PTY running the guarded Pi launcher (or the
// TUI), shown inline like an Antigravity agent conversation.

import type { CSSProperties, JSX } from 'preact';
import { startRoleRun, type PlanSummary } from '../actions.ts';
import { QUICK_SLASH_COMMANDS } from '../commands.ts';
import { agentBackendLabel, roleColor, TerminalTools, terminalIcon, terminalLabel, TermTab, useTerminals } from '../panel.tsx';
import { socket, type TerminalInfo } from '../socket.ts';
import {
  activeTerminal,
  launcherCommand,
  notify,
  paletteOpen,
  ROLE_INFO,
  ROLES,
  selectedMapNode,
  selectedRole,
  showManager,
  status,
  surface,
  workflowsTab,
} from '../state.ts';
import { focusTerminal, TerminalView } from '../terminal.tsx';
import { Empty, Icon, StateBadge, timeAgo, useApi } from '../ui.tsx';
import { useStructure } from '../structure.ts';
import { ViewHeader } from './common.tsx';

async function launch(kind: 'agent' | 'tui', role?: string): Promise<void> {
  try {
    const t = await socket.createTerminal(kind, role ? { role, cols: 120, rows: 32 } : { cols: 120, rows: 32 });
    activeTerminal.value = t.id;
  } catch (e) {
    notify('error', 'Could not start the session', e instanceof Error ? e.message : String(e));
  }
}

function SessionView({ term, piReady }: { term: TerminalInfo; piReady: boolean | undefined }): JSX.Element {
  const role = term.role ? ROLE_INFO[term.role] : undefined;
  const sendSlash = (cmd: string): void => {
    socket.input(term.id, `${cmd}\r`);
    focusTerminal(term.id);
  };
  const chips = [...QUICK_SLASH_COMMANDS, '/map audit'];
  return (
    <div class="session" style={{ '--role': roleColor(term) } as CSSProperties}>
      <div class="session-head" title={term.command}>
        {role ? <span class="role-dot">{role.short}</span> : <Icon name={terminalIcon(term)} />}
        <div class="session-title">
          <strong>{terminalLabel(term)}</strong>
        </div>
        <span class="grow" />
        {term.exited ? <StateBadge state={term.exitCode === 0 ? 'exited' : 'failed'} kind="session" label={`Exited ${term.exitCode}`} /> : null}
        <TerminalTools t={term} />
        <span class="session-sep" />
        <button class="btn small" onClick={() => (surface.value = 'editor')} title="Continue in the Editor terminal panel">
          <Icon name="code" /> Editor
        </button>
        <button class={`btn small ${term.exited ? '' : 'danger'}`} onClick={() => socket.kill(term.id)}>
          <Icon name={term.exited ? 'close' : 'debug-stop'} /> {term.exited ? 'Close' : 'Stop'}
        </button>
      </div>
      {term.kind === 'agent' && piReady === false && !(status.value?.settings.agentBackend !== 'pi' && Boolean(status.value?.nativeAgentFound)) ? (
        <div class="editor-banner warn">
          <Icon name="warning" />
          <span>
            Pi is not installed. Switch Agent Backend to Native Rust Agent in Settings, or run <code>{status.value?.platform === 'win32' ? '.\\scripts\\setup-pi.ps1' : './scripts/setup-pi.sh'}</code>.
          </span>
        </div>
      ) : null}
      <div class="session-body">
        <TerminalView id={term.id} visible />
      </div>
      <div class="session-quickbar">
        {chips.map((cmd) => (
          <button
            key={cmd}
            class={`cmd-chip ${cmd === '/login' ? 'accent' : ''}`}
            disabled={term.exited}
            onClick={() => sendSlash(cmd)}
            title={`Send ${cmd} to this agent session`}
          >
            {cmd}
          </button>
        ))}
        <button class="cmd-chip accent2" onClick={() => (paletteOpen.value = 'skills')} title="Browse & run skills (Ctrl+Shift+K)">
          <Icon name="sparkle" /> Skills ▾
        </button>
      </div>
    </div>
  );
}

function plural(n: number, word: string): string {
  return n === 1 ? word : `${word}s`;
}

export function AgentsView(): JSX.Element {
  const structure = useStructure();
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const { data: doctor } = useApi<{ pi?: { matches_pinned?: boolean } }>('/api/harness/doctor');
  const sessions = useTerminals().filter((t) => t.kind !== 'shell');
  const current = sessions.find((s) => s.id === activeTerminal.value) ?? sessions.at(-1);
  const totalSkills = structure.skills?.length ?? 0;

  return (
    <div class="view">
      <ViewHeader icon="hubot" title="Agents" subtitle="Eight role-scoped agents. The badge on each card says what it is doing now; the numbers are what its role profile allows.">
        <button class="btn" onClick={() => showManager('map')}>
          <Icon name="globe" /> Agent Map
        </button>
        <button class="btn" onClick={() => void launch('tui')}>
          <Icon name="dashboard" /> Open TUI launcher
        </button>
      </ViewHeader>
      <div class="agents-layout">
        <div class="roster">
          {ROLES.map((r) => {
            const info = ROLE_INFO[r]!;
            const st = structure.stats[r]!;
            const profile = st.profile;
            const last = st.lastRun;
            return (
              <div
                key={r}
                class={`agent-card ${selectedRole.value === r ? 'on' : ''}`}
                style={{ '--role': info.color } as CSSProperties}
                onClick={() => (selectedRole.value = r)}
                role="button"
                tabIndex={0}
                aria-pressed={selectedRole.value === r}
                aria-label={`${info.label}: ${st.activity.label}`}
                onKeyDown={(e) => {
                  if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                    e.preventDefault();
                    selectedRole.value = r;
                  }
                }}
              >
                <div class="agent-card-head">
                  <span class="role-dot">{info.short}</span>
                  <strong class="ellipsis">{info.label}</strong>
                  <span class="grow" />
                  <span class={`badge tone-${st.activity.tone}`} title={st.activity.hint}>
                    <Icon name={st.activity.icon} class={st.activity.spin ? 'codicon-modifier-spin' : ''} />
                    {st.activity.label}
                  </span>
                </div>
                <div class="muted small agent-summary">{info.summary}</div>
                <div class="agent-stats">
                  <div class="stat" title={`${info.label} can load ${st.skills} of ${totalSkills} skills`}>
                    <span class="stat-value">{structure.skills ? st.skills : '–'}</span>
                    <span class="stat-label">{plural(st.skills, 'skill')}</span>
                  </div>
                  <div class="stat" title="Tools this role's profile allows">
                    <span class="stat-value">{profile?.allowed_tools.length ?? '–'}</span>
                    <span class="stat-label">{plural(profile?.allowed_tools.length ?? 0, 'tool')}</span>
                  </div>
                  <div class="stat" title="Workflows this role is eligible to run">
                    <span class="stat-value">{structure.workflows ? st.workflows : '–'}</span>
                    <span class="stat-label">{plural(st.workflows, 'workflow')}</span>
                  </div>
                  <div class="stat" title="Workflow runs recorded for this role">
                    <span class="stat-value">{structure.runs ? st.totalRuns : '–'}</span>
                    <span class="stat-label">{plural(st.totalRuns, 'run')}</span>
                  </div>
                </div>
                <div class="agent-last">
                  {last ? (
                    <>
                      <span class="muted">Last run</span>
                      <code>/{last.resolved_command}</code>
                      <StateBadge state={last.state} kind="workflow" />
                      <span class="muted small">{timeAgo(last.created_at)}</span>
                    </>
                  ) : (
                    <span class="muted small">No workflow runs yet</span>
                  )}
                  {profile?.can_spawn_specialists ? (
                    <span class="tag" title="Can delegate to specialists, never with more permissions than it has">
                      <Icon name="type-hierarchy-sub" /> Delegates
                    </span>
                  ) : null}
                  {profile && profile.allowed_write_globs.length === 0 ? (
                    <span class="tag" title="No write scope: this role cannot change files">
                      <Icon name="eye" /> Read only
                    </span>
                  ) : null}
                </div>
                <div class="agent-actions" onClick={(e) => e.stopPropagation()}>
                  <button class="btn small primary" onClick={() => void launch('agent', r)}>
                    <Icon name="hubot" /> Launch
                  </button>
                  <button
                    class="btn small"
                    onClick={() => {
                      selectedRole.value = r;
                      launcherCommand.value = structure.workflows?.find((w) => w.eligible_roles.includes(r))?.command ?? null;
                      workflowsTab.value = 'catalog';
                      showManager('workflows');
                    }}
                  >
                    <Icon name="play" /> Workflow
                  </button>
                  <button class="btn small" onClick={() => void startRoleRun(plans ?? [], r)} title="Start a deterministic offline role run against a plan">
                    <Icon name="history" /> Offline run
                  </button>
                  <button
                    class="icon-btn"
                    title={`${info.label} permissions and tools`}
                    aria-label={`${info.label} permissions and tools`}
                    onClick={() => {
                      selectedRole.value = r;
                      showManager('context');
                    }}
                  >
                    <Icon name="shield" />
                  </button>
                  <button
                    class="icon-btn"
                    title={`Show ${info.label} in the Agent Map`}
                    aria-label={`Show ${info.label} in the Agent Map`}
                    onClick={() => {
                      selectedMapNode.value = `role:${r}`;
                      showManager('map');
                    }}
                  >
                    <Icon name="globe" />
                  </button>
                </div>
              </div>
            );
          })}
        </div>
        <div class="sessions">
          <div class="side-section-title">
            Live sessions <span class="count">{sessions.length}</span>
          </div>
          {sessions.length ? (
            <div class="session-tabs" role="tablist" aria-label="Live sessions">
              {sessions.map((s) => (
                <TermTab key={s.id} t={s} pill active={current?.id === s.id} onSelect={() => (activeTerminal.value = s.id)} />
              ))}
            </div>
          ) : null}
          {current ? (
            <SessionView key={current.id} term={current} piReady={doctor?.pi?.matches_pinned} />
          ) : (
            <Empty icon="hubot" title="No live agent sessions">
              <span>Launch an agent to open a {agentBackendLabel()} session scoped to that role.</span>
              <button class="btn primary" onClick={() => void launch('agent', selectedRole.value)}>
                <Icon name="hubot" /> Launch {ROLE_INFO[selectedRole.value]?.label}
              </button>
            </Empty>
          )}
        </div>
      </div>
    </div>
  );
}
