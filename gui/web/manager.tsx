// Agent Manager ("mission control") surface: navigation, the Inbox and
// routing to the other manager views. Also exports the Editor side bar
// views for workflows and harness shortcuts.

import type { CSSProperties, JSX } from 'preact';
import { useState } from 'preact/hooks';
import { approvePlan, approveWorkflowRun, cancelWorkflowRun, generatePlan, initWorkspace, provideWorkflowInput, resumeWorkflowRun, type PlanSummary } from './actions.ts';
import type { WorkflowRun } from './agent.tsx';
import { q } from './api.ts';
import {
  relativeSkillPath,
  runSkill,
  sendAgentCommand,
  SIDEBAR_SLASH_COMMANDS,
  SLASH_COMMANDS,
  type SkillSummary,
} from './commands.ts';
import { agentBackendLabel, newTerminal } from './panel.tsx';
import {
  managerView,
  openFile,
  paletteOpen,
  ROLE_INFO,
  ROLES,
  selectedPlan,
  selectedRole,
  selectedRun,
  selectedWorkflowRun,
  showManager,
  status,
  surface,
  workflowsTab,
  workspaceName,
  type ManagerView,
} from './state.ts';
import { Empty, ErrorBox, Icon, Loading, RoleChip, StateBadge, timeAgo, useApi } from './ui.tsx';
import { AgentsView } from './views/agents.tsx';
import { MapView } from './views/map.tsx';
import { SkillsView } from './views/skills.tsx';
import { ViewHeader } from './views/common.tsx';
import { ApprovalsView, ContextView, HealthView, RunsView } from './views/harness.tsx';
import { GithubView, PlansView, TemplatesView } from './views/plans.tsx';
import { StartView } from './views/start.tsx';
import { WorkflowsSide, WorkflowsView } from './views/workflows.tsx';

interface InboxItem {
  id: string;
  kind: 'workflow-approval' | 'workflow-input' | 'workflow-attention' | 'workflow-paused' | 'plan-approval' | 'run-active' | 'run-attention';
  severity: 'action' | 'warning' | 'info';
  title: string;
  detail: string;
  at: string;
  ref: { runId?: string; command?: string; role?: string; planId?: string | null; revision?: number; digest?: string; status?: string };
}

const KIND_ICON: Record<InboxItem['kind'], string> = {
  'workflow-approval': 'shield',
  'workflow-input': 'edit',
  'workflow-attention': 'warning',
  'workflow-paused': 'debug-pause',
  'plan-approval': 'list-tree',
  'run-active': 'sync',
  'run-attention': 'warning',
};

function openWorkflowRun(runId: string): void {
  selectedWorkflowRun.value = runId;
  workflowsTab.value = 'runs';
  showManager('workflows');
}

function InboxRow({ item, runs, plans }: { item: InboxItem; runs: WorkflowRun[]; plans: PlanSummary[] }): JSX.Element {
  const run = item.ref.runId ? runs.find((r) => r.run_id === item.ref.runId) : undefined;
  const state = item.ref.status ?? run?.state;
  return (
    <div class={`inbox-item sev-${item.severity}`}>
      <Icon name={KIND_ICON[item.kind]} class="inbox-icon" />
      <div class="grow">
        <div class="row gap wrap">
          <strong>{item.title}</strong>
          {item.ref.role ? <RoleChip role={item.ref.role} /> : null}
          {state ? <StateBadge state={state} kind={item.kind.startsWith('run-') ? 'run' : 'workflow'} /> : null}
          <span class="muted small">{timeAgo(item.at)}</span>
        </div>
        {item.detail ? <div class="muted small">{item.detail}</div> : null}
      </div>
      <div class="row gap">
        {item.kind === 'workflow-approval' && run ? (
          <button class="btn primary" onClick={() => void approveWorkflowRun(run)}>
            <Icon name="check" /> Approve
          </button>
        ) : null}
        {item.kind === 'workflow-input' && run ? (
          <button class="btn primary" onClick={() => void provideWorkflowInput(run)}>
            <Icon name="edit" /> Provide input
          </button>
        ) : null}
        {(item.kind === 'workflow-paused' || item.kind === 'workflow-attention') && run ? (
          <button class="btn" onClick={() => void resumeWorkflowRun(run)}>
            <Icon name="debug-continue" /> Resume
          </button>
        ) : null}
        {item.kind === 'plan-approval' && item.ref.planId && item.ref.digest ? (
          <>
            <button class="btn" onClick={() => ((selectedPlan.value = { planId: item.ref.planId!, revision: item.ref.revision ?? 1 }), showManager('plans'))}>
              <Icon name="eye" /> Review
            </button>
            <button
              class="btn primary"
              onClick={() =>
                void approvePlan({
                  planId: item.ref.planId!,
                  revision: item.ref.revision ?? 1,
                  digest: item.ref.digest!,
                  ticketCount: plans.find((p) => p.planId === item.ref.planId)?.ticketCount,
                })
              }
            >
              <Icon name="check" /> Approve
            </button>
          </>
        ) : null}
        {item.ref.runId && item.kind.startsWith('workflow') ? (
          <>
            <button class="btn" onClick={() => openWorkflowRun(item.ref.runId!)}>
              <Icon name="inspect" /> Open
            </button>
            {run && (item.kind === 'workflow-approval' || item.kind === 'workflow-input') ? (
              <button class="icon-btn" title="Cancel run" aria-label="Cancel run" onClick={() => void cancelWorkflowRun(run)}>
                <Icon name="close" />
              </button>
            ) : null}
          </>
        ) : null}
        {item.kind.startsWith('run-') && item.ref.runId ? (
          <button class="btn" onClick={() => ((selectedRun.value = item.ref.runId!), showManager('runs'))}>
            <Icon name="inspect" /> Open
          </button>
        ) : null}
      </div>
    </div>
  );
}

