// 3D model of the agent structure for the Agent Map. Pure math and data, no
// DOM, so node:test can cover layout, projection and picking.
//
// World axes: x right, y down (screen convention, so "above" is negative y),
// z away from the viewer. God Mode sits at the origin because it coordinates
// the specialists; specialists orbit it on the y = 0 plane. Skills orbit the
// roles that can load them: role-specific skills circle their specialist,
// universal skills float above the hub, God Mode-only skills circle the hub.
// Workflows and MCP servers form rings below the plane and are linked to the
// roles allowed to use them.

export interface Vec3 {
  x: number;
  y: number;
  z: number;
}

export type NodeKind = 'role' | 'skill' | 'workflow' | 'server';
export type EdgeKind = 'delegates' | 'skill' | 'workflow' | 'tool';

export interface SceneNode {
  /** Unique key, "<kind>:<ref>". */
  key: string;
  kind: NodeKind;
  /** Role id, skill name, workflow command or MCP server id. */
  ref: string;
  label: string;
  pos: Vec3;
  /** World-space radius. */
  radius: number;
  /** Role id used for coloring, or null for neutral nodes. */
  colorRole: string | null;
}

export interface SceneEdge {
  a: string;
  b: string;
  kind: EdgeKind;
  /** Primary edges are always drawn; secondary ones only when an endpoint is focused. */
  primary: boolean;
}

export interface Scene {
  nodes: SceneNode[];
  edges: SceneEdge[];
}

export interface SceneInput {
  hub: string;
  /** Specialist role ids in display order (hub excluded). */
  specialists: string[];
  /** Whether the hub may delegate to specialists (RoleProfile.can_spawn_specialists). */
  hubDelegates: boolean;
  skills: Array<{ name: string; roles: string[] }>;
  workflows: Array<{ command: string; roles: string[] }>;
  servers: Array<{ id: string; roles: string[] }>;
}

export interface Layers {
  skills: boolean;
  workflows: boolean;
  servers: boolean;
}

export const LAYOUT = {
  roleRing: 260,
  hubRadius: 34,
  roleRadius: 24,
  satelliteRing: 68,
  universalRing: 92,
  universalY: -165,
  hubSkillRing: 96,
  workflowRing: 340,
  workflowY: 175,
  serverRing: 160,
  serverY: 290,
  skillRadius: 7,
  workflowRadius: 8,
  serverRadius: 11,
} as const;

const TAU = Math.PI * 2;

function ring(n: number, i: number, phase = -Math.PI / 2): number {
  return phase + (i * TAU) / Math.max(1, n);
}

