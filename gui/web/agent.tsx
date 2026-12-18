// Agent side panel in the Editor view, and the workflow launcher shared
// with the Agent Manager.

import type { CSSProperties, JSX } from 'preact';
import { useState } from 'preact/hooks';
import { api } from './api.ts';
import { newTerminal } from './panel.tsx';
import {
  notify,
  openArtifact,
  ROLE_INFO,
  ROLES,
  selectedRole,
  showManager,
  status,
} from './state.ts';
import { CliLine, Empty, humanize, Icon, RoleChip, StateBadge, timeAgo, useApi } from './ui.tsx';

export interface WorkflowDef {
  id: string;
  wf_id: string;
  command: string;
  aliases: string[];
  category: string;
  summary: string;
  priority: string;
  mutation_class: string;
  eligible_roles: string[];
}

export interface WorkflowRun {
  run_id: string;
  wf_id?: string;
  workflow_id: string;
  resolved_command: string;
  state: string;
  verdict?: string;
  summary?: string;
  effective_role?: string;
  plan_id?: string | null;
  plan_revision?: number | null;
  approval_id?: string | null;
  created_at: string;
  updated_at?: string;
  normalized_args?: string;
  artifact_paths?: string[];
  stages?: Array<{ id: string; kind: string; status: string; notes?: string; artifact_paths?: string[] }>;
  error?: string | null;
}

const MUTATION: Record<string, { label: string; icon: string; hint: string }> = {
  read_only: { label: 'Read only', icon: 'eye', hint: 'Reads the repository; never changes files.' },
  docs_only: { label: 'Docs only', icon: 'book', hint: 'Writes documentation files only.' },
  tests_only: { label: 'Tests only', icon: 'beaker', hint: 'Writes test files only.' },
  scoped_local_write: { label: 'Scoped writes', icon: 'edit', hint: 'Writes inside the approved ticket scope, after approval gates.' },
  approved_external: { label: 'External, approval', icon: 'globe', hint: 'Talks to external systems only after explicit approval.' },
};

export function MutationTag({ cls }: { cls: string }): JSX.Element {
  const m = MUTATION[cls] ?? { label: humanize(cls), icon: 'question', hint: '' };
  return (
    <span class={`tag mutation-${cls}`} title={m.hint}>
      <Icon name={m.icon} /> {m.label}
    </span>
  );
}

/** Shows result, next step and CLI after a workflow run request. */
export function announceRun(run: WorkflowRun | undefined, cli: string | undefined): void {
  if (!run) return;
  const label = `/${run.resolved_command}`;
  if (run.state === 'waiting_approval') notify('warning', `${label} is waiting for your approval`, run.summary, cli);
  else if (run.state === 'waiting_input') notify('warning', `${label} needs more input`, run.summary, cli);
  else if (run.state === 'succeeded') notify('success', `${label} finished`, run.summary, cli);
  else notify(run.state === 'failed' || run.state === 'blocked' ? 'error' : 'info', `${label}: ${humanize(run.state)}`, run.summary ?? run.error ?? '', cli);
}

export async function runWorkflow(command: string, role: string, args: string): Promise<WorkflowRun | undefined> {
  const r = await api.post<WorkflowRun>('/api/workflows/run', { command, role, args });
  if (!r.ok) {
    notify('error', `/${command.replace(/^\//, '')} was not started`, r.error, r.cli);
    return undefined;
  }
  announceRun(r.data, r.cli);
  return r.data;
}

export function RolePicker({ compact }: { compact?: boolean }): JSX.Element {
  return (
    <div class={`role-picker ${compact ? 'compact' : ''}`} role="radiogroup" aria-label="Agent role">
      {ROLES.map((r) => {
        const info = ROLE_INFO[r]!;
        const on = selectedRole.value === r;
        return (
          <button
            key={r}
            role="radio"
            aria-checked={on}
            class={`role-option ${on ? 'on' : ''}`}
            style={{ '--role': info.color } as CSSProperties}
            onClick={() => (selectedRole.value = r)}
            title={info.summary}
          >
            <span class="role-dot">{info.short}</span>
            {compact ? null : <span>{info.label}</span>}
          </button>
        );
      })}
    </div>
  );
}