function InboxView(): JSX.Element {
  const { data, error, loading, reload } = useApi<InboxItem[]>('/api/inbox');
  const { data: runs } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const st = status.value;
  const items = data ?? [];
  const groups: Array<[string, string, InboxItem[]]> = [
    ['action', 'Needs your decision', items.filter((i) => i.severity === 'action')],
    ['warning', 'Blocked or failed', items.filter((i) => i.severity === 'warning')],
    ['info', 'In progress', items.filter((i) => i.severity === 'info')],
  ];
  return (
    <div class="view">
      <ViewHeader icon="inbox" title="Inbox" subtitle="Everything waiting on you across workflows, plans and runs. Agents never approve their own work; these decisions are yours.">
        <button class="btn" onClick={reload}>
          <Icon name="refresh" /> Refresh
        </button>
      </ViewHeader>
      <div class="scroll-pad">
        {st && !st.initialized ? (
          <div class="card onboarding">
            <div class="row gap">
              <Icon name="rocket" class="big-icon" />
              <div class="grow">
                <strong>Set up {workspaceName.value} for OhMyFAVE</strong>
                <div class="muted small">Initialize the folder to create the to-create/ intake and the durable store. Read-only workflows like /onboard and /review also work without a plan.</div>
              </div>
              <button class="btn primary" onClick={() => void initWorkspace()}>
                Initialize workspace
              </button>
              <button class="btn" onClick={() => showManager('start')}>
                Guide
              </button>
            </div>
          </div>
        ) : null}
        <div class="quick-actions">
          <button class="quick" onClick={() => ((workflowsTab.value = 'catalog'), showManager('workflows'))}>
            <Icon name="symbol-event" />
            <strong>Run a workflow</strong>
            <span class="muted small">/onboard, /plan, /review, /debug and 11 more</span>
          </button>
          <button class="quick" disabled={!st?.initialized} onClick={() => void generatePlan()}>
            <Icon name="list-tree" />
            <strong>Plan from to-create/</strong>
            <span class="muted small">Requirements, acceptance criteria and a ticket DAG</span>
          </button>
          <button class="quick" onClick={() => void newTerminal('agent', selectedRole.value).then(() => (surface.value = 'editor'))}>
            <Icon name="hubot" />
            <strong>Launch {ROLE_INFO[selectedRole.value]?.label}</strong>
            <span class="muted small">Interactive {agentBackendLabel()}</span>
          </button>
        </div>
        {error ? <ErrorBox error={error} onRetry={reload} /> : null}
        {loading && !data ? <Loading /> : null}
        {data && items.length === 0 ? (
          <Empty icon="pass" title="All clear">
            Nothing is waiting on you. Start a workflow or launch an agent.
          </Empty>
        ) : null}
        {groups.map(([id, label, list]) =>
          list.length ? (
            <div key={id}>
              <div class="section-title">
                {label} <span class="count">{list.length}</span>
              </div>
              {list.map((i) => (
                <InboxRow key={i.id} item={i} runs={runs ?? []} plans={plans ?? []} />
              ))}
            </div>
          ) : null,
        )}
      </div>
    </div>
  );
}

