// Agent Manager > Workflows: runs with an inspector, and the catalog.

import type { JSX } from 'preact';
import { useState } from 'preact/hooks';
import { approveWorkflowRun, cancelWorkflowRun, provideWorkflowInput, resumeWorkflowRun } from '../actions.ts';
import { MutationTag, RolePicker, WorkflowLauncher, type WorkflowDef, type WorkflowRun } from '../agent.tsx';
import { Dag } from '../dag.tsx';
import {
  launcherCommand,
  openArtifact,
  ROLE_INFO,
  selectedPlan,
  selectedRole,
  selectedWorkflowRun,
  showManager,
  workflowsTab,
} from '../state.ts';
import { CliLine, Empty, ErrorBox, humanize, Icon, Loading, RoleChip, StateBadge, timeAgo, useApi } from '../ui.tsx';
import { stateTone, statusInfo, UNFINISHED_STATES } from '../status.ts';
import { ViewHeader } from './common.tsx';

const ACTIVE = UNFINISHED_STATES;
const FILTERS: Array<[string, string, (r: WorkflowRun) => boolean]> = [
  ['all', 'All', () => true],
  ['attention', 'Needs you', (r) => r.state === 'waiting_approval' || r.state === 'waiting_input'],
  ['active', 'Active', (r) => ACTIVE.has(r.state)],
  ['problems', 'Blocked or failed', (r) => ['blocked', 'failed', 'interrupted'].includes(r.state)],
  ['done', 'Finished', (r) => r.state === 'succeeded' || r.state === 'cancelled'],
];

interface RunEvent {
  sequence: number;
  timestamp: string;
  event_type: string;
  state: string;
  stage_id: string | null;
  message: string;
}

const STAGE_ICON: Record<string, string> = { deterministic: 'gear', specialist: 'hubot', approval: 'shield', subworkflow: 'symbol-event', verification: 'beaker' };

export function RunActions({ run, compact }: { run: WorkflowRun; compact?: boolean }): JSX.Element {
  const cls = compact ? 'btn small' : 'btn';
  return (
    <div class="row gap wrap">
      {run.state === 'waiting_approval' ? (
        <button class={`${cls} primary`} onClick={() => void approveWorkflowRun(run)}>
          <Icon name="check" /> Approve
        </button>
      ) : null}
      {run.state === 'waiting_input' ? (
        <button class={`${cls} primary`} onClick={() => void provideWorkflowInput(run)}>
          <Icon name="edit" /> Provide input
        </button>
      ) : null}
      {['paused', 'interrupted', 'blocked', 'failed'].includes(run.state) ? (
        <button class={cls} onClick={() => void resumeWorkflowRun(run)}>
          <Icon name="debug-continue" /> Resume
        </button>
      ) : null}
      {ACTIVE.has(run.state) || run.state === 'blocked' || run.state === 'interrupted' ? (
        <button class={cls} onClick={() => void cancelWorkflowRun(run)}>
          <Icon name="debug-stop" /> Cancel
        </button>
      ) : null}
    </div>
  );
}

