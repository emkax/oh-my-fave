// Modal dialogs and toast notifications.

import type { JSX } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { api } from './api.ts';
import { bumpState, confirmRequest, dismiss, notify, promptRequest, refreshStatus, settingsOpen, status, toasts } from './state.ts';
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

export function Overlays(): JSX.Element {
  return (
    <>
      <ConfirmDialog />
      <PromptDialog />
      <SettingsDialog />
      <Toasts />
    </>
  );
}
