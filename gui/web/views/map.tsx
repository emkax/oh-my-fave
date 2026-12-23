// Agent Manager > Agent Map: the agent structure in 3D.
//
// God Mode sits in the center, the seven specialists orbit it, and skills
// orbit the roles that can load them. Optional layers add the 15 workflows and
// the MCP servers with links to the roles allowed to use them. Every link and
// ring comes from real data (role profiles, skill manifests, the workflow
// catalog, the MCP registry, workflow runs and live sessions); nothing is
// decorative motion. The renderer is Canvas 2D over the pure projection in
// viz/scene.ts, so there is no WebGL or extra dependency.

import type { CSSProperties, JSX } from 'preact';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { MutationTag } from '../agent.tsx';
import { isCompatible, primaryRole, relativeSkillPath, resolveSkillRole, skillCommand, skillRoles, skillScope, type SkillSummary } from '../catalog.ts';
import { runSkill } from '../commands.ts';
import { HUB_ROLE, ROLE_INFO, ROLES, SPECIALISTS } from '../roles.ts';
import { socket } from '../socket.ts';
import {
  activeTerminal,
  launcherCommand,
  mapAutoRotate,
  mapLayers,
  notify,
  openFile,
  selectedMapNode,
  selectedRole,
  selectedSkill,
  showManager,
  status,
  workflowsTab,
} from '../state.ts';
import { TONE_HEX, TONE_LABEL, type Tone } from '../status.ts';
import { useStructure, type RoleStats, type Structure } from '../structure.ts';
import { CliLine, ErrorBox, Icon, Loading, RoleChip, timeAgo } from '../ui.tsx';
import {
  buildScene,
  clampCamera,
  DEFAULT_CAMERA,
  hitTest,
  LAYOUT,
  neighborhood,
  orbit,
  project,
  projectScene,
  type Camera,
  type ProjectedNode,
  type Scene,
  type SceneNode,
  type Viewport,
} from '../viz/scene.ts';
import { ViewHeader } from './common.tsx';

const TAU = Math.PI * 2;
const UNIVERSAL_COLOR = '#fab80c';
const SHARED_COLOR = '#9ba8c6';
const WORKFLOW_COLOR = '#c9d1e3';
const SERVER_COLOR = '#8a9abe';
const FONT = "'Inter Variable', Inter, 'Segoe UI', system-ui, sans-serif";

function hexRgb(hex: string): [number, number, number] {
  const h = hex.replace('#', '');
  return [0, 2, 4].map((i) => Number.parseInt(h.slice(i, i + 2), 16)) as [number, number, number];
}

function mix(a: string, b: string, t: number): string {
  const x = hexRgb(a);
  const y = hexRgb(b);
  return `rgb(${x.map((v, i) => Math.round(v + (y[i]! - v) * t)).join(',')})`;
}

function rgba(hex: string, a: number): string {
  const [r, g, b] = hexRgb(hex);
  return `rgba(${r},${g},${b},${a})`;
}

function nodeColor(n: SceneNode): string {
  if (n.colorRole) return ROLE_INFO[n.colorRole]?.color ?? SHARED_COLOR;
  if (n.kind === 'workflow') return WORKFLOW_COLOR;
  if (n.kind === 'server') return SERVER_COLOR;
  return SHARED_COLOR;
}

/** Same glyph shapes as StatusMark in dag.tsx, so a state looks the same everywhere. */
function drawStatusMark(ctx: CanvasRenderingContext2D, tone: Tone, x: number, y: number, r: number): void {
  const c = TONE_HEX[tone];
  ctx.save();
  ctx.translate(x, y);
  ctx.lineWidth = 1.8;
  ctx.strokeStyle = c;
  ctx.fillStyle = c;
  ctx.lineCap = 'round';
  const circle = (rad: number, fill: boolean): void => {
    ctx.beginPath();
    ctx.arc(0, 0, rad, 0, TAU);
    if (fill) ctx.fill();
    else ctx.stroke();
  };
  // Dark backing so the glyph reads over any node color.
  ctx.fillStyle = '#0c0c0c';
  circle(r + 2, true);
  ctx.fillStyle = c;
  switch (tone) {
    case 'ok':
      circle(r, true);
      ctx.strokeStyle = '#0c0c0c';
      ctx.beginPath();
      ctx.moveTo(-r * 0.5, 0);
      ctx.lineTo(-r * 0.13, r * 0.4);
      ctx.lineTo(r * 0.53, -r * 0.4);
      ctx.stroke();
      break;
    case 'active':
      ctx.globalAlpha = 0.45;
      circle(r, false);
      ctx.globalAlpha = 1;
      circle(r * 0.5, true);
      break;
    case 'queued':
      ctx.setLineDash([2.4, 2.2]);
      circle(r, false);
      break;
    case 'attention':
      circle(r, false);
      circle(r * 0.37, true);
      break;
    case 'paused':
      circle(r, false);
      ctx.beginPath();
      ctx.moveTo(-r * 0.28, -r * 0.43);
      ctx.lineTo(-r * 0.28, r * 0.43);
      ctx.moveTo(r * 0.28, -r * 0.43);
      ctx.lineTo(r * 0.28, r * 0.43);
      ctx.stroke();
      break;
    case 'blocked':
      circle(r, false);
      ctx.beginPath();
      ctx.moveTo(-r * 0.7, r * 0.7);
      ctx.lineTo(r * 0.7, -r * 0.7);
      ctx.stroke();
      break;
    case 'failed':
      circle(r, true);
      ctx.strokeStyle = '#0c0c0c';
      ctx.beginPath();
      ctx.moveTo(-r * 0.4, -r * 0.4);
      ctx.lineTo(r * 0.4, r * 0.4);
      ctx.moveTo(r * 0.4, -r * 0.4);
      ctx.lineTo(-r * 0.4, r * 0.4);
      ctx.stroke();
      break;
    case 'off':
      ctx.beginPath();
      ctx.roundRect(-r * 0.75, -r * 0.75, r * 1.5, r * 1.5, 2);
      ctx.fill();
      break;
    default:
      circle(r, false);
  }
  ctx.restore();
}

