// Small shared components and hooks.

import type { ComponentChildren, CSSProperties, JSX } from 'preact';
import { useEffect, useRef, useState } from 'preact/hooks';
import { load } from './api.ts';
import { notify, ROLE_INFO, stateVersion } from './state.ts';
import { statusInfo, TONE_LABEL, TONES, type StatusKind, type Tone } from './status.ts';

/** Loads JSON from an API path and reloads when harness state changes. */
export function useApi<T>(path: string | null, deps: unknown[] = []): {
  data: T | undefined;
  error: string | undefined;
  loading: boolean;
  reload: () => void;
} {
  const [data, setData] = useState<T | undefined>(undefined);
  const [error, setError] = useState<string | undefined>(undefined);
  const [loading, setLoading] = useState(path !== null);
  const [tick, setTick] = useState(0);
  const version = stateVersion.value;
  useEffect(() => {
    if (path === null) return;
    let live = true;
    setLoading(true);
    load<T>(path)
      .then((d) => {
        if (!live) return;
        setData(d);
        setError(undefined);
      })
      .catch((e: Error) => live && setError(e.message))
      .finally(() => live && setLoading(false));
    return () => {
      live = false;
    };
  }, [path, version, tick, ...deps]);
  return { data, error, loading, reload: () => setTick((t) => t + 1) };
}

export function Icon({ name, class: cls = '', title }: { name: string; class?: string; title?: string }): JSX.Element {
  return <i class={`codicon codicon-${name} ${cls}`} aria-hidden={title ? undefined : 'true'} title={title} />;
}

export { humanize, stateTone } from './status.ts';

/**
 * Status pill: icon + label + tone, with the state's meaning as a tooltip.
 * `kind` selects context-specific meaning (an approved *ticket* is waiting to
 * start; an approved *plan* is done).
 */
export function StateBadge({ state, label, kind }: { state: string | undefined | null; label?: string; kind?: StatusKind }): JSX.Element {
  const s = statusInfo(state, kind);
  return (
    <span class={`badge tone-${s.tone} ${s.known ? '' : 'unknown'}`} title={s.hint} data-state={String(state ?? '')}>
      <Icon name={s.icon} class={s.spin ? 'codicon-modifier-spin' : ''} />
      {label ?? s.label}
    </span>
  );
}

/** Icon-only status, for dense rows; the label is still exposed to assistive tech and as a tooltip. */
export function StatusIcon({ state, kind }: { state: string | undefined | null; kind?: StatusKind }): JSX.Element {
  const s = statusInfo(state, kind);
  return (
    <span class="status-icon" role="img" aria-label={s.label} title={`${s.label}: ${s.hint}`} style={{ color: `var(--${TONE_VAR[s.tone]})` }}>
      <Icon name={s.icon} class={s.spin ? 'codicon-modifier-spin' : ''} />
    </span>
  );
}

const TONE_VAR: Record<Tone, string> = { ok: 'ok', active: 'active', queued: 'queued', attention: 'attention', paused: 'paused', blocked: 'bad', failed: 'bad', off: 'off', idle: 'idle' };

/** CSS color for a tone, for SVG and canvas drawing. */
export function toneVar(t: Tone): string {
  return `var(--${TONE_VAR[t]})`;
}

/** Legend of what the status tones mean. */
export function StatusLegend({ tones = TONES }: { tones?: readonly Tone[] }): JSX.Element {
  return (
    <div class="legend" aria-label="Status legend">
      {tones.map((t) => (
        <span key={t} class="legend-item">
          <span class={`badge tone-${t}`} style={{ height: '18px', padding: '0 6px' }}>
            <Icon name={LEGEND_ICON[t]} />
          </span>
          {TONE_LABEL[t]}
        </span>
      ))}
    </div>
  );
}

const LEGEND_ICON: Record<Tone, string> = {
  ok: 'pass-filled',
  active: 'loading',
  queued: 'clock',
  attention: 'bell-dot',
  paused: 'debug-pause',
  blocked: 'circle-slash',
  failed: 'error',
  off: 'stop-circle',
  idle: 'circle-large-outline',
};

