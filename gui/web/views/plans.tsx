// Agent Manager > Plans, Templates and GitHub.

import type { JSX } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { approvePlan, generatePlan, instantiateTemplate, startRoleRun, syncToGithub, type PlanSummary } from '../actions.ts';
import { api, q } from '../api.ts';
import { Dag } from '../dag.tsx';
import { openFile, selectedPlan, showManager, status } from '../state.ts';
import { CliLine, copyText, Empty, ErrorBox, humanize, Icon, Loading, RoleChip, shortHash, StateBadge, timeAgo, useApi } from '../ui.tsx';
import { Chips, Kv, ViewHeader } from './common.tsx';

interface PlanTicket {
  id: string;
  title: string;
  role: string;
  priority: string;
  status: string;
  dependencies: string[];
  description: string;
  scope: { read_paths: string[]; write_paths: string[] };
  acceptance_ids: string[];
  requirement_ids: string[];
  contract_refs?: string[];
  deliverables?: string[];
  out_of_scope?: string[];
  verification?: Array<{ acceptance_id: string; kind: string; expected: string }>;
}

interface PlanRevision {
  plan_id: string;
  revision: number;
  digest: string;
  status: string;
  created_at: string;
  requirements: Array<{ id: string; title: string; priority: string; motivation: string; expected_behavior: string; actors: string[]; acceptance_ids: string[] }>;
  acceptance_criteria: Array<{ id: string; description: string; requirement_id: string; verification_kind: string }>;
  tickets: PlanTicket[];
  assumptions: string[];
  exclusions: string[];
  open_decisions: unknown[];
}

function NotInitialized(): JSX.Element {
  return (
    <Empty icon="inbox" title="This folder is not initialized yet">
      <span>Initialize it to create the to-create/ intake folders and the harness store.</span>
      <button class="btn primary" onClick={() => showManager('start')}>
        <Icon name="rocket" /> Getting started
      </button>
    </Empty>
  );
}