function drawSphere(ctx: CanvasRenderingContext2D, x: number, y: number, r: number, color: string): void {
  const g = ctx.createRadialGradient(x - r * 0.38, y - r * 0.42, r * 0.08, x, y, r);
  g.addColorStop(0, mix(color, '#ffffff', 0.45));
  g.addColorStop(0.5, color);
  g.addColorStop(1, mix(color, '#000000', 0.6));
  ctx.fillStyle = g;
  ctx.beginPath();
  ctx.arc(x, y, r, 0, TAU);
  ctx.fill();
}

interface DrawInput {
  scene: Scene;
  cam: Camera;
  view: Viewport;
  focus: string | null;
  selected: string | null;
  hover: string | null;
  stats: Record<string, RoleStats>;
  time: number;
  animate: boolean;
}

function drawScene(ctx: CanvasRenderingContext2D, d: DrawInput): ProjectedNode[] {
  const { scene, cam, view } = d;
  ctx.clearRect(0, 0, view.width, view.height);
  const near = neighborhood(scene.edges, d.focus);
  const dimmed = (key: string): boolean => d.focus !== null && !near.has(key);

  // Orbit guides: the specialist ring and, when shown, the layer rings.
  const guide = (radius: number, y: number, alpha: number): void => {
    const pts = orbit(radius, y).map((p) => project(p, cam, view));
    ctx.beginPath();
    let open = false;
    for (const p of pts) {
      if (!p) {
        open = false;
        continue;
      }
      if (open) ctx.lineTo(p.x, p.y);
      else ctx.moveTo(p.x, p.y);
      open = true;
    }
    ctx.strokeStyle = `rgba(255,255,255,${alpha})`;
    ctx.lineWidth = 1;
    ctx.stroke();
  };
  ctx.save();
  ctx.setLineDash([3, 6]);
  guide(LAYOUT.roleRing, 0, 0.12);
  if (scene.nodes.some((n) => n.kind === 'skill')) guide(LAYOUT.universalRing, LAYOUT.universalY, 0.07);
  if (scene.nodes.some((n) => n.kind === 'workflow')) guide(LAYOUT.workflowRing, LAYOUT.workflowY, 0.07);
  if (scene.nodes.some((n) => n.kind === 'server')) guide(LAYOUT.serverRing, LAYOUT.serverY, 0.07);
  ctx.restore();

  const projected = projectScene(scene.nodes, cam, view);
  const byKey = new Map(projected.map((p) => [p.node.key, p]));
  const depths = projected.map((p) => p.p.depth);
  const dMin = Math.min(...depths);
  const dMax = Math.max(...depths);
  const fog = (depth: number): number => (dMax - dMin < 1 ? 1 : 1 - ((depth - dMin) / (dMax - dMin)) * 0.5);

  // Edges first, so nodes sit on top of them.
  for (const e of scene.edges) {
    const a = byKey.get(e.a);
    const b = byKey.get(e.b);
    if (!a || !b) continue;
    const touches = d.focus !== null && (e.a === d.focus || e.b === d.focus);
    if (!e.primary && !touches) continue;
    if (d.focus !== null && !touches && (dimmed(e.a) || dimmed(e.b))) {
      ctx.globalAlpha = 0.06;
    } else {
      ctx.globalAlpha = (touches ? 0.85 : e.kind === 'delegates' ? 0.5 : 0.28) * Math.min(fog(a.p.depth), fog(b.p.depth));
    }
    const ca = nodeColor(a.node);
    const cb = nodeColor(b.node);
    const grad = ctx.createLinearGradient(a.p.x, a.p.y, b.p.x, b.p.y);
    grad.addColorStop(0, ca);
    grad.addColorStop(1, cb);
    ctx.strokeStyle = grad;
    ctx.lineWidth = e.kind === 'delegates' ? 1.8 : touches ? 1.4 : 1;
    ctx.setLineDash(e.kind === 'workflow' || e.kind === 'tool' ? [4, 4] : []);
    ctx.beginPath();
    ctx.moveTo(a.p.x, a.p.y);
    ctx.lineTo(b.p.x, b.p.y);
    ctx.stroke();
  }
  ctx.setLineDash([]);
  ctx.globalAlpha = 1;

  // Nodes, far to near.
  for (const pn of projected) {
    const { node, p, r } = pn;
    const color = node.kind === 'skill' && !node.colorRole ? (skillIsUniversal(node, scene) ? UNIVERSAL_COLOR : SHARED_COLOR) : nodeColor(node);
    const alpha = (dimmed(node.key) ? 0.18 : 1) * fog(p.depth);
    ctx.globalAlpha = alpha;
    if (node.kind === 'role') {
      if (node.ref === HUB_ROLE) {
        const glow = ctx.createRadialGradient(p.x, p.y, r * 0.6, p.x, p.y, r * 2.6);
        glow.addColorStop(0, 'rgba(237,135,71,0.28)');
        glow.addColorStop(1, 'rgba(237,135,71,0)');
        ctx.fillStyle = glow;
        ctx.beginPath();
        ctx.arc(p.x, p.y, r * 2.6, 0, TAU);
        ctx.fill();
      }
      drawSphere(ctx, p.x, p.y, r, color);
      // Status ring: tone color; dashed when queued; turning dashes when executing.
      const st = d.stats[node.ref]?.activity;
      if (st && st.tone !== 'idle') {
        ctx.save();
        ctx.strokeStyle = TONE_HEX[st.tone];
        ctx.lineWidth = 2.5;
        if (st.tone === 'queued') ctx.setLineDash([4, 4]);
        if (st.tone === 'active') {
          ctx.setLineDash([10, 6]);
          ctx.lineDashOffset = d.animate ? -d.time * 0.03 : 0;
        }
        ctx.beginPath();
        ctx.arc(p.x, p.y, r + 6, 0, TAU);
        ctx.stroke();
        ctx.restore();
        drawStatusMark(ctx, st.tone, p.x + (r + 6) * 0.72, p.y - (r + 6) * 0.72, Math.max(5, Math.min(8, r * 0.28)));
      }
      ctx.fillStyle = '#0c0c0c';
      ctx.font = `700 ${Math.max(9, Math.round(r * 0.6))}px ${FONT}`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(ROLE_INFO[node.ref]?.short ?? node.ref.slice(0, 2).toUpperCase(), p.x, p.y + 0.5);
      ctx.font = `600 12px ${FONT}`;
      ctx.textBaseline = 'top';
      ctx.fillStyle = '#f5f5f5';
      ctx.fillText(ROLE_INFO[node.ref]?.label ?? node.ref, p.x, p.y + r + 10);
      if (st) {
        ctx.font = `500 11px ${FONT}`;
        ctx.fillStyle = st.tone === 'idle' ? '#8b93a8' : TONE_HEX[st.tone];
        ctx.fillText(st.label, p.x, p.y + r + 26);
      }
    } else if (node.kind === 'skill') {
      drawSphere(ctx, p.x, p.y, r, color);
    } else if (node.kind === 'workflow') {
      ctx.fillStyle = color;
      ctx.beginPath();
      ctx.moveTo(p.x, p.y - r * 1.2);
      ctx.lineTo(p.x + r * 1.2, p.y);
      ctx.lineTo(p.x, p.y + r * 1.2);
      ctx.lineTo(p.x - r * 1.2, p.y);
      ctx.closePath();
      ctx.fill();
    } else {
      const s = r * 1.6;
      const g = ctx.createLinearGradient(p.x - s / 2, p.y - s / 2, p.x + s / 2, p.y + s / 2);
      g.addColorStop(0, mix(color, '#ffffff', 0.3));
      g.addColorStop(1, mix(color, '#000000', 0.5));
      ctx.fillStyle = g;
      ctx.beginPath();
      ctx.roundRect(p.x - s / 2, p.y - s / 2, s, s, 3);
      ctx.fill();
    }
    // Selection and hover outlines are white so they never look like a status.
    if (node.key === d.selected || node.key === d.hover) {
      ctx.globalAlpha = 1;
      ctx.strokeStyle = node.key === d.selected ? '#ffffff' : 'rgba(255,255,255,0.55)';
      ctx.lineWidth = node.key === d.selected ? 2 : 1.5;
      ctx.beginPath();
      ctx.arc(p.x, p.y, (node.kind === 'role' ? r + 12 : r + 5) + (node.kind === 'workflow' ? r * 0.3 : 0), 0, TAU);
      ctx.stroke();
    }
    // Labels for small nodes only near the focus, to keep the map readable.
    if (node.kind !== 'role' && (near.has(node.key) || node.key === d.hover)) {
      ctx.globalAlpha = 1;
      ctx.font = `500 11px ${FONT}`;
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      const text = node.label;
      const w = ctx.measureText(text).width;
      ctx.fillStyle = 'rgba(12,12,12,0.78)';
      ctx.beginPath();
      ctx.roundRect(p.x + r + 5, p.y - 9, w + 12, 18, 9);
      ctx.fill();
      ctx.fillStyle = '#e5e7eb';
      ctx.fillText(text, p.x + r + 11, p.y);
    }
  }
  ctx.globalAlpha = 1;
  return projected;
}

