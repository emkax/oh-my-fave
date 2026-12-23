// Agent side panel in the Editor view, and the workflow launcher shared
// with the Agent Manager.

import type { CSSProperties, JSX } from 'preact';
import { useState } from 'preact/hooks';
import { api, q } from './api.ts';
import {
  QUICK_SLASH_COMMANDS,
  relativeSkillPath,
  runSkill,
  sendAgentCommand,
  type SkillSummary,
} from './commands.ts';
import { agentBackendLabel, newTerminal } from './panel.tsx';
import {
  notify,
  openArtifact,
  openFile,
  paletteOpen,
  ROLE_INFO,
  ROLES,
  selectedRole,
  showManager,
  status,
} from './state.ts';
import { copyText, humanize, Icon, RoleChip, StateBadge, timeAgo, useApi } from './ui.tsx';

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
      <div class="row gap">
        <button class="btn primary grow" disabled={busy || !allowed || eligible.length === 0} onClick={() => void start()}>
          <Icon name={busy ? 'loading' : 'play'} class={busy ? 'codicon-modifier-spin' : ''} /> Run /{command} as {ROLE_INFO[role]?.label}
        </button>
        <button class="icon-btn" title={`Copy CLI: ${preview}`} aria-label="Copy equivalent CLI command" onClick={() => copyText(preview, 'Command copied')}>
          <Icon name="terminal" />
        </button>
      </div>
    </div>
  );
}

export function AgentPanel(): JSX.Element {
  const role = selectedRole.value;
  const info = ROLE_INFO[role];
  const [skillFilter, setSkillFilter] = useState('');
  const { data: runs } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const { data: skills } = useApi<SkillSummary[]>(`/api/skills${q({ role })}`, [role]);
  const recent = (runs ?? []).slice(0, 6);
  const ws = status.value?.workspace ?? '';
  const needle = skillFilter.trim().toLowerCase();
  const visibleSkills = (skills ?? [])
    .filter((s) => !needle || s.name.toLowerCase().includes(needle) || s.description.toLowerCase().includes(needle))
    .slice(0, 12);

  return (
    <div class="agent-panel">
      <div class="side-header">
        <span>Agent</span>
        <div class="side-actions">
          <button class="icon-btn" title="Open Command & Skill Palette (Ctrl+K)" aria-label="Open Command & Skill Palette" onClick={() => (paletteOpen.value = 'all')}>
            <Icon name="search" />
          </button>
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
            <span class="grow" />
            <button class="icon-btn" title="Skills & Permissions for this role" aria-label="Role permissions" onClick={() => showManager('context')}>
              <Icon name="shield" />
            </button>
          </div>
          <div class="muted small">{info?.summary}</div>
          <div class="row gap">
            <button class="btn primary grow" onClick={() => void newTerminal('agent', role)} title={`Open a ${agentBackendLabel()} terminal as ${info?.label ?? role}`}>
              <Icon name="hubot" /> Launch {info?.short ?? role}
            </button>
            <button class="btn" onClick={() => void sendAgentCommand('/login', { role, execute: true })} title="Connect a provider (/login)">
              <Icon name="key" /> /login
            </button>
          </div>
        </div>

        <div class="side-section-title">
          Quick / Triggers
          <button class="link" onClick={() => (paletteOpen.value = 'commands')}>
            All
          </button>
        </div>
        <div class="quick-strip">
          {QUICK_SLASH_COMMANDS.map((cmd) => (
            <button
              key={cmd}
              class={`cmd-chip ${cmd === '/login' ? 'accent' : ''}`}
              onClick={() => void sendAgentCommand(cmd, { role, execute: true })}
              title={`Run ${cmd} in ${info?.label ?? role} terminal`}
            >
              {cmd}
            </button>
          ))}
        </div>

        <div class="side-section-title">
          Skills for {info?.short ?? role} <span class="count">{skills?.length ?? 0}</span>
          <button class="link" onClick={() => (paletteOpen.value = 'skills')}>
            Browse all
          </button>
        </div>
        <div class="gap-sm" style={{ marginBottom: '6px' }}>
          <input
            style={{ width: '100%' }}
            value={skillFilter}
            placeholder="Filter skills…"
            onInput={(e) => setSkillFilter(e.currentTarget.value)}
            aria-label="Filter role skills"
          />
        </div>
        <div class="skill-list">
          {visibleSkills.map((s) => {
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
          {skills && visibleSkills.length === 0 ? <div class="muted small pad">No matching skills.</div> : null}
        </div>

        <div class="side-section-title">Run a workflow</div>
        <WorkflowLauncher />

        {recent.length > 0 ? (
          <>
            <div class="side-section-title">
              Recent runs
              <button class="link" onClick={() => showManager('workflows')}>
                All
              </button>
            </div>
            {recent.map((r) => (
              <div key={r.run_id} class="mini-run" onClick={() => showManager('workflows')}>
                <div class="row gap">
                  <code>/{r.resolved_command}</code>
                  <StateBadge state={r.state} kind="workflow" />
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
          </>
        ) : null}
      </div>
    </div>
  );
}
