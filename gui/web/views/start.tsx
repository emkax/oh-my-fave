// Agent Manager > Getting started: a checklist driven by real workspace
// state, plus a plain-language guide to the OhMyFAVE concepts.

import type { JSX } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { generatePlan, initWorkspace, type PlanSummary } from '../actions.ts';
import { runWorkflow, type WorkflowRun } from '../agent.tsx';
import { api, q } from '../api.ts';
import { newTerminal } from '../panel.tsx';
import { fsVersion, notify, openFile, paletteOpen, selectedRole, showManager, stateVersion, status, surface, workflowsTab } from '../state.ts';
import { CliLine, Icon, useApi } from '../ui.tsx';
import { ViewHeader } from './common.tsx';

interface Step {
  title: string;
  body: string;
  done: boolean;
  cli: string;
  action?: { label: string; run: () => void };
}

function useRequestFiles(): string[] {
  const [files, setFiles] = useState<string[]>([]);
  const sv = stateVersion.value;
  const fv = fsVersion.value;
  useEffect(() => {
    void api.get<{ entries: Array<{ path: string; type: string }> }>(`/api/fs/list${q({ path: 'to-create/requests' })}`).then((r) => {
      setFiles(r.ok && r.data ? r.data.entries.filter((e) => e.type === 'file' && !e.path.endsWith('.gitkeep')).map((e) => e.path) : []);
    });
  }, [sv, fv]);
  return files;
}

async function newRequest(): Promise<void> {
  const path = 'to-create/requests/request.md';
  const r = await api.post('/api/fs/create', { path, kind: 'file' });
  if (!r.ok && r.status !== 409) {
    notify('error', 'Could not create the request file', r.error);
    return;
  }
  if (r.ok) {
    await api.put('/api/fs/write', {
      path,
      content: '# Request\n\nDescribe what you want built, who it is for and how you will know it works.\n\n## Must have\n\n- \n\n## Out of scope\n\n- \n',
    });
  }
  openFile(path);
}

const CONCEPTS: Array<[string, string, string]> = [
  ['code', 'Editor and Agent Manager', 'The Editor is a VS Code-style workspace for reading and changing code. The Agent Manager is mission control: what agents are doing, what is waiting for you, and the evidence they produced. Ctrl+Shift+M switches between them.'],
  ['hubot', 'Roles', 'Eight agents with fixed jobs: Project Manager, Back-end, Front-end, Testing, God Mode, Reviewer, Security and DevOps. Each role has its own tools, write scope and capabilities. God Mode coordinates the others but cannot give itself more power.'],
  ['shield', 'Policy engine', 'Every tool call, file write, command and network request goes through the Rust policy engine and MCP gateway. Rules are deny-by-default, explicit denies always win, and automatic production deployment is always refused.'],
  ['inbox', 'to-create/', 'The intake folder. Put requests in to-create/requests/ and reference material in to-create/examples/. Planning writes its output to to-create/generated/<plan>/.'],
  ['list-tree', 'Plans and tickets', 'A plan holds requirements, acceptance criteria and a DAG of tickets, each with a role and a write scope. Plans start as drafts. Approving freezes that exact revision by its SHA-256 digest; specialists only work against approved tickets.'],
  ['symbol-event', 'Workflows', '15 slash workflows such as /onboard, /plan, /feature, /debug, /review and /release. Each has stages, a mutation class (read only up to approved external) and the roles allowed to run it. They stop at approval gates and ask for input when they need it.'],
  ['check', 'Approvals', 'Decisions only you can make. Approvals are single-use, expire, and are bound to the exact plan digest they were given for. Approvals that claim to come from a model are rejected.'],
  ['history', 'Runs and reports', 'Every run is recorded in SQLite with compare-and-swap revisions, so it can be resumed or cancelled safely after a crash. Reports trace requirement to acceptance criterion to ticket to commit, with secrets redacted.'],
  ['output', 'Artifacts', 'Files produced by workflows (project maps, plans, readiness reports). Open them from a run to review the evidence before you approve the next step.'],
  ['terminal', 'Guarded Pi', 'Interactive agents run the pinned Pi 0.85.1 with its built-in tools, extensions and skills turned off. Tools come only from the per-session gateway. Live model prompting needs a provider API key; everything else works offline.'],
];

const SHORTCUTS: Array<[string, string]> = [
  ['Ctrl+Shift+M', 'Switch Editor / Agent Manager'],
  ['Ctrl+Shift+P', 'Command palette (every action, every workflow)'],
  ['Ctrl+P', 'Go to file'],
  ['Ctrl+`', 'Toggle terminal (Ctrl+Shift+` for a new one)'],
  ['Ctrl+Shift+F', 'Find in files'],
  ['Ctrl+S', 'Save file'],
  ['Ctrl+B / Ctrl+Alt+B', 'Toggle side bar / agent panel'],
  ['Ctrl+,', 'Settings'],
];