export function WorkflowLauncher({ initial, onStarted }: { initial?: string; onStarted?: (run: WorkflowRun) => void }): JSX.Element {
  const role = selectedRole.value;
  const { data } = useApi<{ workflows: WorkflowDef[] }>('/api/workflows');
  const all = data?.workflows ?? [];
  const eligible = all.filter((w) => w.eligible_roles.includes(role));
  const [command, setCommand] = useState(initial ?? 'onboard');
  const [args, setArgs] = useState('');
  const [busy, setBusy] = useState(false);
  const def = all.find((w) => w.command === command);
  const allowed = def ? def.eligible_roles.includes(role) : true;
  const preview = `ohmyfave workflows run --dir=. --role=${role} /${command}${args.trim() ? ` -- '${args.replace(/'/g, `'\\''`)}'` : ''}`;
  const start = async (): Promise<void> => {
    setBusy(true);
    const run = await runWorkflow(command, role, args);
    setBusy(false);
    if (run) {
      setArgs('');
      onStarted?.(run);
    }
  };
  return (
    <div class="launcher">
      <label class="field">
        <span>Workflow</span>
        <select value={command} onChange={(e) => setCommand(e.currentTarget.value)}>
          {all.map((w) => (
            <option key={w.command} value={w.command} disabled={!w.eligible_roles.includes(role)}>
              /{w.command} {w.aliases.length ? `(/${w.aliases.join(', /')})` : ''} · {w.wf_id}
              {w.eligible_roles.includes(role) ? '' : ' · not for this role'}
            </option>
          ))}
        </select>
      </label>
      {def ? (
        <div class="launcher-def">
          <div>{def.summary}</div>
          <div class="row wrap gap">
            <MutationTag cls={def.mutation_class} />
            {def.eligible_roles.map((r) => (
              <RoleChip key={r} role={r} compact />
            ))}
          </div>
        </div>
      ) : null}
      <label class="field">
        <span>Brief or arguments</span>
        <textarea
          rows={3}
          value={args}
          placeholder={command === 'plan' ? 'Describe what to build, or a path in to-create/requests/' : command === 'audit' ? 'Scope to audit, e.g. crates/harness-policy' : 'Optional'}
          onInput={(e) => setArgs(e.currentTarget.value)}
          onKeyDown={(e) => (e.ctrlKey || e.metaKey) && e.key === 'Enter' && allowed && void start()}
        />
      </label>
      {!allowed ? (
        <div class="hint warn">
          <Icon name="shield" /> {ROLE_INFO[role]?.label} cannot run /{command}. Pick one of the eligible roles above; the Rust policy engine would refuse it.
        </div>
      ) : null}
      <CliLine cli={preview} />
      <button class="btn primary" disabled={busy || !allowed || eligible.length === 0} onClick={() => void start()}>
        <Icon name={busy ? 'loading' : 'play'} class={busy ? 'codicon-modifier-spin' : ''} /> Run /{command} as {ROLE_INFO[role]?.label}
      </button>
    </div>
  );
}

export function AgentPanel(): JSX.Element {
  const role = selectedRole.value;
  const info = ROLE_INFO[role];
  const { data: runs } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const recent = (runs ?? []).slice(0, 6);
  const piFound = status.value?.version?.pinned_pi_version;
  return (
    <div class="agent-panel">
      <div class="side-header">
        <span>Agent</span>
        <div class="side-actions">
          <button class="icon-btn" title="Open Agent Manager" aria-label="Open Agent Manager" onClick={() => showManager('agents')}>
            <Icon name="layout" />
          </button>
        </div>
      </div>
      <div class="side-scroll pad-x">
        <RolePicker compact />
        <div class="agent-role-card" style={{ '--role': info?.color } as CSSProperties}>
          <div class="row gap">
            <RoleChip role={role} />
          </div>
          <div class="muted small">{info?.summary}</div>
          <div class="row gap wrap">
            <button class="btn primary" onClick={() => void newTerminal('agent', role)} title="Opens the TUI for this role and launches guarded interactive Pi">
              <Icon name="hubot" /> Launch agent
            </button>
            <button class="btn" onClick={() => showManager('context')}>
              <Icon name="shield" /> Permissions
            </button>
          </div>
          <div class="muted small">
            Runs Pi {piFound ?? '0.85.1'} with --no-builtin-tools --no-extensions --no-skills --offline through a per-session gateway. Model prompting needs a provider key.
          </div>
        </div>
        <div class="side-section-title">Run a workflow</div>
        <WorkflowLauncher />
        <div class="side-section-title">
          Recent runs
          <button class="link" onClick={() => showManager('workflows')}>
            All
          </button>
        </div>
        {recent.length === 0 ? <Empty icon="history" title="No workflow runs yet" /> : null}
        {recent.map((r) => (
          <div key={r.run_id} class="mini-run" onClick={() => showManager('workflows')}>
            <div class="row gap">
              <code>/{r.resolved_command}</code>
              <StateBadge state={r.state} />
              <span class="grow" />
              <span class="muted small">{timeAgo(r.created_at)}</span>
            </div>
            <div class="muted small ellipsis">{r.summary}</div>
            {r.artifact_paths?.length ? (
              <div class="row gap wrap">
                {r.artifact_paths.slice(0, 3).map((p) => (
                  <button
                    key={p}
                    class="link small"
                    onClick={(e) => {
                      e.stopPropagation();
                      openArtifact(p);
                    }}
                  >
                    <Icon name="output" /> {p.split('/').pop()}
                  </button>
                ))}
              </div>
            ) : null}
          </div>
        ))}
      </div>
    </div>
  );
}
