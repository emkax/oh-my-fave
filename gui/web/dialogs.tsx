// Modal dialogs and toast notifications.

import type { JSX } from 'preact';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, q } from './api.ts';
import { relativeSkillPath, sendAgentCommand, SLASH_COMMANDS, type SkillSummary } from './commands.ts';
import { newTerminal } from './panel.tsx';
import {
  bumpState,
  confirmRequest,
  dismiss,
  launcherCommand,
  notify,
  openFile,
  paletteOpen,
  promptRequest,
  refreshStatus,
  ROLE_INFO,
  ROLES,
  selectedRole,
  settingsOpen,
  showManager,
  status,
  surface,
  toasts,
  workflowsTab,
} from './state.ts';
import { CliLine, copyText, Icon } from './ui.tsx';

function useEscape(onEscape: () => void): void {
  useEffect(() => {
    const h = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        onEscape();
      }
    };
    window.addEventListener('keydown', h, true);
    return () => window.removeEventListener('keydown', h, true);
  }, [onEscape]);
}

function ConfirmDialog(): JSX.Element | null {
  const req = confirmRequest.value;
  const [typed, setTyped] = useState('');
  const btn = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    setTyped('');
    if (req && !req.typeToConfirm) setTimeout(() => btn.current?.focus(), 0);
  }, [req]);
  const close = (ok: boolean): void => {
    req?.resolve(ok);
    confirmRequest.value = null;
  };
  useEscape(() => req && close(false));
  if (!req) return null;
  const blocked = req.typeToConfirm !== undefined && typed !== req.typeToConfirm;
  return (
    <div class="modal-backdrop" onClick={() => close(false)}>
      <div class="modal" role="alertdialog" aria-modal="true" aria-labelledby="confirm-title" onClick={(e) => e.stopPropagation()}>
        <div class="modal-title" id="confirm-title">
          <Icon name={req.danger ? 'warning' : 'shield'} class={req.danger ? 'tone-bad-fg' : 'tone-wait-fg'} />
          {req.title}
        </div>
        <div class="modal-body">
          <p>{req.body}</p>
          {req.facts?.length ? (
            <dl class="facts">
              {req.facts.map(([k, v]) => (
                <div key={k}>
                  <dt>{k}</dt>
                  <dd>
                    <code>{v}</code>
                    <button class="icon-btn" title="Copy" aria-label={`Copy ${k}`} onClick={() => copyText(v)}>
                      <Icon name="copy" />
                    </button>
                  </dd>
                </div>
              ))}
            </dl>
          ) : null}
          <CliLine cli={req.cli} />
          {req.typeToConfirm !== undefined ? (
            <label class="field">
              <span>
                Type <code>{req.typeToConfirm}</code> to confirm
              </span>
              <input autoFocus value={typed} onInput={(e) => setTyped(e.currentTarget.value)} onKeyDown={(e) => e.key === 'Enter' && !blocked && close(true)} />
            </label>
          ) : null}
        </div>
        <div class="modal-actions">
          <button class="btn" onClick={() => close(false)}>
            Cancel
          </button>
          <button ref={btn} class={`btn ${req.danger ? 'danger' : 'primary'}`} disabled={blocked} onClick={() => close(true)}>
            {req.confirmLabel}
          </button>
        </div>
      </div>
    </div>
  );
}