const universalCache = new WeakMap<Scene, Set<string>>();
function skillIsUniversal(node: SceneNode, scene: Scene): boolean {
  let set = universalCache.get(scene);
  if (!set) {
    set = new Set<string>();
    const counts = new Map<string, number>();
    for (const e of scene.edges) if (e.kind === 'skill') counts.set(e.a, (counts.get(e.a) ?? 0) + 1);
    for (const [k, n] of counts) if (n >= ROLES.length) set.add(k);
    universalCache.set(scene, set);
  }
  return set.has(node.key);
}

function useReducedMotion(): boolean {
  const q = typeof matchMedia === 'function' ? matchMedia('(prefers-reduced-motion: reduce)') : null;
  const [reduced, setReduced] = useState(q?.matches ?? false);
  useEffect(() => {
    if (!q) return;
    const h = (): void => setReduced(q.matches);
    q.addEventListener('change', h);
    return () => q.removeEventListener('change', h);
  }, []);
  return reduced;
}

function describe(node: SceneNode, s: Structure): { title: string; sub: string } {
  if (node.kind === 'role') {
    const st = s.stats[node.ref];
    return { title: ROLE_INFO[node.ref]?.label ?? node.ref, sub: st ? `${st.activity.label}. ${st.skills} skills, ${st.workflows} workflows` : '' };
  }
  if (node.kind === 'skill') {
    const sk = s.skills?.find((x) => x.name === node.ref);
    return { title: node.ref, sub: sk ? `${skillScope(sk) === 'universal' ? 'Universal skill' : 'Skill'} · ${skillRoles(sk).length} roles can load it` : 'Skill' };
  }
  if (node.kind === 'workflow') {
    const w = s.workflows?.find((x) => x.command === node.ref);
    return { title: `/${node.ref}`, sub: w ? `${w.wf_id} · ${w.summary}` : 'Workflow' };
  }
  const tools = (s.tools ?? []).filter((t) => t.server_id === node.ref);
  return { title: node.ref, sub: `MCP server · ${tools.length} tools` };
}