export function buildScene(input: SceneInput, layers: Layers): Scene {
  const nodes: SceneNode[] = [];
  const edges: SceneEdge[] = [];
  const rolePos = new Map<string, Vec3>();
  const roleAngle = new Map<string, number>();
  const known = new Set([input.hub, ...input.specialists]);

  rolePos.set(input.hub, { x: 0, y: 0, z: 0 });
  nodes.push({ key: `role:${input.hub}`, kind: 'role', ref: input.hub, label: input.hub, pos: { x: 0, y: 0, z: 0 }, radius: LAYOUT.hubRadius, colorRole: input.hub });
  input.specialists.forEach((r, i) => {
    const a = ring(input.specialists.length, i);
    const pos = { x: LAYOUT.roleRing * Math.cos(a), y: 0, z: LAYOUT.roleRing * Math.sin(a) };
    rolePos.set(r, pos);
    roleAngle.set(r, a);
    nodes.push({ key: `role:${r}`, kind: 'role', ref: r, label: r, pos, radius: LAYOUT.roleRadius, colorRole: r });
    if (input.hubDelegates) edges.push({ a: `role:${input.hub}`, b: `role:${r}`, kind: 'delegates', primary: true });
  });

  if (layers.skills) {
    const universal: string[] = [];
    const hubOnly: string[] = [];
    const shared: Array<{ name: string; roles: string[] }> = [];
    const byRole = new Map<string, string[]>();
    const rolesOf = new Map<string, string[]>();
    for (const s of input.skills) {
      const roles = (s.roles.length ? s.roles : [...known]).filter((r) => known.has(r));
      rolesOf.set(s.name, roles);
      const spec = roles.filter((r) => r !== input.hub);
      if (spec.length === 0) hubOnly.push(s.name);
      else if (spec.length === 1) byRole.set(spec[0]!, [...(byRole.get(spec[0]!) ?? []), s.name]);
      else if (input.specialists.every((r) => spec.includes(r))) universal.push(s.name);
      else shared.push({ name: s.name, roles: spec });
    }
    const addSkill = (name: string, pos: Vec3, colorRole: string | null): void => {
      nodes.push({ key: `skill:${name}`, kind: 'skill', ref: name, label: name, pos, radius: LAYOUT.skillRadius, colorRole });
      const roles = rolesOf.get(name) ?? [];
      const spec = roles.filter((r) => r !== input.hub);
      for (const r of roles) {
        // The short link to a skill's own specialist (or to the hub for hub-only skills) is always drawn.
        const primary = (spec.length === 1 && r === spec[0]) || (spec.length === 0 && r === input.hub);
        edges.push({ a: `skill:${name}`, b: `role:${r}`, kind: 'skill', primary });
      }
    };
    universal.sort().forEach((name, i, all) => {
      const a = ring(all.length, i, 0);
      addSkill(name, { x: LAYOUT.universalRing * Math.cos(a), y: LAYOUT.universalY, z: LAYOUT.universalRing * Math.sin(a) }, null);
    });
    hubOnly.sort().forEach((name, i, all) => {
      const a = ring(all.length, i, Math.PI / 4);
      // Above the role plane so they never cover the hub's label, which is drawn below it.
      addSkill(name, { x: LAYOUT.hubSkillRing * Math.cos(a), y: i % 2 ? -46 : -62, z: LAYOUT.hubSkillRing * Math.sin(a) }, input.hub);
    });
    for (const r of input.specialists) {
      const list = (byRole.get(r) ?? []).sort();
      const c = rolePos.get(r)!;
      const base = roleAngle.get(r) ?? 0;
      list.forEach((name, i) => {
        const a = base + ring(list.length, i, Math.PI / 2);
        addSkill(name, { x: c.x + LAYOUT.satelliteRing * Math.cos(a), y: i % 2 ? 16 : -16, z: c.z + LAYOUT.satelliteRing * Math.sin(a) }, r);
      });
    }
    shared
      .sort((a, b) => a.name.localeCompare(b.name))
      .forEach((s, i) => {
        const pts = s.roles.map((r) => rolePos.get(r)!).filter(Boolean);
        const cx = pts.reduce((t, p) => t + p.x, 0) / Math.max(1, pts.length);
        const cz = pts.reduce((t, p) => t + p.z, 0) / Math.max(1, pts.length);
        addSkill(s.name, { x: cx * 0.7, y: -70 - (i % 3) * 18, z: cz * 0.7 }, null);
      });
  }

  if (layers.workflows) {
    const list = [...input.workflows].sort((a, b) => a.command.localeCompare(b.command));
    list.forEach((w, i) => {
      const a = ring(list.length, i);
      const key = `workflow:${w.command}`;
      nodes.push({ key, kind: 'workflow', ref: w.command, label: `/${w.command}`, pos: { x: LAYOUT.workflowRing * Math.cos(a), y: LAYOUT.workflowY, z: LAYOUT.workflowRing * Math.sin(a) }, radius: LAYOUT.workflowRadius, colorRole: null });
      for (const r of w.roles) if (known.has(r)) edges.push({ a: key, b: `role:${r}`, kind: 'workflow', primary: false });
    });
  }

  if (layers.servers) {
    const list = [...input.servers].sort((a, b) => a.id.localeCompare(b.id));
    list.forEach((s, i) => {
      const a = ring(list.length, i, Math.PI / 6);
      const key = `server:${s.id}`;
      nodes.push({ key, kind: 'server', ref: s.id, label: s.id, pos: { x: LAYOUT.serverRing * Math.cos(a), y: LAYOUT.serverY, z: LAYOUT.serverRing * Math.sin(a) }, radius: LAYOUT.serverRadius, colorRole: null });
      for (const r of new Set(s.roles)) if (known.has(r)) edges.push({ a: key, b: `role:${r}`, kind: 'tool', primary: false });
    });
  }

  return { nodes, edges };
}