function PromptDialog(): JSX.Element | null {
  const req = promptRequest.value;
  const [values, setValues] = useState<Record<string, string>>({});
  useEffect(() => {
    if (!req) return;
    setValues(Object.fromEntries(req.fields.map((f) => [f.name, f.value ?? f.options?.[0]?.value ?? ''])));
  }, [req]);
  const close = (v: Record<string, string> | null): void => {
    req?.resolve(v);
    promptRequest.value = null;
  };
  useEscape(() => req && close(null));
  if (!req) return null;
  const problems = req.fields
    .map((f) => {
      const v = values[f.name] ?? '';
      if (f.required && !v.trim()) return `${f.label} is required`;
      if (f.pattern && v && !f.pattern.test(v)) return f.patternHint ?? `${f.label} is not valid`;
      return null;
    })
    .filter((p): p is string => p !== null);
  const submit = (): void => {
    if (problems.length === 0) close(values);
  };
  return (
    <div class="modal-backdrop" onClick={() => close(null)}>
      <div role="dialog" aria-modal="true" aria-labelledby="prompt-title" class="modal-frame" onClick={(e) => e.stopPropagation()}>
      <form
        class="modal"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <div class="modal-title" id="prompt-title">
          {req.title}
        </div>
        <div class="modal-body">
          {req.body ? <p>{req.body}</p> : null}
          {req.fields.map((f, i) => (
            <label class="field" key={f.name}>
              <span>{f.label}</span>
              {f.options ? (
                <select value={values[f.name] ?? ''} onChange={(e) => setValues({ ...values, [f.name]: e.currentTarget.value })} autoFocus={i === 0}>
                  {f.options.map((o) => (
                    <option key={o.value} value={o.value}>
                      {o.label}
                    </option>
                  ))}
                </select>
              ) : f.multiline ? (
                <textarea rows={6} value={values[f.name] ?? ''} placeholder={f.placeholder} onInput={(e) => setValues({ ...values, [f.name]: e.currentTarget.value })} autoFocus={i === 0} />
              ) : (
                <input value={values[f.name] ?? ''} placeholder={f.placeholder} onInput={(e) => setValues({ ...values, [f.name]: e.currentTarget.value })} autoFocus={i === 0} />
              )}
              {f.hint ? <small class="muted">{f.hint}</small> : null}
            </label>
          ))}
          {req.cli ? <CliLine cli={req.cli(values)} /> : null}
          {problems.length && Object.keys(values).length ? <div class="hint warn">{problems[0]}</div> : null}
        </div>
        <div class="modal-actions">
          <button type="button" class="btn" onClick={() => close(null)}>
            Cancel
          </button>
          <button type="submit" class="btn primary" disabled={problems.length > 0}>
            {req.submitLabel}
          </button>
        </div>
      </form>
      </div>
    </div>
  );
}

function Toasts(): JSX.Element {
  const icon = { info: 'info', success: 'pass-filled', error: 'error', warning: 'warning' } as const;
  return (
    <div class="toasts" role="status" aria-live="polite">
      {toasts.value.map((t) => (
        <div key={t.id} class={`toast toast-${t.kind}`}>
          <Icon name={icon[t.kind]} />
          <div class="grow">
            <div class="toast-title">{t.title}</div>
            {t.detail ? <div class="toast-detail">{t.detail}</div> : null}
            {t.cli ? (
              <code class="toast-cli" title="Equivalent command" onClick={() => copyText(t.cli!, 'Command copied')}>
                {t.cli}
              </code>
            ) : null}
          </div>
          <button class="icon-btn" aria-label="Dismiss" onClick={() => dismiss(t.id)}>
            <Icon name="close" />
          </button>
        </div>
      ))}
    </div>
  );
}