export function StartView(): JSX.Element {
  const st = status.value;
  const { data: runs } = useApi<WorkflowRun[]>('/api/workflow-runs');
  const { data: plans } = useApi<PlanSummary[]>('/api/plans');
  const { data: roleRuns } = useApi<Array<{ role: string }>>('/api/runs');
  const requests = useRequestFiles();
  const wf = runs ?? [];
  const pl = plans ?? [];
  const steps: Step[] = [
    {
      title: 'Check the toolchain',
      body: 'Confirms the ohmyfave binary, Git, pinned Pi, the isolation backend and which credentials are present.',
      done: !!st?.binFound,
      cli: 'ohmyfave doctor',
      action: { label: 'Open Health', run: () => showManager('health') },
    },
    {
      title: 'Initialize this folder',
      body: 'Creates to-create/ and the durable store in .harness-state/. Your files are not touched.',
      done: !!st?.initialized,
      cli: 'ohmyfave init --dir=.',
      action: { label: 'Initialize', run: () => void initWorkspace() },
    },
    {
      title: 'Let an agent learn the repository',
      body: '/onboard scans the project read-only and writes PROJECT-CONTEXT.md and a module map other agents reuse.',
      done: wf.some((r) => r.resolved_command === 'onboard' && r.state === 'succeeded'),
      cli: 'ohmyfave workflows run --dir=. --role=god-mode /onboard',
      action: { label: 'Run /onboard', run: () => void runWorkflow('onboard', 'god-mode', '') },
    },
    {
      title: 'Describe what you want',
      body: 'Write a short request in to-create/requests/. Plain language is fine; add examples to to-create/examples/.',
      done: requests.length > 0,
      cli: '$EDITOR to-create/requests/request.md',
      action: { label: requests.length ? 'Open request' : 'Write a request', run: () => (requests[0] ? openFile(requests[0]) : void newRequest()) },
    },
    {
      title: 'Plan it',
      body: 'The Project Manager turns requests into requirements, acceptance criteria and a ticket DAG. You can also start from a template or run /plan with a one-line brief.',
      done: pl.length > 0,
      cli: 'ohmyfave plan --dir=. --plan-id=plan-main --offline-mock',
      action: { label: 'Generate plan', run: () => void generatePlan() },
    },
    {
      title: 'Review and approve the plan',
      body: 'Read the DAG and tickets, then approve the exact revision. Nothing is implemented until you do.',
      done: pl.some((p) => p.status === 'approved'),
      cli: 'ohmyfave plan approve <plan> --revision=1 --digest=<sha256> --confirm-operator',
      action: { label: 'Open Plans', run: () => showManager('plans') },
    },
    {
      title: 'Put specialists to work',
      body: 'Launch a role agent (native Rust agent or guarded Pi, per Settings) or run /feature or /implement. Each role only writes inside its ticket scope.',
      done: (roleRuns ?? []).some((r) => r.role !== 'project-manager') || wf.some((r) => ['feature', 'implement', 'debug', 'refactor'].includes(r.resolved_command)),
      cli: 'ohmyfave workflows run --dir=. --role=god-mode /feature -- "<brief>"',
      action: { label: 'Open Agents', run: () => showManager('agents') },
    },
    {
      title: 'Verify and review',
      body: '/test and /review check the work independently; reports trace every requirement to evidence.',
      done: wf.some((r) => ['test', 'review', 'review-loop'].includes(r.resolved_command)),
      cli: 'ohmyfave workflows run --dir=. --role=testing /test',
      action: { label: 'Workflow catalog', run: () => ((workflowsTab.value = 'catalog'), showManager('workflows')) },
    },
  ];
  const done = steps.filter((s) => s.done).length;
  const next = steps.find((s) => !s.done);
  return (
    <div class="view">
      <ViewHeader icon="rocket" title="Getting started" subtitle="OhMyFAVE is a local control plane for a team of role-scoped coding agents. You decide; agents do scoped work; the Rust core enforces the rules.">
        <button class="btn" onClick={() => (paletteOpen.value = 'commands')}>
          <Icon name="search" /> All commands
        </button>
      </ViewHeader>
      <div class="scroll-pad start">
        <div class="card">
          <div class="row gap">
            <strong>Your progress</strong>
            <span class="muted small">
              {done} of {steps.length} steps
            </span>
            <div class="progress grow">
              <div style={{ width: `${(done / steps.length) * 100}%` }} />
            </div>
          </div>
          <ol class="steps">
            {steps.map((s, i) => (
              <li key={s.title} class={`step ${s.done ? 'done' : ''} ${s === next ? 'next' : ''}`}>
                <span class="step-num">{s.done ? <Icon name="check" /> : i + 1}</span>
                <div class="grow">
                  <strong>{s.title}</strong>
                  <div class="muted small">{s.body}</div>
                  {s === next ? <CliLine cli={s.cli} /> : null}
                </div>
                {s.action ? (
                  <button class={`btn small ${s === next ? 'primary' : ''}`} onClick={s.action.run}>
                    {s.action.label}
                  </button>
                ) : null}
              </li>
            ))}
          </ol>
        </div>
        <div class="section-title">How OhMyFAVE works</div>
        <div class="concepts">
          {CONCEPTS.map(([icon, title, body]) => (
            <div key={title} class="concept">
              <Icon name={icon} class="concept-icon" />
              <div>
                <strong>{title}</strong>
                <p class="muted small">{body}</p>
              </div>
            </div>
          ))}
        </div>
        <div class="grid-2">
          <div class="card">
            <strong>Keyboard</strong>
            <table class="table">
              <tbody>
                {SHORTCUTS.map(([k, v]) => (
                  <tr key={k}>
                    <td class="nowrap">
                      <kbd>{k}</kbd>
                    </td>
                    <td>{v}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <div class="card">
            <strong>Prefer the terminal?</strong>
            <p class="muted small">Every GUI action runs the same ohmyfave command you can type yourself. The command is shown before you confirm and logged in the Output panel. The classic TUI is one click away.</p>
            <div class="row gap wrap">
              <button class="btn" onClick={() => void newTerminal('tui').then(() => (surface.value = 'editor'))}>
                <Icon name="dashboard" /> Open the TUI
              </button>
              <button class="btn" onClick={() => void newTerminal('agent', selectedRole.value).then(() => (surface.value = 'editor'))}>
                <Icon name="hubot" /> Launch an agent
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
