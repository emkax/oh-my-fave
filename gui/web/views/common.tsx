// Shared layout pieces for Agent Manager views.

import type { ComponentChildren, JSX } from 'preact';
import { Icon } from '../ui.tsx';

export function ViewHeader({
  icon,
  title,
  subtitle,
  children,
}: {
  icon: string;
  title: string;
  subtitle?: string;
  children?: ComponentChildren;
}): JSX.Element {
  return (
    <div class="view-header">
      <Icon name={icon} class="view-icon" />
      <div class="grow">
        <h1>{title}</h1>
        {subtitle ? <p class="muted">{subtitle}</p> : null}
      </div>
      <div class="row gap wrap">{children}</div>
    </div>
  );
}

export function Kv({ label, children }: { label: string; children: ComponentChildren }): JSX.Element {
  return (
    <div class="kv">
      <span>{label}</span>
      <span>{children}</span>
    </div>
  );
}

export function Chips({ items, tone }: { items: string[]; tone?: 'ok' | 'bad' | 'wait' }): JSX.Element {
  if (!items.length) return <span class="muted small">none</span>;
  return (
    <span class="row gap wrap">
      {items.map((i) => (
        <span key={i} class={`tag ${tone ? `tone-${tone}` : ''}`}>
          {i}
        </span>
      ))}
    </span>
  );
}