async function launch(role: string): Promise<void> {
  try {
    const t = await socket.createTerminal('agent', { role, cols: 120, rows: 32 });
    activeTerminal.value = t.id;
    showManager('agents');
  } catch (e) {
    notify('error', 'Could not start the session', e instanceof Error ? e.message : String(e));
  }
}

function ActivityBadge({ st }: { st: RoleStats }): JSX.Element {
  return (
    <span class={`badge tone-${st.activity.tone}`} title={st.activity.hint}>
      <Icon name={st.activity.icon} class={st.activity.spin ? 'codicon-modifier-spin' : ''} />
      {st.activity.label}
    </span>
  );
}

function Stat({ label, value, max, color }: { label: string; value: number | string; max?: number; color?: string }): JSX.Element {
  return (
    <div class="stat">
      <span class="stat-value">{value}</span>
      <span class="stat-label">{label}</span>
      {max !== undefined && typeof value === 'number' ? (
        <div class="meter" style={{ marginTop: '4px', ...(color ? ({ '--bar': color } as CSSProperties) : {}) }}>
          <div style={{ width: `${(value / Math.max(1, max)) * 100}%` }} />
        </div>
      ) : null}
    </div>
  );
}

function RoleInspector({ role, s }: { role: string; s: Structure }): JSX.Element {
  const info = ROLE_INFO[role]!;
  const st = s.stats[role]!;
  const p = st.profile;
  const own = (s.skills ?? []).filter((k) => primaryRole(k) === role);
  const total = s.skills?.length ?? 0;
  return (
    <>
      <div class="map-side-section">
        <div class="row gap">
          <Icon name={info.icon} />
          <RoleChip role={role} />
          <span class="grow" />
          <ActivityBadge st={st} />
        </div>
        <div class="muted small">{info.summary}</div>
        <div class="muted small">{st.activity.hint}</div>
        <div class="agent-stats" style={{ gridTemplateColumns: 'repeat(2, 1fr)' }}>
          <Stat label="Skills it can load" value={st.skills} max={total} color={info.color} />
          <Stat label="Eligible workflows" value={st.workflows} max={s.workflows?.length ?? 15} color={info.color} />
          <Stat label="Allowed tools" value={p?.allowed_tools.length ?? '–'} />
          <Stat label="Capabilities" value={p?.allowed_capabilities.length ?? '–'} />
        </div>
        <div class="kv">
          <span>Write scope</span>
          <span>{p ? (p.allowed_write_globs.length ? p.allowed_write_globs.map((g) => <code key={g}>{g} </code>) : 'none (read only)') : '–'}</span>
        </div>
        <div class="kv">
          <span>Delegates</span>
          <span>{p ? (p.can_spawn_specialists ? 'Can delegate to specialists (never with more permissions)' : 'No') : '–'}</span>
        </div>
        <div class="kv">
          <span>Workflow runs</span>
          <span>
            {st.totalRuns}
            {st.lastRun ? (
              <span class="muted">
                {' '}
                · last /{st.lastRun.resolved_command} {timeAgo(st.lastRun.created_at)}
              </span>
            ) : null}
          </span>
        </div>
        <div class="row gap wrap">
          <button class="btn primary small" onClick={() => void launch(role)}>
            <Icon name="hubot" /> Launch {info.short}
          </button>
          <button class="btn small" onClick={() => ((selectedRole.value = role), showManager('context'))}>
            <Icon name="shield" /> Permissions
          </button>
          <button class="btn small" onClick={() => ((selectedRole.value = role), showManager('skills'))}>
            <Icon name="sparkle" /> Skills
          </button>
        </div>
      </div>
      {own.length ? (
        <div class="map-side-section">
          <div class="section-title" style={{ marginTop: 0 }}>
            Written for {info.label} <span class="count">{own.length}</span>
          </div>
          <div class="map-node-list">
            {own.map((k) => (
              <button key={k.name} class="map-node-btn" onClick={() => (selectedMapNode.value = `skill:${k.name}`)}>
                <span class="dot-yes" style={{ '--role': info.color } as CSSProperties} />
                <code class="small">{k.name}</code>
              </button>
            ))}
          </div>
        </div>
      ) : null}
      <div class="map-side-section">
        <CliLine cli={`ohmyfave roles inspect ${role}`} />
      </div>
    </>
  );
}

