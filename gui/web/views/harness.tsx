// Agent Manager > Runs, Approvals, Context & Tools and Health.

import type { JSX } from 'preact';
import { useState } from 'preact/hooks';
import { cancelRoleRun, initWorkspace, resumeRoleRun, SLUG, SLUG_HINT, startRoleRun, type PlanSummary } from '../actions.ts';
import { RolePicker } from '../agent.tsx';
import { api, q } from '../api.ts';
import { sendAgentCommand } from '../commands.ts';
import { newTerminal } from '../panel.tsx';
import {
  notify,
  openFile,
  openReport,
  prompt,
  ROLE_INFO,
  ROLES,
  selectedRole,
  selectedRun,
  showPanel,
  status,
  surface,
} from '../state.ts';
import { CliLine, Empty, ErrorBox, humanize, Icon, Loading, RoleChip, shortHash, StateBadge, timeAgo, useApi } from '../ui.tsx';
import { Chips, Kv, ViewHeader } from './common.tsx';

// ---------------------------------------------------------------- Runs

interface RunRow {
  id: string;
  planId: string | null;
  role: string;
  status: string;
  revision: number;
  policyRevision: number;
  createdAt: string;
  updatedAt: string;
}

interface ToolEvent {
  seq: number;
  runId: string;
  ticketId: string | null;
  role: string;
  toolName: string;
  decision: string;
  reasonCode: string;
  latencyMs: number;
  createdAt: string;
}

function RunDetail({ run }: { run: RunRow }): JSX.Element {
  const { data: audit } = useApi<{ toolEvents: ToolEvent[] }>('/api/audit?limit=500');
  const events = (audit?.toolEvents ?? []).filter((e) => e.runId === run.id);
  const active = ['pending', 'running', 'paused', 'blocked'].includes(run.status);
  return (
    <div class="inspector">
      <div class="inspector-head">
        <div class="row gap wrap">
          <strong class="big">{run.id}</strong>
          <StateBadge state={run.status} />
          <RoleChip role={run.role} />
        </div>
        <div class="row gap muted small">
          <span>started {timeAgo(run.createdAt)}</span>
          <span>updated {timeAgo(run.updatedAt)}</span>
          <span>revision {run.revision}</span>
          <span>policy rev {run.policyRevision}</span>
        </div>
      </div>
      <div class="row gap wrap">
        <button class="btn primary" onClick={() => openReport(run.id)}>
          <Icon name="graph" /> Open report
        </button>
        {['paused', 'blocked', 'failed'].includes(run.status) ? (
          <button class="btn" onClick={() => void resumeRoleRun(run.id)}>
            <Icon name="debug-continue" /> Resume
          </button>
        ) : null}
        {active ? (
          <button class="btn" onClick={() => void cancelRoleRun(run.id)}>
            <Icon name="debug-stop" /> Cancel
          </button>
        ) : null}
        <button class="btn" onClick={() => void newTerminal('agent', run.role).then(() => (surface.value = 'editor'))}>
          <Icon name="hubot" /> Launch {ROLE_INFO[run.role]?.label} agent
        </button>
      </div>
      {run.planId ? <Kv label="Plan">{run.planId}</Kv> : <Kv label="Plan">standalone</Kv>}
      <CliLine cli={`ohmyfave runs status ${run.id}`} />
      <div class="section-title">Policy decisions for this run</div>
      {events.length === 0 ? (
        <div class="muted small">No tool calls recorded. Offline-demo runs do not call tools; guarded Pi sessions record every gateway decision here.</div>
      ) : (
        <ToolEventsTable events={events} />
      )}
    </div>
  );
}

