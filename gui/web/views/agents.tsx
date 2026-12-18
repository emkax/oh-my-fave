// Agent Manager > Agents: the eight roles as agents, plus live sessions.
// A live session is a real PTY running the guarded Pi launcher (or the
// TUI), shown inline like an Antigravity agent conversation.

import type { CSSProperties, JSX } from 'preact';
import { startRoleRun, type PlanSummary } from '../actions.ts';
import type { WorkflowDef, WorkflowRun } from '../agent.tsx';
import { roleColor, TerminalTools, terminalIcon, terminalLabel, TermTab, useTerminals } from '../panel.tsx';
import { socket, type TerminalInfo } from '../socket.ts';
import {
  activeTerminal,
  launcherCommand,
  notify,
  ROLE_INFO,
  ROLES,
  selectedRole,
  showManager,
  status,
  surface,
  workflowsTab,
} from '../state.ts';
import { TerminalView, terminalMeta } from '../terminal.tsx';
import { Empty, Icon, StateBadge, timeAgo, useApi } from '../ui.tsx';
import { ViewHeader } from './common.tsx';

interface RoleProfile {
  role: string;
  allowed_capabilities: string[];
  allowed_tools: string[];
  allowed_write_globs: string[];
  requires_approval: string[];
  can_spawn_specialists: boolean;
}

interface RunRow {
  id: string;
  role: string;
  status: string;
  createdAt: string;
}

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
  const meta = terminalMeta.value[term.id];
  return (
    <div class="session" style={{ '--role': roleColor(term) } as CSSProperties}>
      <div class="session-head">
        {role ? <span class="role-dot">{role.short}</span> : <Icon name={terminalIcon(term)} />}
        <div class="session-title">
          <strong>{terminalLabel(term)}</strong>
          <code class="muted small ellipsis" title={term.command}>
            {meta?.title ?? term.command}
          </code>
        </div>
        <span class="grow" />
        {term.exited ? <StateBadge state={term.exitCode === 0 ? 'completed' : 'failed'} label={`Exited ${term.exitCode}`} /> : <StateBadge state="running" label="Live" />}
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
            Pi 0.85.1 is not installed, so the Pi backend cannot start an interactive agent. Run <code>{status.value?.platform === 'win32' ? '.\\scripts\\setup-pi.ps1' : './scripts/setup-pi.sh'}</code>, or switch Agent Backend to Native Rust Agent in Settings. Press <kbd>o</kbd> in the launcher to preview the guarded session offline.
          </span>
        </div>
      ) : null}
      <div class="session-body">
        <TerminalView id={term.id} visible />
      </div>
      <div class="session-foot">
        <span>
          <kbd>Enter</kbd>{' '}
          {status.value?.settings.agentBackend !== 'pi' && status.value?.nativeAgentFound
            ? 'send prompt'
            : 'open guarded Pi'}
        </span>
        <span>
          <kbd>/quit</kbd> back to the launcher
        </span>
        <span>
          <kbd>Ctrl+Shift+C</kbd> copy
        </span>
        <span class="grow" />
        <span
          class="muted ellipsis"
          title={
            status.value?.settings.agentBackend !== 'pi' && status.value?.nativeAgentFound
              ? 'Native Rust agent (ohmyfave-agent) enforces role globs and command policies locally.'
              : 'Pi runs with --no-builtin-tools --no-extensions --no-skills --offline behind a per-session gateway.'
          }
        >
          <Icon name="shield" />{' '}
          {status.value?.settings.agentBackend !== 'pi' && status.value?.nativeAgentFound
            ? 'Native Rust agent (ohmyfave-agent) enforces role globs and command policies locally'
            : 'Pi runs with --no-builtin-tools --no-extensions --no-skills --offline behind a per-session gateway'}
        </span>
      </div>
    </div>
  );
}