function SkillInspector({ skill }: { skill: SkillSummary }): JSX.Element {
  const roles = skillRoles(skill);
  const target = resolveSkillRole(skill, selectedRole.value);
  const rel = relativeSkillPath(skill.skill_dir, status.value?.workspace ?? '');
  return (
    <div class="map-side-section">
      <div class="row gap">
        <Icon name="sparkle" />
        <code>{skill.name}</code>
        <span class="grow" />
        <span class="token-pill">~{skill.estimated_tokens}t</span>
      </div>
      <div class="muted small">{skill.description}</div>
      <div class="section-title">Roles that can load it</div>
      <div class="row gap wrap">
        {roles.map((r) => (
          <button key={r} class="chip" onClick={() => (selectedMapNode.value = `role:${r}`)} title={`Select ${ROLE_INFO[r]?.label}`}>
            <RoleChip role={r} compact /> {ROLE_INFO[r]?.short}
          </button>
        ))}
      </div>
      {target && !isCompatible(skill, selectedRole.value) ? (
        <div class="hint warn">
          <Icon name="info" /> {ROLE_INFO[selectedRole.value]?.label} cannot load it; it will run as {ROLE_INFO[target]?.label}.
        </div>
      ) : null}
      <div class="row gap wrap">
        {target ? (
          <button class="btn primary small" onClick={() => void runSkill(skill, target, { stayInManager: true }).then((r) => r && showManager('agents'))}>
            <Icon name="play" /> Run {skillCommand(skill.name)} as {ROLE_INFO[target]?.short}
          </button>
        ) : null}
        <button class="btn small" onClick={() => ((selectedSkill.value = skill.name), showManager('skills'))}>
          <Icon name="table" /> In Skills
        </button>
        {rel ? (
          <button class="btn small" onClick={() => openFile(`${rel}/SKILL.md`)}>
            <Icon name="book" /> SKILL.md
          </button>
        ) : null}
      </div>
    </div>
  );
}

function Overview({ s }: { s: Structure }): JSX.Element {
  const hub = s.stats[HUB_ROLE]!;
  const sel = selectedMapNode.value;
  const servers = new Set((s.tools ?? []).map((t) => t.server_id));
  const roleBtn = (r: string): JSX.Element => {
    const st = s.stats[r]!;
    return (
      <button key={r} class={`map-node-btn ${sel === `role:${r}` ? 'on' : ''}`} onClick={() => (selectedMapNode.value = `role:${r}`)}>
        <RoleChip role={r} />
        <ActivityBadge st={st} />
      </button>
    );
  };
  return (
    <>
      <div class="map-side-section">
        <div class="section-title" style={{ marginTop: 0 }}>
          Agent structure
        </div>
        <div class="hier-root">{roleBtn(HUB_ROLE)}</div>
        <div class="muted small" style={{ marginLeft: '12px' }}>
          {hub.profile ? (hub.profile.can_spawn_specialists ? 'coordinates, cannot widen its own permissions' : 'cannot delegate') : 'loading role profile…'}
        </div>
        <div class="hier">{SPECIALISTS.map(roleBtn)}</div>
      </div>
      <div class="map-side-section">
        <div class="agent-stats" style={{ gridTemplateColumns: 'repeat(2, 1fr)' }}>
          <Stat label="Roles" value={ROLES.length} />
          <Stat label="Skills" value={s.skills?.length ?? '–'} />
          <Stat label="Workflows" value={s.workflows?.length ?? '–'} />
          <Stat label="MCP servers" value={s.tools ? servers.size : '–'} />
        </div>
        <div class="muted small">Select a node in the map or in this list to see what it can do, then launch it or run its skills.</div>
      </div>
    </>
  );
}

