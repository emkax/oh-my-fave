// Layered DAG renderer (SVG) for plan tickets, template stages and
// workflow stages. Columns are dependency depth; edges point left to right.

import type { JSX } from 'preact';
import { ROLE_INFO } from './state.ts';
import { statusInfo, TONE_HEX as TONE_COLOR, type StatusKind, type Tone } from './status.ts';

export interface DagNode {
  id: string;
  label: string;
  sub?: string;
  role?: string | null;
  status?: string | null;
  deps: string[];
}

const W = 210;
const H = 58;
const GX = 56;
const GY = 14;
const PAD = 12;

const NEUTRAL = '#3a3a3a';

/** Longest-path depth for each node; cycles (which the control plane rejects) are cut. */
export function layout(nodes: DagNode[]): Map<string, { col: number; row: number }> {
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const depth = new Map<string, number>();
  const visiting = new Set<string>();
  const visit = (id: string): number => {
    const known = depth.get(id);
    if (known !== undefined) return known;
    if (visiting.has(id)) return 0;
    visiting.add(id);
    const n = byId.get(id);
    const d = n && n.deps.length ? 1 + Math.max(...n.deps.filter((x) => byId.has(x)).map(visit), -1) : 0;
    visiting.delete(id);
    depth.set(id, d);
    return d;
  };
  nodes.forEach((n) => visit(n.id));
  const rows = new Map<number, number>();
  const out = new Map<string, { col: number; row: number }>();
  for (const n of nodes) {
    const col = depth.get(n.id) ?? 0;
    const row = rows.get(col) ?? 0;
    rows.set(col, row + 1);
    out.set(n.id, { col, row });
  }
  return out;
}

function clip(s: string, max: number): string {
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

/**
 * Small status glyph drawn in SVG. The shape carries the meaning so it still
 * reads in grayscale: check = done, filled dot = working, dashed ring = queued,
 * ring with dot = needs you, bars = paused, slashed ring = blocked, x = failed,
 * filled square = cancelled/skipped, empty ring = not started.
 */
export function StatusMark({ tone, color, x, y }: { tone: Tone; color: string; x: number; y: number }): JSX.Element {
  const r = 6;
  const sw = 1.8;
  return (
    <g transform={`translate(${x} ${y})`} aria-hidden="true">
      {tone === 'ok' ? (
        <>
          <circle r={r} fill={color} />
          <path d="M -3 0 L -0.8 2.4 L 3.2 -2.4" fill="none" stroke="#0c0c0c" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
        </>
      ) : tone === 'active' ? (
        <>
          <circle r={r} fill="none" stroke={color} stroke-width={sw} stroke-opacity="0.45" />
          <circle r={3} fill={color} />
        </>
      ) : tone === 'queued' ? (
        <circle r={r} fill="none" stroke={color} stroke-width={sw} stroke-dasharray="2.4 2.2" />
      ) : tone === 'attention' ? (
        <>
          <circle r={r} fill="none" stroke={color} stroke-width={sw} />
          <circle r={2.2} fill={color} />
        </>
      ) : tone === 'paused' ? (
        <>
          <circle r={r} fill="none" stroke={color} stroke-width={sw} />
          <path d="M -1.7 -2.6 V 2.6 M 1.7 -2.6 V 2.6" stroke={color} stroke-width="1.6" stroke-linecap="round" />
        </>
      ) : tone === 'blocked' ? (
        <>
          <circle r={r} fill="none" stroke={color} stroke-width={sw} />
          <path d="M -4.2 4.2 L 4.2 -4.2" stroke={color} stroke-width={sw} />
        </>
      ) : tone === 'failed' ? (
        <>
          <circle r={r} fill={color} />
          <path d="M -2.4 -2.4 L 2.4 2.4 M 2.4 -2.4 L -2.4 2.4" stroke="#0c0c0c" stroke-width="1.8" stroke-linecap="round" />
        </>
      ) : tone === 'off' ? (
        <rect x={-4.5} y={-4.5} width={9} height={9} rx={2} fill={color} />
      ) : (
        <circle r={r} fill="none" stroke={color} stroke-width={sw} />
      )}
    </g>
  );
}

export function Dag({
  nodes,
  onSelect,
  selected,
  statusKind,
}: {
  nodes: DagNode[];
  onSelect?: (id: string) => void;
  selected?: string | null;
  /** Which state machine node statuses come from (ticket, stage...). */
  statusKind?: StatusKind;
}): JSX.Element {
  const pos = layout(nodes);
  const cols = Math.max(0, ...[...pos.values()].map((p) => p.col)) + 1;
  const rows = Math.max(0, ...[...pos.values()].map((p) => p.row)) + 1;
  const width = PAD * 2 + cols * W + (cols - 1) * GX;
  const height = PAD * 2 + rows * H + (rows - 1) * GY;
  const xy = (id: string): { x: number; y: number } | undefined => {
    const p = pos.get(id);
    return p ? { x: PAD + p.col * (W + GX), y: PAD + p.row * (H + GY) } : undefined;
  };
  return (
    <div class="dag-scroll">
      <svg class="dag" width={width} height={height} viewBox={`0 0 ${width} ${height}`} role="img" aria-label="Dependency graph">
        <defs>
          <marker id="dag-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path d="M 0 0 L 10 5 L 0 10 z" class="dag-arrow" />
          </marker>
        </defs>
        {nodes.flatMap((n) =>
          n.deps.map((d) => {
            const a = xy(d);
            const b = xy(n.id);
            if (!a || !b) return null;
            const x1 = a.x + W;
            const y1 = a.y + H / 2;
            const x2 = b.x - 2;
            const y2 = b.y + H / 2;
            const mx = (x1 + x2) / 2;
            return <path key={`${d}->${n.id}`} d={`M ${x1} ${y1} C ${mx} ${y1}, ${mx} ${y2}, ${x2} ${y2}`} class="dag-edge" marker-end="url(#dag-arrow)" />;
          }),
        )}
        {nodes.map((n) => {
          const p = xy(n.id)!;
          const role = n.role ? ROLE_INFO[n.role] : undefined;
          const s = n.status ? statusInfo(n.status, statusKind) : null;
          const color = s ? TONE_COLOR[s.tone] : NEUTRAL;
          return (
            <g
              key={n.id}
              transform={`translate(${p.x} ${p.y})`}
              class={`dag-node ${selected === n.id ? 'selected' : ''} ${onSelect ? 'clickable' : ''}`}
              onClick={() => onSelect?.(n.id)}
            >
              <title>{`${n.id}: ${n.label}${s ? ` (${s.label}: ${s.hint})` : ''}${role ? `. Role: ${role.label}` : ''}`}</title>
              <rect width={W} height={H} rx="10" class="dag-box" />
              <rect x="0" y="8" width="3" height={H - 16} rx="1.5" fill={role?.color ?? NEUTRAL} />
              <text x="14" y="20" class="dag-id">
                {clip(n.id, 20)}
              </text>
              {s ? <StatusMark tone={s.tone} color={color} x={W - 14} y={15} /> : null}
              <text x="14" y="37" class="dag-label">
                {clip(n.label, 28)}
              </text>
              <text x="14" y="51" class="dag-sub">
                {clip([role?.label ?? n.role, n.sub, s ? s.label : null].filter(Boolean).join(' · '), 34)}
              </text>
            </g>
          );
        })}
      </svg>
    </div>
  );
}