export function ToolEventsTable({ events }: { events: ToolEvent[] }): JSX.Element {
  return (
    <table class="table">
      <thead>
        <tr>
          <th>When</th>
          <th>Role</th>
          <th>Tool</th>
          <th>Decision</th>
          <th>Reason</th>
          <th>Latency</th>
        </tr>
      </thead>
      <tbody>
        {events.map((e) => (
          <tr key={e.seq}>
            <td class="nowrap">{timeAgo(e.createdAt)}</td>
            <td>
              <RoleChip role={e.role} compact />
            </td>
            <td>
              <code>{e.toolName}</code>
            </td>
            <td>
              <StateBadge state={e.decision.toLowerCase().startsWith('allow') ? 'allow' : e.decision.toLowerCase().includes('approval') ? 'needs_approval' : 'deny'} label={humanize(e.decision)} />
            </td>
            <td>
              <code class="small">{e.reasonCode}</code>
            </td>
            <td>{e.latencyMs} ms</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

export function RunsView(): JSX.Element {
  const { data, error, loading, reload } = useApi<RunRow[]>('/api/runs');
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const initialized = status.value?.initialized;
  const runs = data ?? [];
  const sel = runs.find((r) => r.id === selectedRun.value) ?? runs[0];
  return (
    <div class="view">
      <ViewHeader icon="history" title="Runs" subtitle="Durable role runs from the harness store: status, revision-checked resume and cancel, policy decisions and redacted reports.">
        <button class="btn primary" disabled={!initialized} onClick={() => void startRoleRun(plans ?? [], selectedRole.value)}>
          <Icon name="play" /> Start offline run
        </button>
      </ViewHeader>
      {initialized === false ? (
        <Empty icon="history" title="No harness store yet">
          <button class="btn primary" onClick={() => void initWorkspace()}>
            Initialize workspace
          </button>
        </Empty>
      ) : (
        <div class="split">
          <div class="split-list">
            {error ? <ErrorBox error={error} onRetry={reload} /> : null}
            {loading && !data ? <Loading /> : null}
            {data && runs.length === 0 ? <Empty icon="history" title="No runs yet">Generating a plan or launching an agent records a run.</Empty> : null}
            {runs.map((r) => (
              <div key={r.id} class={`list-item ${sel?.id === r.id ? 'active' : ''}`} onClick={() => (selectedRun.value = r.id)}>
                <div class="row gap">
                  <RoleChip role={r.role} compact />
                  <strong class="ellipsis">{r.id}</strong>
                  <span class="grow" />
                  <StateBadge state={r.status} />
                </div>
                <div class="row gap muted small">
                  <span>{r.planId ?? 'standalone'}</span>
                  <span class="grow" />
                  <span>{timeAgo(r.createdAt)}</span>
                </div>
              </div>
            ))}
          </div>
          <div class="split-detail">{sel ? <RunDetail key={sel.id} run={sel} /> : <Empty icon="inspect" title="Select a run" />}</div>
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------- Approvals

interface Approval {
  id: string;
  actor: string;
  operation_type: string;
  canonical_arg_digest: string;
  scope: string;
  plan_id: string | null;
  plan_revision: number | null;
  created_at: string;
  expires_at: string;
  consumed_at: string | null;
}

function approvalState(a: Approval): string {
  if (a.consumed_at) return 'completed';
  if (Date.parse(a.expires_at) < Date.now()) return 'cancelled';
  return 'waiting_approval';
}

function approvalLabel(a: Approval): string {
  if (a.consumed_at) return 'Consumed';
  if (Date.parse(a.expires_at) < Date.now()) return 'Expired';
  return 'Active';
}

export function ApprovalsView(): JSX.Element {
  const { data, error, loading } = useApi<Approval[]>('/api/approvals');
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const record = async (): Promise<void> => {
    const list = plans ?? [];
    if (!list.length) {
      notify('warning', 'No plans to approve against', 'Approvals are bound to a plan revision digest.');
      return;
    }
    const v = await prompt({
      title: 'Record an operator approval',
      body: 'Approvals are single-use, expire after 4 hours and are bound to the plan digest. Operations check the approval type, plan, revision and digest before consuming it. Model-generated approvals are always rejected.',
      fields: [
        { name: 'operation', label: 'Operation', value: 'github_sync', options: [{ value: 'github_sync', label: 'github_sync: publish tickets to GitHub' }] },
        { name: 'plan', label: 'Plan', value: `${list[0]!.planId}@${list[0]!.revision}`, options: list.map((p) => ({ value: `${p.planId}@${p.revision}`, label: `${p.planId} rev ${p.revision} (${p.status})` })) },
        { name: 'scope', label: 'Scope', value: 'github-project', pattern: SLUG, patternHint: SLUG_HINT, required: true },
        { name: 'id', label: 'Approval ID (optional)', placeholder: 'generated', pattern: SLUG, patternHint: SLUG_HINT },
      ],
      submitLabel: 'Record approval',
      cli: (v) => {
        const [pid, rev] = (v.plan ?? '').split('@');
        const p = list.find((x) => x.planId === pid && String(x.revision) === rev);
        return `ohmyfave approvals approve --id=${v.id || 'appr-gui-…'} --operation=${v.operation} --plan-id=${pid} --revision=${rev} --digest=${p?.digest ?? '…'} --scope=${v.scope} --confirm-operator`;
      },
    });
    if (!v) return;
    const [pid, rev] = (v.plan ?? '').split('@');
    const p = list.find((x) => x.planId === pid && String(x.revision) === rev);
    if (!p) return;
    const r = await api.post<Approval>('/api/approvals', { id: v.id || undefined, operation: v.operation, planId: p.planId, revision: p.revision, digest: p.digest, scope: v.scope, confirm: true });
    if (r.ok) notify('success', `Approval ${r.data?.id} recorded`, `Expires ${new Date(r.data?.expires_at ?? '').toLocaleTimeString()}`, r.cli);
    else notify('error', 'Approval was not recorded', r.error, r.cli);
  };
  return (
    <div class="view">
      <ViewHeader icon="shield" title="Approvals" subtitle="Explicit operator approvals recorded in the harness store. Plan and workflow approvals are handled from Plans and Workflows.">
        <button class="btn primary" onClick={() => void record()}>
          <Icon name="add" /> Record approval
        </button>
      </ViewHeader>
      <div class="scroll-pad">
        {error ? <ErrorBox error={error} /> : null}
        {loading && !data ? <Loading /> : null}
        {data && data.length === 0 ? <Empty icon="shield" title="No approvals recorded" /> : null}
        {data?.length ? (
          <table class="table">
            <thead>
              <tr>
                <th>ID</th>
                <th>Operation</th>
                <th>Plan</th>
                <th>Scope</th>
                <th>Actor</th>
                <th>Digest</th>
                <th>Created</th>
                <th>Expires</th>
                <th>Status</th>
              </tr>
            </thead>
            <tbody>
              {[...data].sort((a, b) => b.created_at.localeCompare(a.created_at)).map((a) => (
                <tr key={a.id}>
                  <td>
                    <code>{a.id}</code>
                  </td>
                  <td>{a.operation_type}</td>
                  <td>{a.plan_id ? `${a.plan_id} rev ${a.plan_revision}` : '-'}</td>
                  <td>{a.scope}</td>
                  <td>{a.actor}</td>
                  <td>
                    <code title={a.canonical_arg_digest}>{shortHash(a.canonical_arg_digest, 10)}</code>
                  </td>
                  <td class="nowrap">{timeAgo(a.created_at)}</td>
                  <td class="nowrap">{new Date(a.expires_at).toLocaleString()}</td>
                  <td>
                    <StateBadge state={approvalState(a)} label={approvalLabel(a)} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
        <CliLine cli="ohmyfave approvals list" />
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- Context & Tools

interface RoleProfile {
  role: string;
  description: string;
  allowed_capabilities: string[];
  denied_capabilities: string[];
  requires_approval: string[];
  allowed_tools: string[];
  allowed_write_globs: string[];
  allowed_command_profiles: string[];
  can_spawn_specialists: boolean;
}

interface Skill {
  name: string;
  description: string;
  compatible_roles: string[];
  estimated_tokens: number;
  skill_dir: string;
  tags: string[];
  version?: string;
}

const STARTER_ROLE = `schema_version = 1
name = "backend-api-only"
inherits_from = "back-end"
description = "Narrowed backend role restricted to server/api/**"
allowed_capabilities = ["read_project_source", "write_backend_source"]
denied_capabilities = ["write_shared_contract"]
allowed_tools = ["read_file", "write_file"]
allowed_write_globs = ["server/api/**"]
allowed_command_profiles = []
can_spawn_specialists = false

# Every custom role must ship allow and deny policy tests that pass before it is enabled.
[[policy_tests]]
name = "allows-server-api-write"
required_capability = "write_backend_source"
write_path = "server/api/routes.rs"
expected_allow = true

[[policy_tests]]
name = "denies-frontend-write"
required_capability = "write_frontend_source"
write_path = "frontend/App.tsx"
expected_allow = false
`;

function CustomRoleValidator(): JSX.Element {
  const [text, setText] = useState(STARTER_ROLE);
  const [result, setResult] = useState<{ ok: boolean; data?: { name: string; policy_tests: number; compiled_role: RoleProfile }; error?: string; cli?: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const run = async (): Promise<void> => {
    setBusy(true);
    const r = await api.post('/api/roles/validate', { content: text });
    setBusy(false);
    setResult({ ok: r.ok, data: r.data, error: r.error, cli: r.cli });
  };
  return (
    <div class="card">
      <div class="row gap">
        <strong>Custom role validator</strong>
        <span class="muted small">Custom roles can only narrow a built-in role and must pass their own allow and deny policy tests.</span>
      </div>
      <textarea class="code-input" rows={14} value={text} spellcheck={false} onInput={(e) => setText(e.currentTarget.value)} aria-label="Custom role TOML" />
      <div class="row gap">
        <button class="btn primary" disabled={busy} onClick={() => void run()}>
          <Icon name={busy ? 'loading' : 'checklist'} class={busy ? 'codicon-modifier-spin' : ''} /> Validate
        </button>
        <button class="btn" onClick={() => setText(STARTER_ROLE)}>
          Reset example
        </button>
      </div>
      {result?.ok && result.data ? (
        <div class="hint">
          <Icon name="pass-filled" class="tone-ok-fg" />
          <div>
            <strong>{result.data.name}</strong> compiles to {result.data.compiled_role.role} with {result.data.policy_tests} passing policy tests.
            <div class="small">Allowed: {result.data.compiled_role.allowed_capabilities.join(', ')}</div>
            <div class="small">Denied: {result.data.compiled_role.denied_capabilities.join(', ')}</div>
          </div>
        </div>
      ) : null}
      {result && !result.ok ? <ErrorBox error={result.error ?? 'validation failed'} /> : null}
      <CliLine cli={result?.cli ?? 'ohmyfave roles validate ./custom-role.toml'} />
    </div>
  );
}

export function ContextView(): JSX.Element {
  const role = selectedRole.value;
  const { data: profile, error } = useApi<RoleProfile>(`/api/roles/${encodeURIComponent(role)}`, [role]);
  const { data: mcp } = useApi<{ tools: Array<{ tool: string; server_id: string; capability: string; schema_hash: string; roles: string[] }> }>(`/api/mcp${q({ role })}`, [role]);
  const { data: skills, reload: reloadSkills } = useApi<Skill[]>(`/api/skills${q({ role })}`, [role]);
  const ws = status.value?.workspace ?? '';
  const rel = (abs: string): string | null => (abs.startsWith(`${ws}/`) ? abs.slice(ws.length + 1) : null);
  const scaffold = async (): Promise<void> => {
    const v = await prompt({
      title: 'New skill package',
      body: 'Creates skills/<name>/SKILL.md and skill-manifest.toml with a SHA-256 digest. Skills add context for a role; they never grant permissions.',
      fields: [
        { name: 'name', label: 'Name', placeholder: 'custom-lint', pattern: SLUG, patternHint: SLUG_HINT, required: true },
        { name: 'role', label: 'Role', value: role, options: ROLES.map((r) => ({ value: r, label: ROLE_INFO[r]?.label ?? r })) },
        { name: 'description', label: 'Description', value: 'Custom scoped role skill package.', required: true },
      ],
      submitLabel: 'Create skill',
      cli: (v) => `ohmyfave skills scaffold ${v.name || '…'} --role=${v.role} --description='${(v.description ?? '').replace(/'/g, `'\\''`)}' --out=./skills`,
    });
    if (!v) return;
    const r = await api.post<{ name: string; skill_dir: string }>('/api/skills/scaffold', v);
    if (r.ok && r.data) {
      notify('success', `Skill ${r.data.name} created`, undefined, r.cli);
      reloadSkills();
      const p = rel(r.data.skill_dir);
      if (p) openFile(`${p}/SKILL.md`);
    } else notify('error', 'Skill was not created', r.error, r.cli);
  };
  return (
    <div class="view">
      <ViewHeader icon="shield" title="Context & Tools" subtitle="What each role may do, enforced by the Rust policy engine and MCP gateway. Prompts, hidden tools and skills only shape context; they are not the security boundary.">
        <button class="btn" onClick={() => void scaffold()}>
          <Icon name="new-file" /> New skill
        </button>
      </ViewHeader>
      <div class="scroll-pad">
        <RolePicker />
        {error ? <ErrorBox error={error} /> : null}
        {profile ? (
          <div class="card" style={{ borderLeft: `3px solid ${ROLE_INFO[role]?.color}` }}>
            <div class="row gap wrap">
              <RoleChip role={role} />
              <span class="muted">{profile.description}</span>
            </div>
            <div class="grid-2">
              <Kv label="Allowed capabilities">
                <Chips items={profile.allowed_capabilities} tone="ok" />
              </Kv>
              <Kv label="Denied capabilities">
                <Chips items={profile.denied_capabilities} tone="bad" />
              </Kv>
              <Kv label="Needs approval">
                <Chips items={profile.requires_approval} tone="wait" />
              </Kv>
              <Kv label="Write scope">
                <Chips items={profile.allowed_write_globs} />
              </Kv>
              <Kv label="Command profiles">
                <Chips items={profile.allowed_command_profiles} />
              </Kv>
              <Kv label="Spawns specialists">{profile.can_spawn_specialists ? 'yes (never itself, never with more permissions)' : 'no'}</Kv>
            </div>
            <div class="hint">
              <Icon name="lock" /> Always denied for every role: automatic production deployment, writes to .git/, .harness-state/, config/roles/, config/mcp/ and secret files, and model-generated approvals.
            </div>
            <CliLine cli={`ohmyfave roles inspect ${role}`} />
          </div>
        ) : (
          <Loading />
        )}
        <div class="card">
          <div class="row gap">
            <strong>MCP tools</strong>
            <span class="muted small">{mcp?.tools.length ?? 0} tools from vetted servers for {ROLE_INFO[role]?.label}</span>
          </div>
          <table class="table">
            <thead>
              <tr>
                <th>Tool</th>
                <th>Server</th>
                <th>Capability</th>
                <th>Schema</th>
              </tr>
            </thead>
            <tbody>
              {(mcp?.tools ?? []).map((t) => (
                <tr key={`${t.server_id}:${t.tool}`}>
                  <td>
                    <code>{t.tool}</code>
                    {profile && !profile.allowed_tools.includes(t.tool) ? <span class="tag tone-off">discoverable only</span> : null}
                  </td>
                  <td>{t.server_id}</td>
                  <td>{t.capability}</td>
                  <td>
                    <code class="small" title={t.schema_hash}>
                      {shortHash(t.schema_hash, 10)}
                    </code>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <CliLine cli={`ohmyfave mcp list --role=${role}`} />
        </div>
        <div class="card">
          <div class="row gap">
            <strong>Skills</strong>
            <span class="muted small">SKILL.md packages in ./skills compatible with {ROLE_INFO[role]?.label}</span>
          </div>
          {skills && skills.length === 0 ? <div class="muted small">No compatible skills in this workspace.</div> : null}
          {(skills ?? []).map((s) => {
            const p = rel(s.skill_dir);
            return (
              <div key={s.name} class="list-item static">
                <div class="row gap wrap">
                  <strong>{s.name}</strong>
                  {s.version ? <span class="muted small">v{s.version}</span> : null}
                  <span class="tag">~{s.estimated_tokens} tokens</span>
                  {s.tags.map((t) => (
                    <span key={t} class="tag">
                      {t}
                    </span>
                  ))}
                  <span class="grow" />
                  <button
                    class="btn small primary"
                    onClick={() => void sendAgentCommand(`/skill:${s.name}`, { role, execute: true })}
                    title={`Run /skill:${s.name} in agent terminal`}
                  >
                    <Icon name="play" /> Run /skill:{s.name}
                  </button>
                  {p ? (
                    <button class="btn small" onClick={() => openFile(`${p}/SKILL.md`)}>
                      Open SKILL.md
                    </button>
                  ) : null}
                </div>
                <div class="muted small">{s.description}</div>
              </div>
            );
          })}
          <CliLine cli={`ohmyfave skills list --role=${role} --skills-dir=./skills`} />
        </div>
        <CustomRoleValidator />
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- Health

interface Doctor {
  credentials_present: { github_token: boolean; llm_api_key: boolean };
  git: { ok: boolean; detail: string };
  isolation: { kind: string; verified: boolean; detail: string };
  pi: { detail: string; matches_pinned: boolean; pinned: string };
  native_agent?: { ok: boolean; detail: string };
  agent_backend?: string;
  live_network_mode: string;
  mcp_servers: number;
  roles_loaded: number;
  skills_loaded: number;
  store_ok: boolean;
  workflow_count: number;
  runtime_mode: string;
  workflows_mode: string;
  storeProbe?: string;
}

function Check({ ok, label, detail, warn }: { ok: boolean; label: string; detail: string; warn?: boolean }): JSX.Element {
  return (
    <div class="check-row">
      <Icon name={ok ? 'pass-filled' : warn ? 'warning' : 'error'} class={ok ? 'tone-ok-fg' : warn ? 'tone-wait-fg' : 'tone-bad-fg'} />
      <strong>{label}</strong>
      <span class="muted grow">{detail}</span>
    </div>
  );
}

export function HealthView(): JSX.Element {
  const { data: doc, error, loading, reload } = useApi<Doctor>('/api/harness/doctor');
  const { data: store } = useApi<{ initialized: boolean; schemaVersion: number | null; counts: Record<string, number>; projects: Array<{ id: string; repoPath: string }> }>('/api/harness/store');
  const { data: audit } = useApi<{ toolEvents: ToolEvent[]; gates: Array<Record<string, unknown>>; sessions: Array<Record<string, unknown>>; leases: Array<Record<string, unknown>>; customRoles: Array<Record<string, unknown>> }>('/api/audit');
  const [snapRole, setSnapRole] = useState('');
  const { data: snapshot, loading: snapLoading } = useApi<string>(`/api/tui/snapshot${q({ role: snapRole })}`, [snapRole]);
  const st = status.value;
  return (
    <div class="view">
      <ViewHeader icon="pulse" title="Health" subtitle="Doctor checks, the durable store, policy audit trail and the TUI read model.">
        <button class="btn" onClick={reload}>
          <Icon name="refresh" /> Re-run doctor
        </button>
        <button class="btn" onClick={() => ((surface.value = 'editor'), showPanel('output'))}>
          <Icon name="output" /> Command log
        </button>
      </ViewHeader>
      <div class="scroll-pad">
        {error ? <ErrorBox error={error} onRetry={reload} /> : null}
        {loading && !doc ? <Loading label="Running ohmyfave doctor" /> : null}
        {doc ? (
          <div class="card">
            <strong>Doctor</strong>
            <Check ok={!!st?.binFound} label="ohmyfave" detail={st?.bin ? `${st.bin} (${st.version?.harness ?? '?'})` : 'not found'} />
            <Check ok={doc.git.ok} label="Git" detail={doc.git.detail} />
            <Check ok={doc.pi.matches_pinned} warn label={`Pi ${doc.pi.pinned}`} detail={doc.pi.matches_pinned ? doc.pi.detail : `${doc.pi.detail}. Install with ${st?.platform === 'win32' ? '.\\scripts\\setup-pi.ps1' : './scripts/setup-pi.sh'} to launch Pi interactive agents.`} />
            <Check ok={Boolean(doc.native_agent?.ok ?? st?.nativeAgentFound)} warn label="Native Agent (ohmyfave-agent)" detail={doc.native_agent?.detail ?? (st?.agentBin ? `${st.agentBin}` : 'not found (optional alternative to Pi)')} />
            <Check ok={doc.isolation.verified} warn label="Isolation" detail={`${doc.isolation.kind}: ${doc.isolation.detail}`} />
            <Check ok={doc.store_ok && !!st?.initialized} warn={doc.store_ok} label="Store" detail={st?.initialized ? `SQLite schema v${store?.schemaVersion ?? '?'} in ${st.stateDir}` : 'workspace not initialized (checked against a temporary store)'} />
            <Check ok={doc.credentials_present.llm_api_key} warn label="LLM provider key" detail={doc.credentials_present.llm_api_key ? 'present' : 'not set: model prompting and live planning are unavailable; offline modes still work'} />
            <Check ok={doc.credentials_present.github_token} warn label="GITHUB_TOKEN" detail={doc.credentials_present.github_token ? 'present' : 'not set: GitHub sync runs against the mock adapter'} />
            <div class="grid-4">
              <Kv label="Roles">{doc.roles_loaded}</Kv>
              <Kv label="Workflows">{doc.workflow_count}</Kv>
              <Kv label="MCP servers">{doc.mcp_servers}</Kv>
              <Kv label="Skills">{doc.skills_loaded}</Kv>
              <Kv label="Runtime mode">{doc.runtime_mode}</Kv>
              <Kv label="Workflows mode">{doc.workflows_mode}</Kv>
              <Kv label="Network">{doc.live_network_mode}</Kv>
            </div>
            {!st?.initialized ? (
              <button class="btn primary" onClick={() => void initWorkspace()}>
                <Icon name="rocket" /> Initialize workspace
              </button>
            ) : null}
            <CliLine cli="ohmyfave doctor --skills-dir=./skills" />
          </div>
        ) : null}
        {store?.initialized ? (
          <div class="card">
            <strong>Store</strong>
            <div class="grid-4">
              {Object.entries(store.counts).map(([k, v]) => (
                <Kv key={k} label={humanize(k)}>
                  {v}
                </Kv>
              ))}
            </div>
            <div class="muted small">Projects: {store.projects.map((p) => `${p.id} (${p.repoPath})`).join(', ')}</div>
          </div>
        ) : null}
        <div class="card">
          <div class="row gap">
            <strong>Policy audit trail</strong>
            <span class="muted small">Every gateway decision, newest first</span>
          </div>
          {audit?.toolEvents.length ? <ToolEventsTable events={audit.toolEvents} /> : <div class="muted small">No tool calls recorded yet.</div>}
        </div>
        {audit && (audit.sessions.length || audit.leases.length || audit.gates.length || audit.customRoles.length) ? (
          <div class="card">
            <strong>Sessions, leases and gates</strong>
            <div class="grid-4">
              <Kv label="Agent sessions">{audit.sessions.length}</Kv>
              <Kv label="Write leases">{audit.leases.filter((l) => !l.released_at).length} active</Kv>
              <Kv label="Gate results">{audit.gates.length}</Kv>
              <Kv label="Custom roles">{audit.customRoles.length}</Kv>
            </div>
          </div>
        ) : null}
        <div class="card">
          <div class="row gap wrap">
            <strong>TUI read model</strong>
            <span class="muted small">The same snapshot the terminal UI renders</span>
            <span class="grow" />
            <select value={snapRole} onChange={(e) => setSnapRole(e.currentTarget.value)} aria-label="Role for snapshot">
              <option value="">Default role</option>
              {ROLES.map((r) => (
                <option key={r} value={r}>
                  {ROLE_INFO[r]?.label}
                </option>
              ))}
            </select>
            <button class="btn" onClick={() => void newTerminal('tui').then(() => (surface.value = 'editor'))}>
              <Icon name="dashboard" /> Open interactive TUI
            </button>
          </div>
          {snapLoading && !snapshot ? <Loading /> : <pre class="tui-snapshot">{snapshot}</pre>}
          <CliLine cli={`ohmyfave tui --smoke-render --dir=.${snapRole ? ` --role=${snapRole}` : ''}`} />
        </div>
      </div>
    </div>
  );
}

