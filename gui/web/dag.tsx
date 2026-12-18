// Layered DAG renderer (SVG) for plan tickets, template stages and
// workflow stages. Columns are dependency depth; edges point left to right.

import type { JSX } from 'preact';
import { ROLE_INFO } from './state.ts';
import { humanize, stateTone } from './ui.tsx';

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

const TONE_COLOR: Record<string, string> = { ok: '#73c991', run: '#7aa2f7', wait: '#e0af68', bad: '#f7768e', off: '#6b7280', idle: '#6b7280' };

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

export function Dag({ nodes, onSelect, selected }: { nodes: DagNode[]; onSelect?: (id: string) => void; selected?: string | null }): JSX.Element {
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
            <path d="M 0 0 L 10 5 L 0 10 z" fill="#4b5060" />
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
          const tone = stateTone(n.status);
          return (
            <g
              key={n.id}
              transform={`translate(${p.x} ${p.y})`}
              class={`dag-node ${selected === n.id ? 'selected' : ''} ${onSelect ? 'clickable' : ''}`}
              onClick={() => onSelect?.(n.id)}
            >
              <title>{`${n.id}: ${n.label}${n.status ? ` (${humanize(n.status)})` : ''}`}</title>
              <rect width={W} height={H} rx="8" class="dag-box" />
              <rect width="4" height={H} rx="2" fill={role?.color ?? '#4b5060'} />
              <text x="14" y="20" class="dag-id">
                {clip(n.id, 20)}
              </text>
              {n.status ? (
                <g transform={`translate(${W - 10} 14)`}>
                  <circle r="5" fill={TONE_COLOR[tone] ?? '#6b7280'} />
                </g>
              ) : null}
              <text x="14" y="37" class="dag-label">
                {clip(n.label, 28)}
              </text>
              <text x="14" y="51" class="dag-sub">
                {clip([role?.label ?? n.role, n.sub, n.status ? humanize(n.status) : null].filter(Boolean).join(' · '), 34)}
              </text>
            </g>
          );
        })}
      </svg>
    </div>
  );
}