function RunInspector({ runId }: { runId: string }): JSX.Element {
  const { data, error, loading } = useApi<{ run: WorkflowRun; events: RunEvent[] }>(`/api/workflow-runs/${encodeURIComponent(runId)}`);
  if (error) return <ErrorBox error={error} />;
  if (!data) return loading ? <Loading /> : <Empty icon="symbol-event" title="Run not found" />;
  const { run, events } = data;
  const role = run.effective_role;
  return (
    <div class="inspector">
      <div class="inspector-head">
        <div class="row gap wrap">
          <code class="big">/{run.resolved_command}</code>
          {run.wf_id ? <span class="tag">{run.wf_id}</span> : null}
          <StateBadge state={run.state} kind="workflow" />
          {run.verdict && run.verdict !== 'pending' ? <StateBadge state={run.verdict} kind="verdict" label={`Verdict: ${statusInfo(run.verdict, 'verdict').label}`} /> : null}
        </div>
        <div class="row gap wrap muted small">
          <RoleChip role={role} />
          <span>{run.run_id}</span>
          <span>started {timeAgo(run.created_at)}</span>
          {run.updated_at ? <span>updated {timeAgo(run.updated_at)}</span> : null}
        </div>
      </div>
      {run.summary ? <div class={`summary tone-line-${stateTone(run.state, 'workflow')}`}>{run.summary}</div> : null}
      {run.error ? <ErrorBox error={run.error} /> : null}
      <RunActions run={run} />
      {run.normalized_args ? (
        <div class="kv">
          <span>Arguments</span>
          <code>{run.normalized_args}</code>
        </div>
      ) : null}
      {run.plan_id ? (
        <div class="kv">
          <span>Plan</span>
          <button class="link" onClick={() => ((selectedPlan.value = { planId: run.plan_id!, revision: run.plan_revision ?? 1 }), showManager('plans'))}>
            <Icon name="list-tree" /> {run.plan_id} rev {run.plan_revision ?? 1}
          </button>
        </div>
      ) : null}
      {run.approval_id ? (
        <div class="kv">
          <span>Approval</span>
          <code>{run.approval_id}</code>
        </div>
      ) : null}
      <CliLine cli={`ohmyfave workflows status ${run.run_id} --dir=.`} />

      <div class="section-title">Stages</div>
      <ol class="stages">
        {(run.stages ?? []).map((s) => (
          <li key={s.id} class={`stage tone-line-${stateTone(s.status, 'stage')}`}>
            <Icon name={STAGE_ICON[s.kind] ?? 'circle-large-outline'} class="muted" />
            <div class="grow">
              <div class="row gap">
                <strong>{humanize(s.id)}</strong>
                <span class="muted small">{s.kind}</span>
                <span class="grow" />
                <StateBadge state={s.status} kind="stage" />
              </div>
              {s.notes ? <div class="muted small">{s.notes}</div> : null}
              {s.artifact_paths?.length ? (
                <div class="row gap wrap">
                  {s.artifact_paths.map((p) => (
                    <button key={p} class="link small" onClick={() => openArtifact(p)}>
                      <Icon name="output" /> {p.split('/').pop()}
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
          </li>
        ))}
      </ol>

      {run.artifact_paths?.length ? (
        <>
          <div class="section-title">Artifacts</div>
          <div class="artifact-list">
            {run.artifact_paths.map((p) => (
              <button key={p} class="artifact" onClick={() => openArtifact(p)} title={p}>
                <Icon name={p.endsWith('.json') ? 'json' : p.endsWith('.csv') ? 'table' : 'markdown'} />
                <span>{p.split('/').pop()}</span>
              </button>
            ))}
          </div>
        </>
      ) : null}

      <div class="section-title">Timeline</div>
      <ol class="timeline">
        {events.map((e) => (
          <li key={e.sequence} class={`ev-${stateTone(e.state, 'workflow')}`} title={`Run state after this event: ${statusInfo(e.state, 'workflow').label}`}>
            <span class="muted small nowrap">{new Date(e.timestamp).toLocaleTimeString()}</span>
            <span class="tag">{humanize(e.event_type)}</span>
            <span class="grow">{e.message}</span>
          </li>
        ))}
      </ol>
    </div>
  );
}

function RunsTab(): JSX.Element {
  const { data, error, loading, reload } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const [filter, setFilter] = useState('all');
  const runs = data ?? [];
  const pred = FILTERS.find((f) => f[0] === filter)?.[2] ?? (() => true);
  const shown = runs.filter(pred);
  const sel = selectedWorkflowRun.value && runs.some((r) => r.run_id === selectedWorkflowRun.value) ? selectedWorkflowRun.value : shown[0]?.run_id ?? null;
  return (
    <div class="split">
      <div class="split-list">
        <div class="chips">
          {FILTERS.map(([id, label, p]) => (
            <button key={id} class={`chip ${filter === id ? 'on' : ''}`} onClick={() => setFilter(id)}>
              {label} <span class="muted">{runs.filter(p).length}</span>
            </button>
          ))}
        </div>
        {error ? <ErrorBox error={error} onRetry={reload} /> : null}
        {loading && !data ? <Loading /> : null}
        {data && shown.length === 0 ? (
          <Empty icon="symbol-event" title="No workflow runs here">
            <button class="btn" onClick={() => (workflowsTab.value = 'catalog')}>
              Browse the catalog
            </button>
          </Empty>
        ) : null}
        {shown.map((r) => (
          <div key={r.run_id} class={`list-item ${sel === r.run_id ? 'active' : ''}`} onClick={() => (selectedWorkflowRun.value = r.run_id)}>
            <div class="row gap">
              <code>/{r.resolved_command}</code>
              <StateBadge state={r.state} kind="workflow" />
              <span class="grow" />
              <span class="muted small">{timeAgo(r.created_at)}</span>
            </div>
            <div class="row gap">
              <RoleChip role={r.effective_role} compact />
              <span class="muted small ellipsis">{r.summary}</span>
            </div>
          </div>
        ))}
      </div>
      <div class="split-detail">{sel ? <RunInspector key={sel} runId={sel} /> : <Empty icon="inspect" title="Select a run" />}</div>
    </div>
  );
}

interface WorkflowInspect {
  definition: WorkflowDef & {
    argument_hint?: string | null;
    required_inputs: string[];
    optional_inputs: string[];
    required_artifacts: string[];
    version?: string;
    max_repair_rounds?: number | null;
    max_experiments?: number | null;
    stages: Array<{ id: string; kind: string; operation?: string | null; role?: string | null; depends_on: string[]; workflow?: string | null; condition?: string | null }>;
  };
  manifest_sha256: string;
}

function CatalogDetail({ command }: { command: string }): JSX.Element {
  const { data, error } = useApi<WorkflowInspect>(`/api/workflows/${encodeURIComponent(command)}`);
  if (error) return <ErrorBox error={error} />;
  if (!data) return <Loading />;
  const d = data.definition;
  const role = selectedRole.value;
  return (
    <div class="inspector">
      <div class="inspector-head">
        <div class="row gap wrap">
          <code class="big">/{d.command}</code>
          <span class="tag">{d.wf_id}</span>
          <span class="tag">{d.priority}</span>
          <span class="tag">{humanize(d.category)}</span>
          <MutationTag cls={d.mutation_class} />
          {d.version ? <span class="muted small">v{d.version}</span> : null}
        </div>
        <div>{d.summary}</div>
        {d.aliases.length ? <div class="muted small">Aliases: {d.aliases.map((a) => `/${a}`).join(', ')}</div> : null}
      </div>
      <div class="grid-2">
        <div class="kv">
          <span>Arguments</span>
          <code>{d.argument_hint ?? 'none'}</code>
        </div>
        <div class="kv">
          <span>Required inputs</span>
          <span>{d.required_inputs.length ? d.required_inputs.join(', ') : 'none'}</span>
        </div>
        <div class="kv">
          <span>Produces</span>
          <span>{d.required_artifacts.length ? d.required_artifacts.join(', ') : 'run record only'}</span>
        </div>
        <div class="kv">
          <span>Eligible roles</span>
          <span class="row gap wrap">
            {d.eligible_roles.map((r) => (
              <RoleChip key={r} role={r} compact />
            ))}
          </span>
        </div>
      </div>
      <div class="section-title">Stages</div>
      <Dag nodes={d.stages.map((s) => ({ id: s.id, label: humanize(s.operation ?? s.workflow ?? s.kind), sub: s.kind, role: s.role ?? null, deps: s.depends_on }))} />
      <div class="section-title">Run it</div>
      {!d.eligible_roles.includes(role) ? (
        <div class="hint warn">
          <Icon name="shield" /> {ROLE_INFO[role]?.label} is not eligible. Pick a role:
        </div>
      ) : null}
      <RolePicker compact />
      <WorkflowLauncher
        key={`${d.command}:${role}`}
        initial={d.command}
        onStarted={(run) => {
          selectedWorkflowRun.value = run.run_id;
          workflowsTab.value = 'runs';
        }}
      />
      <div class="muted small">Manifest sha256 {data.manifest_sha256}</div>
    </div>
  );
}

function CatalogTab(): JSX.Element {
  const { data, error } = useApi<{ workflows: WorkflowDef[]; workflows_mode: string }>('/api/workflows');
  const [sel, setSel] = useState<string | null>(launcherCommand.value);
  if (error) return <ErrorBox error={error} />;
  if (!data) return <Loading />;
  const groups = new Map<string, WorkflowDef[]>();
  for (const w of data.workflows) groups.set(w.category, [...(groups.get(w.category) ?? []), w]);
  const current = sel ?? data.workflows[0]?.command ?? null;
  return (
    <div class="split">
      <div class="split-list">
        {data.workflows_mode === 'disabled' ? (
          <div class="hint warn">
            <Icon name="warning" /> Bundled workflows are disabled in settings (workflows mode).
          </div>
        ) : null}
        {[...groups.entries()].map(([cat, list]) => (
          <div key={cat}>
            <div class="side-section-title">{humanize(cat)}</div>
            {list.map((w) => (
              <div key={w.command} class={`list-item ${current === w.command ? 'active' : ''}`} onClick={() => setSel(w.command)}>
                <div class="row gap">
                  <code>/{w.command}</code>
                  <span class="muted small">{w.wf_id}</span>
                  <span class="grow" />
                  <MutationTag cls={w.mutation_class} />
                </div>
                <div class="muted small ellipsis">{w.summary}</div>
              </div>
            ))}
          </div>
        ))}
      </div>
      <div class="split-detail">{current ? <CatalogDetail key={current} command={current} /> : null}</div>
    </div>
  );
}

export function WorkflowsView(): JSX.Element {
  const tab = workflowsTab.value;
  return (
    <div class="view">
      <ViewHeader
        icon="symbol-event"
        title="Workflows"
        subtitle="15 bundled engineering workflows run by the Rust NativeWorkflowEngine. Each run is durable, policy-checked and stops at approval gates."
      >
        <div class="segmented">
          <button class={tab === 'runs' ? 'on' : ''} onClick={() => (workflowsTab.value = 'runs')}>
            <Icon name="history" /> Runs
          </button>
          <button class={tab === 'catalog' ? 'on' : ''} onClick={() => (workflowsTab.value = 'catalog')}>
            <Icon name="library" /> Catalog
          </button>
        </div>
      </ViewHeader>
      {tab === 'runs' ? <RunsTab /> : <CatalogTab />}
    </div>
  );
}

/** Editor side bar: catalog plus recent runs. */
export function WorkflowsSide(): JSX.Element {
  const { data } = useApi<WorkflowRun[]>('/api/workflow-runs');
  return (
    <div class="side-view">
      <div class="side-header">
        <span>Workflows</span>
        <div class="side-actions">
          <button class="icon-btn" title="Open in Agent Manager" aria-label="Open in Agent Manager" onClick={() => showManager('workflows')}>
            <Icon name="layout" />
          </button>
        </div>
      </div>
      <div class="side-scroll pad-x">
        <RolePicker compact />
        <WorkflowLauncher />
        <div class="side-section-title">Runs</div>
        {(data ?? []).slice(0, 20).map((r) => (
          <div
            key={r.run_id}
            class="mini-run"
            onClick={() => {
              selectedWorkflowRun.value = r.run_id;
              workflowsTab.value = 'runs';
              showManager('workflows');
            }}
          >
            <div class="row gap">
              <code>/{r.resolved_command}</code>
              <StateBadge state={r.state} kind="workflow" />
              <span class="grow" />
              <span class="muted small">{timeAgo(r.created_at)}</span>
            </div>
            <div class="muted small ellipsis">{r.summary}</div>
          </div>
        ))}
      </div>
    </div>
  );
}