export function RoleChip({ role, compact }: { role: string | undefined | null; compact?: boolean }): JSX.Element | null {
  if (!role) return null;
  const info = ROLE_INFO[role];
  return (
    <span class="role-chip" style={{ '--role': info?.color ?? '#8b93a8' } as CSSProperties} title={info ? `${info.label}: ${info.summary}` : role}>
      <span class="role-dot">{info?.short ?? role.slice(0, 2).toUpperCase()}</span>
      {compact ? <span class="sr-only">{info?.label ?? role}</span> : <span>{info?.label ?? role}</span>}
    </span>
  );
}

export function copyText(text: string, what = 'Copied to clipboard'): void {
  void navigator.clipboard
    ?.writeText(text)
    .then(() => notify('info', what))
    .catch(() => notify('warning', 'Clipboard is not available here', text));
}

/** The equivalent ohmyfave command, shown so every GUI action teaches the CLI. */
export function CliLine({ cli }: { cli: string | undefined }): JSX.Element | null {
  if (!cli) return null;
  return (
    <div class="cli-line" title="Equivalent command">
      <Icon name="terminal" />
      <code>{cli}</code>
      <button class="icon-btn" onClick={() => copyText(cli, 'Command copied')} title="Copy command" aria-label="Copy command">
        <Icon name="copy" />
      </button>
    </div>
  );
}

export function Empty({ icon, title, children }: { icon: string; title: string; children?: ComponentChildren }): JSX.Element {
  return (
    <div class="empty">
      <Icon name={icon} class="empty-icon" />
      <div class="empty-title">{title}</div>
      {children ? <div class="empty-body">{children}</div> : null}
    </div>
  );
}

export function ErrorBox({ error, onRetry }: { error: string; onRetry?: () => void }): JSX.Element {
  return (
    <div class="error-box" role="alert">
      <Icon name="error" />
      <div class="grow">{error}</div>
      {onRetry ? (
        <button class="btn" onClick={onRetry}>
          Retry
        </button>
      ) : null}
    </div>
  );
}

export function Loading({ label = 'Loading' }: { label?: string }): JSX.Element {
  return (
    <div class="loading">
      <Icon name="loading" class="codicon-modifier-spin" /> {label}…
    </div>
  );
}

export function timeAgo(iso: string | undefined | null): string {
  if (!iso) return '';
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return iso;
  const s = Math.round((Date.now() - t) / 1000);
  if (s < 45) return 'just now';
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86_400) return `${Math.round(s / 3600)} h ago`;
  return new Date(t).toLocaleDateString();
}

export function shortHash(h: string | undefined | null, n = 12): string {
  return h ? `${h.slice(0, n)}…` : '';
}

/** Drag handle for resizable splits. */
export function Sash({
  dir,
  onDrag,
}: {
  dir: 'vertical' | 'horizontal';
  onDrag: (delta: number) => void;
}): JSX.Element {
  const start = useRef<number | null>(null);
  const onDown = (e: PointerEvent): void => {
    start.current = dir === 'vertical' ? e.clientX : e.clientY;
    (e.target as HTMLElement).setPointerCapture(e.pointerId);
    document.body.classList.add(dir === 'vertical' ? 'resizing-x' : 'resizing-y');
  };
  const onMove = (e: PointerEvent): void => {
    if (start.current === null) return;
    const pos = dir === 'vertical' ? e.clientX : e.clientY;
    onDrag(pos - start.current);
    start.current = pos;
  };
  const onUp = (): void => {
    start.current = null;
    document.body.classList.remove('resizing-x', 'resizing-y');
  };
  return <div class={`sash sash-${dir}`} onPointerDown={onDown} onPointerMove={onMove} onPointerUp={onUp} />;
}

/** Escapes text for safe HTML insertion. */
export function escapeHtml(s: string): string {
  return s.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] ?? c);
}