const NAV: Array<{ section: string; items: Array<[ManagerView, string, string]> }> = [
  {
    section: 'Mission control',
    items: [
      ['inbox', 'Inbox', 'inbox'],
      ['agents', 'Agents', 'hubot'],
      ['map', 'Agent Map', 'globe'],
      ['workflows', 'Workflows', 'symbol-event'],
      ['runs', 'Runs', 'history'],
    ],
  },
  {
    section: 'Planning',
    items: [
      ['plans', 'Plans', 'list-tree'],
      ['templates', 'Templates', 'library'],
      ['approvals', 'Approvals', 'shield'],
      ['github', 'GitHub', 'github'],
    ],
  },
  {
    section: 'Harness',
    items: [
      ['skills', 'Skills', 'sparkle'],
      ['context', 'Permissions & Tools', 'shield'],
      ['health', 'Health', 'pulse'],
      ['start', 'Getting started', 'rocket'],
    ],
  },
];

function ManagerNav(): JSX.Element {
  const { data: inbox } = useApi<InboxItem[]>('/api/inbox');
  const { data: runs } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const counts: Partial<Record<ManagerView, number>> = {
    inbox: (inbox ?? []).filter((i) => i.severity === 'action').length,
    workflows: (runs ?? []).filter((r) => ['queued', 'running', 'verifying', 'waiting_approval', 'waiting_input', 'paused'].includes(r.state)).length,
    plans: (plans ?? []).filter((p) => p.status === 'draft').length,
  };
  const st = status.value;
  return (
    <nav class="mgr-nav" aria-label="Agent Manager">
      <div class="mgr-workspace" title={st?.workspace}>
        <Icon name="root-folder" />
        <div class="grow">
          <div class="ellipsis">
            <strong>{workspaceName.value}</strong>
          </div>
          {!st?.initialized ? <div class="muted small">not initialized</div> : null}
        </div>
      </div>
      {NAV.map((g) => (
        <div key={g.section}>
          <div class="mgr-section">{g.section}</div>
          {g.items.map(([id, label, icon]) => (
            <button key={id} class={`mgr-item ${managerView.value === id ? 'on' : ''}`} onClick={() => (managerView.value = id)}>
              <Icon name={icon} />
              <span class="grow">{label}</span>
              {counts[id] ? <span class={`count ${id === 'inbox' ? 'action' : ''}`}>{counts[id]}</span> : null}
            </button>
          ))}
        </div>
      ))}
      <div class="grow" />
      <div class="mgr-roles">
        {ROLES.map((r) => (
          <button
            key={r}
            class={`role-dot ${selectedRole.value === r ? 'on' : ''}`}
            style={{ '--role': ROLE_INFO[r]?.color } as CSSProperties}
            title={`${ROLE_INFO[r]?.label}: ${ROLE_INFO[r]?.summary}`}
            onClick={() => (selectedRole.value = r)}
          >
            {ROLE_INFO[r]?.short}
          </button>
        ))}
      </div>
      <button class="mgr-item" onClick={() => (surface.value = 'editor')}>
        <Icon name="code" />
        <span class="grow">Open Editor</span>
        <kbd>Ctrl+Shift+M</kbd>
      </button>
    </nav>
  );
}

export function AgentManager(): JSX.Element {
  const v = managerView.value;
  return (
    <div class="manager">
      <ManagerNav />
      <main class="mgr-content">
        {v === 'inbox' ? <InboxView /> : null}
        {v === 'agents' ? <AgentsView /> : null}
        {v === 'map' ? <MapView /> : null}
        {v === 'skills' ? <SkillsView /> : null}
        {v === 'workflows' ? <WorkflowsView /> : null}
        {v === 'runs' ? <RunsView /> : null}
        {v === 'plans' ? <PlansView /> : null}
        {v === 'templates' ? <TemplatesView /> : null}
        {v === 'approvals' ? <ApprovalsView /> : null}
        {v === 'github' ? <GithubView /> : null}
        {v === 'context' ? <ContextView /> : null}
        {v === 'health' ? <HealthView /> : null}
        {v === 'start' ? <StartView /> : null}
      </main>
    </div>
  );
}

export function WorkflowsSideView(): JSX.Element {
  return <WorkflowsSide />;
}