function Inspector({ s }: { s: Structure }): JSX.Element {
  const sel = selectedMapNode.value;
  const [kind, ref] = sel ? [sel.slice(0, sel.indexOf(':')), sel.slice(sel.indexOf(':') + 1)] : [null, null];
  const back = (
    <div class="map-side-section" style={{ paddingBottom: '10px' }}>
      <button class="link" onClick={() => (selectedMapNode.value = null)}>
        <Icon name="arrow-left" /> Agent structure
      </button>
    </div>
  );
  if (kind === 'role' && ref && ROLE_INFO[ref]) {
    return (
      <>
        {back}
        <RoleInspector role={ref} s={s} />
      </>
    );
  }
  if (kind === 'skill' && ref) {
    const skill = s.skills?.find((k) => k.name === ref);
    return <>{back}{skill ? <SkillInspector skill={skill} /> : <Loading />}</>;
  }
  if (kind === 'workflow' && ref) {
    const w = s.workflows?.find((x) => x.command === ref);
    return (
      <>
        {back}
        {w ? (
          <div class="map-side-section">
            <div class="row gap wrap">
              <code class="big">/{w.command}</code>
              <span class="tag">{w.wf_id}</span>
              <MutationTag cls={w.mutation_class} />
            </div>
            <div class="muted small">{w.summary}</div>
            <div class="section-title">Eligible roles</div>
            <div class="row gap wrap">
              {w.eligible_roles.map((r) => (
                <RoleChip key={r} role={r} />
              ))}
            </div>
            <button
              class="btn small"
              onClick={() => {
                launcherCommand.value = w.command;
                workflowsTab.value = 'catalog';
                showManager('workflows');
              }}
            >
              <Icon name="play" /> Open in catalog
            </button>
          </div>
        ) : (
          <Loading />
        )}
      </>
    );
  }
  if (kind === 'server' && ref) {
    const tools = (s.tools ?? []).filter((t) => t.server_id === ref);
    return (
      <>
        {back}
        <div class="map-side-section">
          <div class="row gap">
            <Icon name="server" />
            <strong>{ref}</strong>
            <span class="muted small">{tools.length} tools</span>
          </div>
          <div class="muted small">Roles the MCP registry lists for each tool. A role's own allowed_tools can be narrower; the Rust gateway enforces both.</div>
          {tools.map((t) => (
            <div key={t.tool} class="kv" style={{ gridTemplateColumns: '1fr auto' }}>
              <code class="small">{t.tool}</code>
              <span class="row gap-sm wrap">
                {t.roles.map((r) => (
                  <RoleChip key={r} role={r} compact />
                ))}
              </span>
            </div>
          ))}
          <CliLine cli="ohmyfave mcp list" />
        </div>
      </>
    );
  }
  return <Overview s={s} />;
}

function Legend(): JSX.Element {
  const tones: Tone[] = ['attention', 'active', 'queued', 'paused', 'blocked', 'failed'];
  return (
    <div class="map-legend" aria-label="Map legend">
      <div class="legend">
        <span class="legend-item">
          <span class="legend-swatch" style={{ '--sw': '#ea7a2e' } as CSSProperties} /> Role (God Mode center)
        </span>
        <span class="legend-item">
          <span class="legend-swatch" style={{ '--sw': UNIVERSAL_COLOR, width: '7px', height: '7px' } as CSSProperties} /> Skill (amber = universal)
        </span>
        <span class="legend-item">
          <span class="legend-swatch square" style={{ '--sw': WORKFLOW_COLOR, width: '7px', height: '7px', transform: 'rotate(45deg)' } as CSSProperties} /> Workflow
        </span>
        <span class="legend-item">
          <span class="legend-swatch square" style={{ '--sw': SERVER_COLOR } as CSSProperties} /> MCP server
        </span>
        <span class="legend-item">
          <span class="legend-line" style={{ '--sw': '#ea7a2e' } as CSSProperties} /> Delegates / can load
        </span>
        <span class="legend-item">
          <span class="legend-line dash" style={{ '--sw': '#c9d1e3' } as CSSProperties} /> May run / may call
        </span>
      </div>
      <div class="legend">
        <span class="muted">Ring:</span>
        {tones.map((t) => (
          <span key={t} class="legend-item">
            <span class={`legend-swatch ${t === 'queued' ? 'dash' : 'ring'}`} style={{ '--sw': TONE_HEX[t] } as CSSProperties} /> {TONE_LABEL[t]}
          </span>
        ))}
        <span class="legend-item">
          <span class="legend-swatch ring" style={{ '--sw': '#3a3a3a' } as CSSProperties} /> No ring = idle
        </span>
      </div>
    </div>
  );
}