// ---------------------------------------------------------------- Camera

export interface Camera {
  /** Rotation around the vertical axis, radians. */
  yaw: number;
  /** Tilt; positive looks down onto the role plane. */
  pitch: number;
  /** Distance from the camera to the origin. */
  distance: number;
}

export const CAMERA_LIMITS = { minPitch: -1.25, maxPitch: 1.25, minDistance: 360, maxDistance: 1800 } as const;
export const DEFAULT_CAMERA: Camera = { yaw: 0.35, pitch: 0.42, distance: 920 };
const NEAR = 40;

export function clampCamera(c: Camera): Camera {
  const yaw = ((c.yaw % TAU) + TAU) % TAU;
  return {
    yaw,
    pitch: Math.min(CAMERA_LIMITS.maxPitch, Math.max(CAMERA_LIMITS.minPitch, c.pitch)),
    distance: Math.min(CAMERA_LIMITS.maxDistance, Math.max(CAMERA_LIMITS.minDistance, c.distance)),
  };
}

export interface Viewport {
  width: number;
  height: number;
}

export interface Projected {
  x: number;
  y: number;
  /** Distance along the view axis; larger is farther. */
  depth: number;
  /** Screen pixels per world unit at this depth. */
  scale: number;
}

export function focalLength(v: Viewport): number {
  return Math.min(v.width, v.height) * 1.15;
}

/** Perspective projection to screen pixels, or null when the point is behind the near plane. */
export function project(p: Vec3, cam: Camera, v: Viewport): Projected | null {
  const cy = Math.cos(cam.yaw);
  const sy = Math.sin(cam.yaw);
  const x1 = p.x * cy - p.z * sy;
  const z1 = p.x * sy + p.z * cy;
  const cp = Math.cos(cam.pitch);
  const sp = Math.sin(cam.pitch);
  const y2 = p.y * cp - z1 * sp;
  const z2 = p.y * sp + z1 * cp;
  const depth = z2 + cam.distance;
  if (depth < NEAR) return null;
  const f = focalLength(v);
  const scale = f / depth;
  return { x: v.width / 2 + x1 * scale, y: v.height / 2 + y2 * scale, depth, scale };
}

export interface ProjectedNode {
  node: SceneNode;
  p: Projected;
  /** On-screen radius in pixels. */
  r: number;
}

/** Projects every visible node, sorted far to near (painter's order). */
export function projectScene(nodes: SceneNode[], cam: Camera, v: Viewport): ProjectedNode[] {
  const out: ProjectedNode[] = [];
  for (const node of nodes) {
    const p = project(node.pos, cam, v);
    if (p) out.push({ node, p, r: Math.max(2, node.radius * p.scale) });
  }
  return out.sort((a, b) => b.p.depth - a.p.depth);
}

/** The nearest node under the pointer, with a few pixels of slack for small targets. */
export function hitTest(projected: ProjectedNode[], x: number, y: number, slack = 4): SceneNode | null {
  let best: ProjectedNode | null = null;
  for (const pn of projected) {
    const dx = pn.p.x - x;
    const dy = pn.p.y - y;
    const reach = pn.r + slack;
    if (dx * dx + dy * dy <= reach * reach && (!best || pn.p.depth < best.p.depth)) best = pn;
  }
  return best?.node ?? null;
}

/** Keys of the focused node and everything directly linked to it. */
export function neighborhood(edges: SceneEdge[], key: string | null): Set<string> {
  const out = new Set<string>();
  if (!key) return out;
  out.add(key);
  for (const e of edges) {
    if (e.a === key) out.add(e.b);
    else if (e.b === key) out.add(e.a);
  }
  return out;
}

/** Points of a horizontal circle (for drawing orbit guides). */
export function orbit(radius: number, y: number, segments = 72): Vec3[] {
  return Array.from({ length: segments + 1 }, (_, i) => {
    const a = (i / segments) * TAU;
    return { x: radius * Math.cos(a), y, z: radius * Math.sin(a) };
  });
}