export function HarnessSideView(): JSX.Element {
  const role = selectedRole.value;
  const info = ROLE_INFO[role];
  const [query, setQuery] = useState('');
  const [allRoles, setAllRoles] = useState(false);
  const { data: skills } = useApi<SkillSummary[]>(allRoles ? '/api/skills' : `/api/skills${q({ role })}`, [role, allRoles]);
  const ws = status.value?.workspace ?? '';
  const needle = query.trim().toLowerCase();

  const slashItems = SIDEBAR_SLASH_COMMANDS.map((cmd) => SLASH_COMMANDS.find((c) => c.command === cmd)!).filter(
    (c) => c && (!needle || c.command.toLowerCase().includes(needle) || c.summary.toLowerCase().includes(needle)),
  );
  const skillItems = (skills ?? []).filter(
    (s) => !needle || s.name.toLowerCase().includes(needle) || s.description.toLowerCase().includes(needle),
  );

  return (
    <div class="side-view">
      <div class="side-header">
        <span>Skills &amp; / Triggers</span>
        <div class="side-actions">
          <button class="icon-btn" title="Open Command & Skill Palette (Ctrl+Shift+K)" aria-label="Open Skill Palette" onClick={() => (paletteOpen.value = 'skills')}>
            <Icon name="search" />
          </button>
        </div>
      </div>
      <div class="pad" style={{ borderBottom: '1px solid var(--line)' }}>
        <div class="row gap-sm wrap" style={{ marginBottom: '8px' }}>
          {ROLES.map((r) => (
            <button
              key={r}
              class={`role-dot ${role === r ? 'on' : ''}`}
              style={{ '--role': ROLE_INFO[r]?.color, border: role === r ? `1px solid ${ROLE_INFO[r]?.color}` : '1px solid transparent', cursor: 'pointer' } as CSSProperties}
              title={ROLE_INFO[r]?.label}
              onClick={() => (selectedRole.value = r)}
            >
              {ROLE_INFO[r]?.short}
            </button>
          ))}
        </div>
        <input
          style={{ width: '100%' }}
          value={query}
          placeholder="Search /commands or skills…"
          onInput={(e) => setQuery(e.currentTarget.value)}
          aria-label="Search commands or skills"
        />
      </div>
      <div class="side-scroll pad-x">
        <div class="side-section-title">
          Slash Triggers
          <button class="link" onClick={() => (paletteOpen.value = 'commands')}>
            All
          </button>
        </div>
        {slashItems.map((c) => (
          <div
            key={c.command}
            class="side-slash-row"
            title={c.summary}
            onClick={() => void sendAgentCommand(c.command, { role, execute: c.execute })}
          >
            <Icon name={c.icon} />
            <code>{c.label}</code>
            <span class="muted small ellipsis">{c.summary}</span>
          </div>
        ))}

        <div class="side-section-title">
          Skills ({skillItems.length})
          <button class="link" onClick={() => setAllRoles((v) => !v)}>
            {allRoles ? `${info?.short ?? role} only` : 'Show all'}
          </button>
        </div>
        <div class="skill-list">
          {skillItems.map((s) => {
            const rel = relativeSkillPath(s.skill_dir, ws);
            return (
              <div
                key={s.name}
                class="skill-row"
                title={`Run /skill:${s.name}`}
                onClick={() => void runSkill(s, role)}
              >
                <div class="skill-row-main">
                  <span class="skill-row-name">/skill:{s.name}</span>
                  <span class="skill-row-desc">{s.description}</span>
                </div>
                <span class="token-pill">~{s.estimated_tokens}t</span>
                {rel ? (
                  <button
                    class="icon-btn"
                    title={`Open ${rel}/SKILL.md`}
                    aria-label={`Open ${s.name} SKILL.md`}
                    onClick={(e) => {
                      e.stopPropagation();
                      openFile(`${rel}/SKILL.md`);
                    }}
                  >
                    <Icon name="book" />
                  </button>
                ) : null}
              </div>
            );
          })}
          {skills && skillItems.length === 0 ? <div class="muted small pad">No skills match.</div> : null}
        </div>
      </div>
      <div class="side-footer-links">
        <button class="link" onClick={() => showManager('context')}>
          <Icon name="shield" /> Roles &amp; MCP
        </button>
        <button class="link" onClick={() => showManager('health')}>
          <Icon name="pulse" /> Health
        </button>
        <button class="link" onClick={() => showManager('context')}>
          <Icon name="new-file" /> New Skill
        </button>
      </div>
    </div>
  );
}