function TicketDetail({ t }: { t: PlanTicket }): JSX.Element {
  return (
    <div class="ticket-detail">
      <div class="row gap wrap">
        <code>{t.id}</code>
        <strong>{t.title}</strong>
        <RoleChip role={t.role} />
        <span class="tag">{t.priority}</span>
        <StateBadge state={t.status} kind="ticket" />
      </div>
      <div class="muted">{t.description}</div>
      <div class="grid-2">
        <Kv label="Writes">
          <Chips items={t.scope.write_paths} />
        </Kv>
        <Kv label="Reads">
          <Chips items={t.scope.read_paths} />
        </Kv>
        <Kv label="Depends on">
          <Chips items={t.dependencies} />
        </Kv>
        <Kv label="Requirements">
          <Chips items={[...t.requirement_ids, ...t.acceptance_ids]} />
        </Kv>
        {t.deliverables?.length ? (
          <Kv label="Deliverables">
            <Chips items={t.deliverables} />
          </Kv>
        ) : null}
        {t.out_of_scope?.length ? (
          <Kv label="Out of scope">
            <Chips items={t.out_of_scope} />
          </Kv>
        ) : null}
      </div>
      {t.verification?.length ? (
        <table class="table">
          <thead>
            <tr>
              <th>AC</th>
              <th>Kind</th>
              <th>Verified by</th>
            </tr>
          </thead>
          <tbody>
            {t.verification.map((v) => (
              <tr key={v.acceptance_id + v.expected}>
                <td>{v.acceptance_id}</td>
                <td>{v.kind}</td>
                <td>
                  <code>{v.expected}</code>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
    </div>
  );
}

function GeneratedFiles({ planId }: { planId: string }): JSX.Element | null {
  const [files, setFiles] = useState<string[]>([]);
  useEffect(() => {
    void api.get<{ entries: Array<{ path: string; type: string }> }>(`/api/fs/list${q({ path: `to-create/generated/${planId}` })}`).then((r) => {
      setFiles(r.ok && r.data ? r.data.entries.filter((e) => e.type === 'file').map((e) => e.path) : []);
    });
  }, [planId]);
  if (!files.length) return null;
  return (
    <div class="artifact-list">
      {files.map((p) => (
        <button key={p} class="artifact" onClick={() => openFile(p)} title={p}>
          <Icon name={/\.(md)$/i.test(p) ? 'markdown' : /\.json$/.test(p) ? 'json' : /\.csv$/.test(p) ? 'table' : 'file'} />
          <span>{p.split('/').pop()}</span>
        </button>
      ))}
    </div>
  );
}

function PlanDetail({ planId, revision, plans }: { planId: string; revision: number; plans: PlanSummary[] }): JSX.Element {
  const { data, error, loading } = useApi<{ plan: PlanRevision; ticketStatuses: Record<string, string> }>(`/api/plans/${encodeURIComponent(planId)}${q({ revision })}`);
  const [tab, setTab] = useState<'dag' | 'tickets' | 'requirements' | 'acceptance' | 'notes' | 'files'>('dag');
  const [ticket, setTicket] = useState<string | null>(null);
  if (error) return <ErrorBox error={error} />;
  if (!data) return loading ? <Loading /> : <Empty icon="list-tree" title="Plan not found" />;
  const { plan, ticketStatuses } = data;
  const tickets = plan.tickets.map((t) => ({ ...t, status: ticketStatuses[t.id] ?? t.status }));
  const selectedTicket = tickets.find((t) => t.id === ticket) ?? null;
  const tabs: Array<[typeof tab, string, number?]> = [
    ['dag', 'Ticket DAG'],
    ['tickets', 'Tickets', tickets.length],
    ['requirements', 'Requirements', plan.requirements.length],
    ['acceptance', 'Acceptance', plan.acceptance_criteria.length],
    ['notes', 'Assumptions', plan.assumptions.length + plan.exclusions.length + plan.open_decisions.length],
    ['files', 'Generated files'],
  ];
  return (
    <div class="inspector">
      <div class="inspector-head">
        <div class="row gap wrap">
          <strong class="big">{plan.plan_id}</strong>
          <span class="tag">rev {plan.revision}</span>
          <StateBadge state={plan.status} kind="plan" />
          <span class="muted small">created {timeAgo(plan.created_at)}</span>
        </div>
        <div class="row gap muted small">
          <span>digest</span>
          <code title={plan.digest}>{shortHash(plan.digest, 20)}</code>
          <button class="icon-btn" title="Copy digest" aria-label="Copy digest" onClick={() => copyText(plan.digest, 'Digest copied')}>
            <Icon name="copy" />
          </button>
        </div>
      </div>
      <div class="row gap wrap">
        {plan.status === 'draft' ? (
          <button class="btn primary" onClick={() => void approvePlan({ planId: plan.plan_id, revision: plan.revision, digest: plan.digest, ticketCount: tickets.length })}>
            <Icon name="check" /> Approve plan
          </button>
        ) : null}
        {plan.status === 'approved' ? (
          <>
            <button class="btn primary" onClick={() => void startRoleRun(plans, tickets[0]?.role)}>
              <Icon name="play" /> Start role run
            </button>
            <button class="btn" onClick={() => ((selectedPlan.value = { planId: plan.plan_id, revision: plan.revision }), showManager('github'))}>
              <Icon name="github" /> GitHub preview
            </button>
          </>
        ) : null}
      </div>
      {plan.status === 'draft' ? (
        <div class="hint">
          <Icon name="info" /> Draft plans cannot run. Review the tickets, then approve this exact revision. Specialists only work against approved tickets.
        </div>
      ) : null}
      <CliLine cli={`ohmyfave plan review ${plan.plan_id} --revision=${plan.revision}`} />
      <div class="tabs-inline">
        {tabs.map(([id, label, n]) => (
          <button key={id} class={tab === id ? 'on' : ''} onClick={() => setTab(id)}>
            {label}
            {n !== undefined ? <span class="muted"> {n}</span> : null}
          </button>
        ))}
      </div>
      {tab === 'dag' ? (
        <>
          <Dag
            nodes={tickets.map((t) => ({ id: t.id, label: t.title, role: t.role, status: t.status, sub: t.priority, deps: t.dependencies }))}
            selected={ticket}
            onSelect={(id) => setTicket(id === ticket ? null : id)}
            statusKind="ticket"
          />
          {selectedTicket ? <TicketDetail t={selectedTicket} /> : <div class="muted small">Click a ticket to see its scope and verification.</div>}
        </>
      ) : null}
      {tab === 'tickets' ? tickets.map((t) => <TicketDetail key={t.id} t={t} />) : null}
      {tab === 'requirements' ? (
        <table class="table">
          <thead>
            <tr>
              <th>ID</th>
              <th>Requirement</th>
              <th>Priority</th>
              <th>Expected behavior</th>
              <th>AC</th>
            </tr>
          </thead>
          <tbody>
            {plan.requirements.map((r) => (
              <tr key={r.id}>
                <td>
                  <code>{r.id}</code>
                </td>
                <td>
                  <strong>{r.title}</strong>
                  <div class="muted small">{r.motivation}</div>
                </td>
                <td>{r.priority}</td>
                <td>{r.expected_behavior}</td>
                <td>{r.acceptance_ids.join(', ')}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
      {tab === 'acceptance' ? (
        <table class="table">
          <thead>
            <tr>
              <th>ID</th>
              <th>Requirement</th>
              <th>Kind</th>
              <th>Criterion</th>
            </tr>
          </thead>
          <tbody>
            {plan.acceptance_criteria.map((a) => (
              <tr key={a.id}>
                <td>
                  <code>{a.id}</code>
                </td>
                <td>{a.requirement_id}</td>
                <td>{a.verification_kind}</td>
                <td>{a.description}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
      {tab === 'notes' ? (
        <div class="notes">
          <div class="section-title">Assumptions</div>
          <ul>{plan.assumptions.length ? plan.assumptions.map((a) => <li key={a}>{a}</li>) : <li class="muted">none</li>}</ul>
          <div class="section-title">Exclusions</div>
          <ul>{plan.exclusions.length ? plan.exclusions.map((a) => <li key={a}>{a}</li>) : <li class="muted">none</li>}</ul>
          <div class="section-title">Open decisions</div>
          <ul>{plan.open_decisions.length ? plan.open_decisions.map((a, i) => <li key={i}>{typeof a === 'string' ? a : JSON.stringify(a)}</li>) : <li class="muted">none</li>}</ul>
        </div>
      ) : null}
      {tab === 'files' ? <GeneratedFiles planId={plan.plan_id} /> : null}
    </div>
  );
}

export function PlansView(): JSX.Element {
  const { data, error, loading, reload } = useApi<PlanSummary[]>('/api/plans');
  const initialized = status.value?.initialized;
  const plans = data ?? [];
  const sel = selectedPlan.value && plans.some((p) => p.planId === selectedPlan.value!.planId && p.revision === selectedPlan.value!.revision) ? selectedPlan.value : plans[0] ? { planId: plans[0].planId, revision: plans[0].revision } : null;
  return (
    <div class="view">
      <ViewHeader icon="list-tree" title="Plans" subtitle="Project Manager output: requirements, acceptance criteria and a ticket DAG. Plans are immutable once approved.">
        <button class="btn primary" disabled={!initialized} onClick={() => void generatePlan()}>
          <Icon name="sparkle" /> Generate from to-create/
        </button>
        <button class="btn" disabled={!initialized} onClick={() => showManager('templates')}>
          <Icon name="library" /> From template
        </button>
      </ViewHeader>
      {initialized === false ? (
        <NotInitialized />
      ) : (
        <div class="split">
          <div class="split-list">
            {error ? <ErrorBox error={error} onRetry={reload} /> : null}
            {loading && !data ? <Loading /> : null}
            {data && plans.length === 0 ? (
              <Empty icon="list-tree" title="No plans yet">
                Add a request under to-create/requests/, then generate a plan, or start from a template.
              </Empty>
            ) : null}
            {plans.map((p) => (
              <div
                key={`${p.planId}:${p.revision}`}
                class={`list-item ${sel?.planId === p.planId && sel.revision === p.revision ? 'active' : ''}`}
                onClick={() => (selectedPlan.value = { planId: p.planId, revision: p.revision })}
              >
                <div class="row gap">
                  <strong class="ellipsis">{p.planId}</strong>
                  <span class="muted small">rev {p.revision}</span>
                  <span class="grow" />
                  <StateBadge state={p.status} kind="plan" />
                </div>
                <div class="row gap muted small">
                  <span>{p.ticketCount} tickets</span>
                  <span>{p.requirementCount} req</span>
                  <span>{p.acceptanceCount} AC</span>
                  <span class="grow" />
                  <span>{timeAgo(p.createdAt)}</span>
                </div>
                <div class="row gap">
                  {[...new Set(p.tickets.map((t) => t.role))].map((r) => (
                    <RoleChip key={r} role={r} compact />
                  ))}
                </div>
              </div>
            ))}
          </div>
          <div class="split-detail">{sel ? <PlanDetail key={`${sel.planId}:${sel.revision}`} planId={sel.planId} revision={sel.revision} plans={plans} /> : <Empty icon="inspect" title="Select a plan" />}</div>
        </div>
      )}
    </div>
  );
}

interface Template {
  id: string;
  name: string;
  description: string;
  max_concurrency: number;
  stages: Array<{ id: string; title?: string; role?: string; priority: string; depends_on: string[]; deliverables: string[]; read_paths: string[]; write_paths: string[] }>;
}

export function TemplatesView(): JSX.Element {
  const { data, error } = useApi<Template[]>('/api/templates');
  const initialized = status.value?.initialized;
  return (
    <div class="view">
      <ViewHeader icon="library" title="Templates" subtitle="Validated workflow DAG templates. Instantiating one creates a draft plan you review and approve." />
      {error ? <ErrorBox error={error} /> : null}
      {!data && !error ? <Loading /> : null}
      <div class="scroll-pad">
        {initialized === false ? (
          <div class="hint warn">
            <Icon name="warning" /> Initialize the workspace before instantiating a template.
          </div>
        ) : null}
        {(data ?? []).map((t) => (
          <div key={t.id} class="card">
            <div class="row gap wrap">
              <strong class="big">{t.name}</strong>
              <code class="muted">{t.id}</code>
              <span class="tag">{t.stages.length} stages</span>
              <span class="tag">max {t.max_concurrency} in parallel</span>
              <span class="grow" />
              <button class="btn primary" disabled={!initialized} onClick={() => void instantiateTemplate(t)}>
                <Icon name="add" /> Use template
              </button>
            </div>
            <div class="muted">{t.description}</div>
            <Dag nodes={t.stages.map((s) => ({ id: s.id, label: s.title ?? humanize(s.id), role: s.role ?? null, sub: s.priority, deps: s.depends_on }))} />
            <table class="table">
              <thead>
                <tr>
                  <th>Stage</th>
                  <th>Role</th>
                  <th>Writes</th>
                  <th>Deliverables</th>
                </tr>
              </thead>
              <tbody>
                {t.stages.map((s) => (
                  <tr key={s.id}>
                    <td>
                      <code>{s.id}</code>
                    </td>
                    <td>
                      <RoleChip role={s.role ?? null} />
                    </td>
                    <td>
                      <Chips items={s.write_paths} />
                    </td>
                    <td>{s.deliverables.join('; ')}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            <CliLine cli={`ohmyfave templates instantiate ${t.id} --title='…' --plan-id=plan-${t.id} --dir=.`} />
          </div>
        ))}
      </div>
    </div>
  );
}

interface SyncPreview {
  dry_run: boolean;
  plan_id: string;
  conflicts: string[];
  previews: Array<{ action: string; ticket_id: string; title: string; labels: string[]; project_fields: Array<[string, string]> }>;
  synced_issues?: Array<[string, number]>;
}

export function GithubView(): JSX.Element {
  const { data: plansData } = useApi<PlanSummary[]>('/api/plans');
  const { data: doctor } = useApi<{ credentials_present?: { github_token?: boolean } }>('/api/harness/doctor');
  const { data: audit } = useApi<{ outbox: Array<Record<string, unknown>>; githubMappings: Array<Record<string, unknown>> }>('/api/audit');
  const approved = (plansData ?? []).filter((p) => p.status === 'approved');
  const initial = selectedPlan.value && approved.find((p) => p.planId === selectedPlan.value!.planId) ? selectedPlan.value.planId : approved[0]?.planId ?? '';
  const [planId, setPlanId] = useState(initial);
  const [preview, setPreview] = useState<{ data?: SyncPreview; error?: string; cli?: string } | null>(null);
  const [result, setResult] = useState<SyncPreview | null>(null);
  const [live, setLive] = useState(false);
  const plan = approved.find((p) => p.planId === (planId || initial));
  const token = doctor?.credentials_present?.github_token === true;

  useEffect(() => {
    if (!plan) return;
    setResult(null);
    void api.post<SyncPreview>('/api/github/preview', { planId: plan.planId, revision: plan.revision }).then((r) => {
      setPreview(r.ok ? { data: r.data, cli: r.cli } : { error: r.error, cli: r.cli });
    });
  }, [plan?.planId, plan?.revision]);

  return (
    <div class="view">
      <ViewHeader icon="github" title="GitHub" subtitle="Publish approved tickets as GitHub issues and Projects v2 items through the durable outbox. Every sync needs a fresh single-use approval bound to the plan digest." />
      <div class="scroll-pad">
        <div class="card">
          <div class="row gap wrap">
            <label class="field grow">
              <span>Approved plan</span>
              <select value={plan?.planId ?? ''} onChange={(e) => setPlanId(e.currentTarget.value)}>
                {approved.length === 0 ? <option value="">No approved plans</option> : null}
                {approved.map((p) => (
                  <option key={p.planId} value={p.planId}>
                    {p.planId} rev {p.revision} ({p.ticketCount} tickets)
                  </option>
                ))}
              </select>
            </label>
            <label class="check" title={token ? 'GITHUB_TOKEN is set' : 'Set GITHUB_TOKEN in the environment that starts the GUI to enable live sync'}>
              <input type="checkbox" checked={live} disabled={!token} onChange={(e) => setLive(e.currentTarget.checked)} />
              Live GitHub {token ? '' : '(GITHUB_TOKEN not set)'}
            </label>
            <button class={`btn ${live ? 'danger' : 'primary'}`} disabled={!plan} onClick={() => plan && void syncToGithub(plan, live).then((d) => d && setResult(d as SyncPreview))}>
              <Icon name="cloud-upload" /> {live ? 'Approve and sync to GitHub' : 'Approve and run mock sync'}
            </button>
          </div>
          {approved.length === 0 ? <div class="hint">Approve a plan first. Only approved revisions can be published.</div> : null}
        </div>
        {preview?.error ? <ErrorBox error={preview.error} /> : null}
        {preview?.data ? (
          <div class="card">
            <div class="row gap">
              <strong>Dry run</strong>
              <span class="tag tone-ok">0 remote changes</span>
              <span class="muted small">{preview.data.previews.length} items</span>
            </div>
            <CliLine cli={preview.cli} />
            {preview.data.conflicts.length ? (
              <div class="hint warn">
                <Icon name="warning" /> Conflicts: {preview.data.conflicts.join('; ')}
              </div>
            ) : null}
            <table class="table">
              <thead>
                <tr>
                  <th>Ticket</th>
                  <th>Issue title</th>
                  <th>Action</th>
                  <th>Labels</th>
                  <th>Project fields</th>
                </tr>
              </thead>
              <tbody>
                {preview.data.previews.map((p) => (
                  <tr key={p.ticket_id}>
                    <td>
                      <code>{p.ticket_id}</code>
                    </td>
                    <td>{p.title}</td>
                    <td>{humanize(p.action)}</td>
                    <td>
                      <Chips items={p.labels} />
                    </td>
                    <td class="small">{p.project_fields.map(([k, v]) => `${k}: ${v}`).join(' · ')}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
        {result ? (
          <div class="card">
            <strong>Last sync</strong>
            <table class="table">
              <thead>
                <tr>
                  <th>Ticket</th>
                  <th>Issue</th>
                </tr>
              </thead>
              <tbody>
                {(result.synced_issues ?? []).map(([t, n]) => (
                  <tr key={t}>
                    <td>{t}</td>
                    <td>#{n}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
        {audit?.githubMappings.length || audit?.outbox.length ? (
          <div class="card">
            <strong>Outbox and mappings</strong>
            <table class="table">
              <thead>
                <tr>
                  <th>Ticket</th>
                  <th>Issue</th>
                  <th>Synced revision</th>
                  <th>Updated</th>
                </tr>
              </thead>
              <tbody>
                {audit.githubMappings.map((m) => (
                  <tr key={String(m.ticket_id)}>
                    <td>{String(m.ticket_id)}</td>
                    <td>#{String(m.issue_number)}</td>
                    <td>{String(m.last_synced_revision)}</td>
                    <td>{timeAgo(String(m.updated_at))}</td>
                  </tr>
                ))}
                {audit.outbox.map((o) => (
                  <tr key={String(o.id)}>
                    <td>{String(o.ticket_id)}</td>
                    <td>{String(o.kind)}</td>
                    <td>
                      <StateBadge state={String(o.status)} kind="outbox" />
                    </td>
                    <td>{o.last_error ? String(o.last_error) : timeAgo(String(o.updated_at))}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
      </div>
    </div>
  );
}