function SettingsDialog(): JSX.Element | null {
  const open = settingsOpen.value;
  const st = status.value;
  const [workspace, setWorkspace] = useState('');
  const [project, setProject] = useState('proj-local');
  const [runtimeMode, setRuntimeMode] = useState('');
  const [workflowsMode, setWorkflowsMode] = useState('');
  const [agentBackend, setAgentBackend] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setWorkspace(st?.workspace ?? '');
    setProject(st?.settings.project ?? 'proj-local');
    setRuntimeMode(st?.settings.runtimeMode ?? '');
    setWorkflowsMode(st?.settings.workflowsMode ?? '');
    setAgentBackend(st?.settings.agentBackend ?? '');
    setError(null);
  }, [open, st]);

  const close = (): void => {
    settingsOpen.value = false;
  };
  useEscape(() => open && close());
  if (!open) return null;

  const canBrowse = typeof window !== 'undefined' && typeof window.ohmyfaveDesktop?.pickFolder === 'function';

  const pickFolder = async (): Promise<void> => {
    const picked = await window.ohmyfaveDesktop?.pickFolder();
    if (picked) setWorkspace(picked);
  };

  const save = async (e: Event): Promise<void> => {
    e.preventDefault();
    setSaving(true);
    setError(null);
    try {
      if (workspace.trim() && workspace.trim() !== st?.workspace) {
        const wsRes = await api.post('/api/workspace/open', { path: workspace.trim() });
        if (!wsRes.ok) {
          setError(wsRes.error ?? 'Failed to open workspace');
          return;
        }
      }
      const settingsRes = await api.post('/api/settings', {
        project: project.trim() || 'proj-local',
        runtimeMode: runtimeMode || null,
        workflowsMode: workflowsMode || null,
        agentBackend: agentBackend || null,
      });
      if (!settingsRes.ok) {
        setError(settingsRes.error ?? 'Failed to save settings');
        return;
      }
      await refreshStatus();
      bumpState();
      notify('success', 'Settings updated');
      close();
    } finally {
      setSaving(false);
    }
  };

  return (
    <div class="modal-backdrop" onClick={close}>
      <div role="dialog" aria-modal="true" aria-labelledby="settings-title" class="modal-frame" onClick={(e) => e.stopPropagation()}>
        <form class="modal" onSubmit={(e) => void save(e)}>
          <div class="modal-title" id="settings-title">
            <Icon name="settings-gear" />
            Workspace & Runtime Settings
          </div>
          <div class="modal-body">
            <label class="field">
              <span>Workspace Folder</span>
              <div class="row gap">
                <input class="grow" value={workspace} onInput={(e) => setWorkspace(e.currentTarget.value)} />
                {canBrowse ? (
                  <button type="button" class="btn" onClick={() => void pickFolder()}>
                    Browse…
                  </button>
                ) : null}
              </div>
              {st?.settings.recentWorkspaces.length ? (
                <small class="muted">Recent: {st.settings.recentWorkspaces.slice(0, 3).join(', ')}</small>
              ) : null}
            </label>
            <label class="field">
              <span>Project ID</span>
              <input value={project} onInput={(e) => setProject(e.currentTarget.value)} />
            </label>
            <label class="field">
              <span>Interactive Agent Backend</span>
              <select value={agentBackend} onChange={(e) => setAgentBackend(e.currentTarget.value)}>
                <option value="">
                  Default (Native Rust Agent — {st?.nativeAgentFound ? 'ohmyfave-agent detected' : 'ohmyfave-agent'})
                </option>
                <option value="pi">Pi CLI (0.85.1 guarded isolation)</option>
                <option value="native">
                  Native Rust Agent ({st?.nativeAgentFound ? 'ohmyfave-agent detected' : 'ohmyfave-agent not found'})
                </option>
              </select>
            </label>
            <label class="field">
              <span>Pi Runtime Mode</span>
              <select value={runtimeMode} onChange={(e) => setRuntimeMode(e.currentTarget.value)}>
                <option value="">Default (specialized)</option>
                <option value="specialized">specialized</option>
                <option value="legacy-rpc">legacy-rpc</option>
              </select>
            </label>
            <label class="field">
              <span>Bundled Workflows</span>
              <select value={workflowsMode} onChange={(e) => setWorkflowsMode(e.currentTarget.value)}>
                <option value="">Default (enabled)</option>
                <option value="enabled">enabled</option>
                <option value="disabled">disabled</option>
              </select>
            </label>
            {error ? <div class="hint warn">{error}</div> : null}
          </div>
          <div class="modal-actions">
            <button type="button" class="btn" onClick={close}>
              Cancel
            </button>
            <button type="submit" class="btn primary" disabled={saving}>
              {saving ? 'Saving…' : 'Save'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}

type PaletteTab = 'all' | 'commands' | 'skills' | 'workflows' | 'files';

interface PaletteWorkflowDef {
  command: string;
  wf_id: string;
  summary: string;
  eligible_roles: string[];
}

interface PaletteEntry {
  id: string;
  kind: 'command' | 'skill' | 'workflow' | 'file' | 'role' | 'action';
  icon: string;
  title: string;
  desc: string;
  badge?: string;
  search: string;
  skillPath?: string | null;
  run: () => void;
}

const PALETTE_TABS: Array<[PaletteTab, string]> = [
  ['all', 'All'],
  ['commands', '/ Commands'],
  ['skills', 'Skills'],
  ['workflows', 'Workflows'],
  ['files', 'Files'],
];

function CommandPalette(): JSX.Element | null {
  const open = paletteOpen.value;
  const [tab, setTab] = useState<PaletteTab>('all');
  const [query, setQuery] = useState('');
  const [allRoles, setAllRoles] = useState(false);
  const [active, setActive] = useState(0);
  const [skills, setSkills] = useState<SkillSummary[]>([]);
  const [workflows, setWorkflows] = useState<PaletteWorkflowDef[]>([]);
  const [files, setFiles] = useState<string[]>([]);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const role = selectedRole.value;
  const ws = status.value?.workspace ?? '';

  useEffect(() => {
    if (!open) return;
    setTab(open);
    setQuery('');
    setActive(0);
    setTimeout(() => inputRef.current?.focus(), 0);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    let live = true;
    const skillUrl = allRoles ? '/api/skills' : `/api/skills${q({ role })}`;
    void api.get<SkillSummary[]>(skillUrl).then((r) => {
      if (live && r.ok && Array.isArray(r.data)) setSkills(r.data);
    });
    return () => {
      live = false;
    };
  }, [open, role, allRoles]);

  useEffect(() => {
    if (!open) return;
    let live = true;
    void api.get<{ workflows?: PaletteWorkflowDef[] }>('/api/workflows').then((r) => {
      if (live && r.ok && Array.isArray(r.data?.workflows)) setWorkflows(r.data!.workflows!);
    });
    void api.get<{ files?: string[] }>('/api/fs/files').then((r) => {
      if (live && r.ok && Array.isArray(r.data?.files)) setFiles(r.data!.files!);
    });
    return () => {
      live = false;
    };
  }, [open]);

  const close = (): void => {
    paletteOpen.value = null;
  };

  useEscape(() => open && close());

  const entries = useMemo<PaletteEntry[]>(() => {
    if (!open) return [];
    const raw = query.trim();
    const lower = raw.toLowerCase();
    let effectiveTab: PaletteTab = tab;
    let filterText = lower;
    let onlyRoles = false;

    if (lower.startsWith('@')) {
      onlyRoles = true;
      filterText = lower.slice(1).trim();
    } else if (lower.startsWith('#')) {
      effectiveTab = 'skills';
      filterText = lower.slice(1).trim();
    } else if (lower.startsWith('skill:')) {
      effectiveTab = 'skills';
      filterText = lower.slice(6).trim();
    } else if (lower.startsWith('/') && effectiveTab === 'all') {
      effectiveTab = 'commands';
      filterText = lower.slice(1).trim();
    }

    const out: PaletteEntry[] = [];

    if (onlyRoles) {
      for (const r of ROLES) {
        const info = ROLE_INFO[r]!;
        out.push({
          id: `role:${r}`,
          kind: 'role',
          icon: 'hubot',
          title: `@${r}`,
          desc: `${info.label} — ${info.summary}`,
          badge: r === role ? 'active' : 'role',
          search: `${r} ${info.label} ${info.summary}`.toLowerCase(),
          run: () => {
            selectedRole.value = r;
            notify('info', `Active role set to ${info.label}`);
          },
        });
      }
    } else {
      const wantCmds = effectiveTab === 'all' || effectiveTab === 'commands';
      const wantSkills = effectiveTab === 'all' || effectiveTab === 'skills';
      const wantWfs = effectiveTab === 'all' || effectiveTab === 'workflows' || (effectiveTab === 'commands' && raw.startsWith('/'));
      const wantFiles = effectiveTab === 'all' || effectiveTab === 'files';

      if (wantCmds) {
        for (const c of SLASH_COMMANDS) {
          out.push({
            id: `cmd:${c.command}`,
            kind: 'command',
            icon: c.icon,
            title: c.label,
            desc: c.summary,
            badge: c.category,
            search: `${c.command} ${c.summary} ${c.category}`.toLowerCase(),
            run: () => void sendAgentCommand(c.command, { role, execute: c.execute }),
          });
        }
      }

      if (wantSkills) {
        for (const s of skills) {
          const rel = relativeSkillPath(s.skill_dir, ws);
          out.push({
            id: `skill:${s.name}`,
            kind: 'skill',
            icon: 'library',
            title: `/skill:${s.name}`,
            desc: s.description,
            badge: `~${s.estimated_tokens}t`,
            search: `${s.name} ${s.description} ${s.tags.join(' ')}`.toLowerCase(),
            skillPath: rel ? `${rel}/SKILL.md` : null,
            run: () => void sendAgentCommand(`/skill:${s.name}`, { role, execute: true }),
          });
        }
      }

      if (wantWfs) {
        for (const w of workflows) {
          out.push({
            id: `wf:${w.command}`,
            kind: 'workflow',
            icon: 'symbol-event',
            title: `/${w.command}`,
            desc: w.summary,
            badge: w.wf_id,
            search: `${w.command} ${w.wf_id} ${w.summary}`.toLowerCase(),
            run: () => {
              launcherCommand.value = w.command;
              workflowsTab.value = 'catalog';
              showManager('workflows');
            },
          });
        }
      }

      if (effectiveTab === 'all') {
        out.push(
          {
            id: 'act:launch',
            kind: 'action',
            icon: 'hubot',
            title: `Launch ${ROLE_INFO[role]?.label ?? role} agent`,
            desc: 'Open a new native Rust agent terminal for the selected role',
            badge: 'action',
            search: 'launch agent terminal new session'.toLowerCase(),
            run: () => void newTerminal('agent', role),
          },
          {
            id: 'act:surface',
            kind: 'action',
            icon: surface.value === 'editor' ? 'organization' : 'code',
            title: surface.value === 'editor' ? 'Switch to Agent Manager' : 'Switch to Editor',
            desc: 'Toggle between Editor and Agent Manager (Ctrl+Shift+M)',
            badge: 'view',
            search: 'switch toggle editor agent manager view'.toLowerCase(),
            run: () => {
              surface.value = surface.value === 'editor' ? 'manager' : 'editor';
            },
          },
          {
            id: 'act:settings',
            kind: 'action',
            icon: 'settings-gear',
            title: 'Open Settings',
            desc: 'Workspace folder, project ID, and agent backend settings',
            badge: 'settings',
            search: 'settings preferences workspace backend'.toLowerCase(),
            run: () => {
              settingsOpen.value = true;
            },
          },
        );
        for (const r of ROLES) {
          const info = ROLE_INFO[r]!;
          out.push({
            id: `role:${r}`,
            kind: 'role',
            icon: 'account',
            title: `Role: @${r}`,
            desc: info.summary,
            badge: r === role ? 'active' : 'role',
            search: `role ${r} ${info.label} ${info.summary}`.toLowerCase(),
            run: () => {
              selectedRole.value = r;
              notify('info', `Active role set to ${info.label}`);
            },
          });
        }
      }

      if (wantFiles) {
        const limit = effectiveTab === 'files' ? 80 : 30;
        const matched = filterText
          ? files.filter((f) => f.toLowerCase().includes(filterText)).slice(0, limit)
          : files.slice(0, effectiveTab === 'files' ? 50 : 12);
        for (const f of matched) {
          out.push({
            id: `file:${f}`,
            kind: 'file',
            icon: 'file',
            title: f.split('/').pop() ?? f,
            desc: f,
            badge: 'file',
            search: f.toLowerCase(),
            run: () => openFile(f),
          });
        }
      }
    }

    const filtered = filterText
      ? out.filter((e) => e.search.includes(filterText) || e.title.toLowerCase().includes(filterText))
      : out;
    return filtered.slice(0, 80);
  }, [open, tab, query, role, skills, workflows, files, ws]);

  useEffect(() => {
    setActive(0);
  }, [tab, query]);

  useEffect(() => {
    const el = listRef.current?.querySelector('.palette-row.on');
    if (el && 'scrollIntoView' in el) el.scrollIntoView({ block: 'nearest' });
  }, [active]);

  if (!open) return null;

  const onKeyDown = (e: KeyboardEvent): void => {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setActive((i) => (entries.length ? (i + 1) % entries.length : 0));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setActive((i) => (entries.length ? (i - 1 + entries.length) % entries.length : 0));
    } else if (e.key === 'Tab') {
      e.preventDefault();
      const idx = PALETTE_TABS.findIndex(([id]) => id === tab);
      const next = PALETTE_TABS[(idx + (e.shiftKey ? -1 : 1) + PALETTE_TABS.length) % PALETTE_TABS.length]![0];
      setTab(next);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const target = entries[active];
      if (target) {
        close();
        target.run();
      }
    }
  };

  return (
    <div class="palette-backdrop" onClick={close}>
      <div class="palette" role="dialog" aria-modal="true" aria-label="Command and skill palette" onClick={(e) => e.stopPropagation()}>
        <div class="palette-head">
          <Icon name="search" />
          <input
            ref={inputRef}
            class="palette-input"
            value={query}
            placeholder="Search files, /commands, #skills, @roles…"
            onInput={(e) => setQuery(e.currentTarget.value)}
            onKeyDown={onKeyDown}
            aria-label="Search palette"
          />
          <kbd>Esc</kbd>
        </div>
        <div class="palette-tabs">
          {PALETTE_TABS.map(([id, label]) => (
            <button key={id} class={`palette-tab ${tab === id ? 'on' : ''}`} onClick={() => setTab(id)}>
              {label}
            </button>
          ))}
          <span class="grow" />
          {tab === 'skills' || tab === 'all' ? (
            <button
              class={`palette-tab ${allRoles ? 'on' : ''}`}
              title="Show skills for all roles instead of filtering by the active role"
              onClick={() => setAllRoles((v) => !v)}
            >
              {allRoles ? 'All roles' : ROLE_INFO[role]?.short ?? role}
            </button>
          ) : null}
        </div>
        <div class="palette-list" ref={listRef}>
          {entries.length === 0 ? (
            <div class="muted small pad">No matches found. Try `/login`, `#debug`, or `@back-end`.</div>
          ) : null}
          {entries.map((entry, idx) => (
            <div
              key={entry.id}
              class={`palette-row kind-${entry.kind} ${idx === active ? 'on' : ''}`}
              onMouseEnter={() => setActive(idx)}
              onClick={() => {
                close();
                entry.run();
              }}
            >
              <Icon name={entry.icon} />
              <div class="palette-row-body">
                <div class="palette-row-title">
                  {entry.kind === 'command' || entry.kind === 'skill' || entry.kind === 'workflow' ? (
                    <code>{entry.title}</code>
                  ) : (
                    <strong>{entry.title}</strong>
                  )}
                </div>
                <div class="palette-row-desc">{entry.desc}</div>
              </div>
              {entry.skillPath ? (
                <button
                  class="btn small"
                  title={`Open ${entry.skillPath}`}
                  onClick={(e) => {
                    e.stopPropagation();
                    close();
                    openFile(entry.skillPath!);
                  }}
                >
                  SKILL.md
                </button>
              ) : null}
              {entry.badge ? <span class="palette-cat">{entry.badge}</span> : null}
            </div>
          ))}
        </div>
        <div class="palette-foot">
          <span><kbd>↑↓</kbd> navigate</span>
          <span><kbd>Enter</kbd> run</span>
          <span><kbd>Tab</kbd> category</span>
          <span class="grow" />
          <span><code>/</code> cmd · <code>#</code> skill · <code>@</code> role</span>
        </div>
      </div>
    </div>
  );
}

export function Overlays(): JSX.Element {
  return (
    <>
      <CommandPalette />
      <ConfirmDialog />
      <PromptDialog />
      <SettingsDialog />
      <Toasts />
    </>
  );
}