export function MapView(): JSX.Element {
  const s = useStructure();
  const layers = mapLayers.value;
  const reduced = useReducedMotion();
  const autoRotate = mapAutoRotate.value ?? !reduced;
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const cam = useRef<Camera>({ ...DEFAULT_CAMERA });
  const view = useRef<Viewport>({ width: 800, height: 600 });
  const projected = useRef<ProjectedNode[]>([]);
  const drag = useRef<{ x: number; y: number; moved: number; id: number } | null>(null);
  const raf = useRef(0);
  const [hover, setHover] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);

  const profiles = s.profiles;
  const scene = useMemo(
    () =>
      buildScene(
        {
          hub: HUB_ROLE,
          specialists: SPECIALISTS,
          hubDelegates: Boolean(profiles?.find((p) => p.role === HUB_ROLE)?.can_spawn_specialists),
          skills: (s.skills ?? []).map((k) => ({ name: k.name, roles: skillRoles(k) })),
          workflows: (s.workflows ?? []).map((w) => ({ command: w.command, roles: w.eligible_roles })),
          servers: [...new Set((s.tools ?? []).map((t) => t.server_id))].map((id) => ({
            id,
            roles: [...new Set((s.tools ?? []).filter((t) => t.server_id === id).flatMap((t) => t.roles))],
          })),
        },
        layers,
      ),
    [profiles, s.skills, s.workflows, s.tools, layers.skills, layers.workflows, layers.servers],
  );

  // Latest values for the animation loop without restarting it.
  const live = useRef({ scene, hover, stats: s.stats, autoRotate, reduced, dragging });
  live.current = { scene, hover, stats: s.stats, autoRotate, reduced, dragging };
  const selected = selectedMapNode.value;
  const selectedRefValue = useRef(selected);
  selectedRefValue.current = selected;

  const anyActive = ROLES.some((r) => s.stats[r]?.activity.tone === 'active');

  const frame = (time: number): void => {
    raf.current = 0;
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext('2d');
    if (!canvas || !ctx) return;
    const L = live.current;
    const spinning = L.autoRotate && !L.dragging && !L.hover && !selectedRefValue.current;
    if (spinning) cam.current = clampCamera({ ...cam.current, yaw: cam.current.yaw + 0.0016 });
    const dpr = window.devicePixelRatio || 1;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    projected.current = drawScene(ctx, {
      scene: L.scene,
      cam: cam.current,
      view: view.current,
      focus: L.hover ?? selectedRefValue.current,
      selected: selectedRefValue.current,
      hover: L.hover,
      stats: L.stats,
      time,
      animate: !L.reduced,
    });
    const animating = spinning || (!L.reduced && ROLES.some((r) => L.stats[r]?.activity.tone === 'active'));
    if (animating && !document.hidden) raf.current = requestAnimationFrame(frame);
  };
  const invalidate = (): void => {
    if (!raf.current) raf.current = requestAnimationFrame(frame);
  };

  useEffect(() => {
    const stage = stageRef.current;
    const canvas = canvasRef.current;
    if (!stage || !canvas) return;
    const resize = (): void => {
      const r = stage.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      view.current = { width: Math.max(1, r.width), height: Math.max(1, r.height) };
      canvas.width = Math.round(r.width * dpr);
      canvas.height = Math.round(r.height * dpr);
      invalidate();
    };
    const ro = new ResizeObserver(resize);
    ro.observe(stage);
    resize();
    const onVis = (): void => invalidate();
    document.addEventListener('visibilitychange', onVis);
    // Wheel must be non-passive to stop the page from scrolling while zooming.
    const onWheel = (e: WheelEvent): void => {
      e.preventDefault();
      cam.current = clampCamera({ ...cam.current, distance: cam.current.distance * Math.exp(e.deltaY * 0.0012) });
      invalidate();
    };
    canvas.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      ro.disconnect();
      document.removeEventListener('visibilitychange', onVis);
      canvas.removeEventListener('wheel', onWheel);
      if (raf.current) cancelAnimationFrame(raf.current);
      raf.current = 0;
    };
  }, []);

  useEffect(invalidate, [scene, hover, selected, autoRotate, reduced, dragging, anyActive, s.stats]);

  const local = (e: PointerEvent): { x: number; y: number } => {
    const r = canvasRef.current!.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  };
  const onDown = (e: PointerEvent): void => {
    if (e.button !== 0) return;
    drag.current = { x: e.clientX, y: e.clientY, moved: 0, id: e.pointerId };
    canvasRef.current?.setPointerCapture(e.pointerId);
  };
  const onMove = (e: PointerEvent): void => {
    const d = drag.current;
    if (d) {
      const dx = e.clientX - d.x;
      const dy = e.clientY - d.y;
      d.moved += Math.abs(dx) + Math.abs(dy);
      d.x = e.clientX;
      d.y = e.clientY;
      if (d.moved > 4) {
        if (!dragging) setDragging(true);
        cam.current = clampCamera({ ...cam.current, yaw: cam.current.yaw - dx * 0.006, pitch: cam.current.pitch + dy * 0.005 });
        invalidate();
        return;
      }
    }
    const p = local(e);
    const hit = hitTest(projected.current, p.x, p.y);
    const key = hit?.key ?? null;
    if (key !== hover) setHover(key);
    const tip = tipRef.current;
    if (tip) {
      tip.style.left = `${p.x}px`;
      tip.style.top = `${p.y}px`;
    }
  };
  const onUp = (e: PointerEvent): void => {
    const d = drag.current;
    drag.current = null;
    canvasRef.current?.releasePointerCapture(e.pointerId);
    if (dragging) setDragging(false);
    if (d && d.moved <= 4) {
      const p = local(e);
      const hit = hitTest(projected.current, p.x, p.y);
      selectedMapNode.value = hit ? (hit.key === selectedMapNode.value ? null : hit.key) : null;
      if (hit?.kind === 'role') selectedRole.value = hit.ref;
    }
  };
  const onKey = (e: KeyboardEvent): void => {
    const c = cam.current;
    const step: Record<string, Partial<Camera>> = {
      ArrowLeft: { yaw: c.yaw + 0.15 },
      ArrowRight: { yaw: c.yaw - 0.15 },
      ArrowUp: { pitch: c.pitch + 0.1 },
      ArrowDown: { pitch: c.pitch - 0.1 },
      '+': { distance: c.distance * 0.88 },
      '=': { distance: c.distance * 0.88 },
      '-': { distance: c.distance * 1.14 },
    };
    if (step[e.key]) {
      e.preventDefault();
      cam.current = clampCamera({ ...c, ...step[e.key] });
      invalidate();
    } else if (e.key === '0' || e.key === 'Home') {
      e.preventDefault();
      cam.current = { ...DEFAULT_CAMERA };
      invalidate();
    } else if (e.key === 'Escape') {
      selectedMapNode.value = null;
    }
  };

  const hoverNode = hover ? scene.nodes.find((n) => n.key === hover) : undefined;
  const tip = hoverNode ? describe(hoverNode, s) : null;
  const counts = `${ROLES.length} roles, ${s.skills?.length ?? 0} skills${layers.workflows ? `, ${s.workflows?.length ?? 0} workflows` : ''}${layers.servers ? `, ${new Set((s.tools ?? []).map((t) => t.server_id)).size} MCP servers` : ''}`;
  const attention = ROLES.filter((r) => s.stats[r]?.activity.tone === 'attention');

  return (
    <div class="view">
      <ViewHeader icon="globe" title="Agent Map" subtitle="The agent structure in 3D: God Mode coordinates seven specialists; skills orbit the roles that can load them. Rings show what each agent is doing now. Drag to orbit, scroll to zoom, click to inspect.">
        {attention.length ? (
          <button class="btn" onClick={() => showManager('inbox')} title="Roles with runs waiting on you">
            <Icon name="bell-dot" /> {attention.length} waiting on you
          </button>
        ) : null}
        <button class="btn" onClick={() => showManager('agents')}>
          <Icon name="hubot" /> Agents
        </button>
      </ViewHeader>
      {s.error ? <ErrorBox error={s.error} /> : null}
      <div class="map-layout">
        <div
          ref={stageRef}
          class="map-stage"
          tabIndex={0}
          aria-label={`3D agent map with ${counts}. Arrow keys rotate, plus and minus zoom, 0 resets, Escape clears the selection. The list on the right has the same nodes.`}
          onKeyDown={onKey}
        >
          <canvas
            ref={canvasRef}
            class={`map-canvas ${dragging ? 'dragging' : hover ? 'pointing' : ''}`}
            role="img"
            aria-label={`Agent map: ${counts}`}
            onPointerDown={onDown}
            onPointerMove={onMove}
            onPointerUp={onUp}
            onPointerLeave={() => !drag.current && setHover(null)}
          />
          <div class="map-toolbar" role="toolbar" aria-label="Map layers and view">
            {(
              [
                ['skills', 'Skills', 'sparkle'],
                ['workflows', 'Workflows', 'symbol-event'],
                ['servers', 'MCP servers', 'server'],
              ] as const
            ).map(([k, label, icon]) => (
              <button key={k} class={`chip ${layers[k] ? 'on' : ''}`} aria-pressed={layers[k]} onClick={() => (mapLayers.value = { ...layers, [k]: !layers[k] })}>
                <Icon name={icon} /> {label}
              </button>
            ))}
            <button
              class={`chip ${autoRotate ? 'on' : ''}`}
              aria-pressed={autoRotate}
              title={reduced ? 'Reduced motion is on in your system settings' : 'Rotate slowly when idle'}
              onClick={() => (mapAutoRotate.value = !autoRotate)}
            >
              <Icon name="sync" /> Auto-rotate
            </button>
            <button
              class="icon-btn"
              title="Reset view (0)"
              aria-label="Reset view"
              onClick={() => {
                cam.current = { ...DEFAULT_CAMERA };
                invalidate();
              }}
            >
              <Icon name="screen-normal" />
            </button>
          </div>
          {tip ? (
            <div ref={tipRef} class="map-tooltip" role="tooltip">
              <strong>{tip.title}</strong>
              <span class="muted">{tip.sub}</span>
            </div>
          ) : (
            <div ref={tipRef} style={{ display: 'none' }} />
          )}
          <Legend />
          <div class="map-hint">Drag to orbit · scroll to zoom · click to inspect</div>
          {s.loading && !s.skills ? (
            <div style={{ position: 'absolute', top: '50%', left: '50%', transform: 'translate(-50%, -50%)' }}>
              <Loading label="Loading agent structure" />
            </div>
          ) : null}
        </div>
        <aside class="map-side" aria-label="Agent map inspector">
          <Inspector s={s} />
        </aside>
      </div>
    </div>
  );
}