export function AgentsView(): JSX.Element {
  const { data: roles } = useApi<RoleProfile[]>('/api/roles');
  const { data: wfRuns } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const { data: runs } = useApi<RunRow[]>('/api/runs');
  const { data: catalog } = useApi<{ workflows: WorkflowDef[] }>('/api/workflows');
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const { data: doctor } = useApi<{ pi?: { matches_pinned?: boolean } }>('/api/harness/doctor');
  const sessions = useTerminals().filter((t) => t.kind !== 'shell');
  const current = sessions.find((s) => s.id === activeTerminal.value) ?? sessions.at(-1);
  const pi = status.value?.version?.pinned_pi_version ?? '0.85.1';

  return (
    <div class="view">
      <ViewHeader icon="hubot" title="Agents" subtitle={`Eight role-scoped agents. Each runs the pinned Pi ${pi} through the Rust policy engine; God Mode coordinates specialists but cannot widen its own permissions.`}>
        <button class="btn" onClick={() => void launch('tui')}>
          <Icon name="dashboard" /> Open TUI launcher
        </button>
      </ViewHeader>
      <div class="agents-layout">
        <div class="roster">
          {ROLES.map((r) => {
            const info = ROLE_INFO[r]!;
            const profile = roles?.find((p) => p.role === r);
            const mine = (wfRuns ?? []).filter((w) => w.effective_role === r);
            const roleRuns = (runs ?? []).filter((x) => x.role === r);
            const eligible = (catalog?.workflows ?? []).filter((w) => w.eligible_roles.includes(r));
            const waiting = mine.filter((w) => w.state === 'waiting_approval' || w.state === 'waiting_input').length;
            const live = sessions.filter((s) => s.role === r && !s.exited).length;
            const last = mine[0];
            return (
              <div key={r} class={`agent-card ${selectedRole.value === r ? 'on' : ''}`} style={{ '--role': info.color } as CSSProperties} onClick={() => (selectedRole.value = r)}>
                <div class="row gap">
                  <span class="role-dot">{info.short}</span>
                  <strong>{info.label}</strong>
                  <span class="grow" />
                  {live ? <span class="tag tone-run">{live} live</span> : null}
                  {waiting ? <span class="tag tone-wait">{waiting} waiting</span> : null}
                </div>
                <div class="muted small agent-summary">{info.summary}</div>
                <div class="agent-stats">
                  <span title="Allowed tools">
                    <Icon name="tools" /> {profile?.allowed_tools.length ?? '–'}
                  </span>
                  <span title="Allowed capabilities">
                    <Icon name="key" /> {profile?.allowed_capabilities.length ?? '–'}
                  </span>
                  <span title="Eligible workflows">
                    <Icon name="symbol-event" /> {eligible.length}
                  </span>
                  <span title="Runs">
                    <Icon name="history" /> {mine.length + roleRuns.length}
                  </span>
                  {profile?.can_spawn_specialists ? (
                    <span title="Can delegate to specialists">
                      <Icon name="type-hierarchy-sub" />
                    </span>
                  ) : null}
                </div>
                {last ? (
                  <div class="row gap small">
                    <code>/{last.resolved_command}</code>
                    <StateBadge state={last.state} />
                    <span class="muted">{timeAgo(last.created_at)}</span>
                  </div>
                ) : (
                  <div class="muted small">No workflow runs yet</div>
                )}
                <div class="row gap wrap" onClick={(e) => e.stopPropagation()}>
                  <button class="btn small primary" onClick={() => void launch('agent', r)}>
                    <Icon name="hubot" /> Launch
                  </button>
                  <button
                    class="btn small"
                    onClick={() => {
                      selectedRole.value = r;
                      launcherCommand.value = eligible[0]?.command ?? null;
                      workflowsTab.value = 'catalog';
                      showManager('workflows');
                    }}
                  >
                    <Icon name="play" /> Workflow
                  </button>
                  <button class="btn small" onClick={() => void startRoleRun(plans ?? [], r)}>
                    <Icon name="history" /> Offline run
                  </button>
                  <button
                    class="btn small"
                    onClick={() => {
                      selectedRole.value = r;
                      showManager('context');
                    }}
                  >
                    <Icon name="shield" />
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
              <span>Launch an agent to open the guarded OhMyFAVE launcher for that role. It presses Enter for you to start interactive Pi.</span>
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
