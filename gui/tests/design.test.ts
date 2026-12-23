import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { coverage, groupSkills, isCompatible, isSkillName, primaryRole, resolveSkillRole, skillCommand, skillRoles, skillScope, type SkillSummary } from '../web/catalog.ts';
import { HUB_ROLE, ROLE_INFO, ROLES, SPECIALISTS } from '../web/roles.ts';
import { agentActivity, approvalState, decisionState, sessionState, statusInfo, TONES } from '../web/status.ts';
import { buildScene, CAMERA_LIMITS, clampCamera, DEFAULT_CAMERA, hitTest, LAYOUT, neighborhood, project, projectScene, type SceneInput } from '../web/viz/scene.ts';

// ---------------------------------------------------------------- status model

// Every variant of the Rust enums, as serialized (serde snake_case).
const RUST_ENUMS: Record<string, { kind: Parameters<typeof statusInfo>[1]; values: string[] }> = {
  WorkflowRunState: { kind: 'workflow', values: ['queued', 'running', 'waiting_input', 'waiting_approval', 'paused', 'verifying', 'succeeded', 'failed', 'blocked', 'cancelled', 'interrupted'] },
  StageStatus: { kind: 'stage', values: ['pending', 'running', 'verified', 'skipped', 'blocked', 'failed', 'cancelled'] },
  WorkflowOutcomeVerdict: { kind: 'verdict', values: ['pending', 'clean_pass', 'changes_requested', 'inconclusive', 'blocked', 'rejected', 'ready', 'not_ready', 'completed'] },
  TicketStatus: { kind: 'ticket', values: ['draft', 'approved', 'queued', 'running', 'implementation_ready', 'testing', 'review_ready', 'done', 'blocked', 'failed', 'canceled'] },
  PlanStatus: { kind: 'plan', values: ['draft', 'approved', 'superseded', 'rejected'] },
  RunStatus: { kind: 'run', values: ['pending', 'running', 'paused', 'completed', 'blocked', 'failed', 'canceled'] },
  GateVerdict: { kind: 'gate', values: ['passed', 'failed', 'blocked'] },
  OutboxStatus: { kind: 'outbox', values: ['pending', 'in_flight', 'succeeded', 'conflict', 'failed'] },
};

test('every Rust state variant has a known tone, icon and label', () => {
  for (const [name, { kind, values }] of Object.entries(RUST_ENUMS)) {
    for (const v of values) {
      const s = statusInfo(v, kind);
      assert.ok(s.known, `${name}::${v} is not mapped`);
      assert.ok(TONES.includes(s.tone), `${name}::${v} has tone ${s.tone}`);
      assert.ok(s.icon && s.label && s.hint, `${name}::${v} is missing icon, label or hint`);
    }
  }
});

test('spinners are reserved for work that is executing', () => {
  for (const { kind, values } of Object.values(RUST_ENUMS)) {
    for (const v of values) {
      const s = statusInfo(v, kind);
      assert.equal(s.spin, ['running', 'verifying', 'testing', 'in_flight'].includes(v), `${kind}:${v} spin=${s.spin}`);
    }
  }
  // These used to spin or look finished although nothing was running or done.
  assert.equal(statusInfo('queued', 'workflow').tone, 'queued');
  assert.equal(statusInfo('implementation_ready', 'ticket').tone, 'queued');
  assert.equal(statusInfo('implementation_ready', 'ticket').spin, false);
  assert.equal(statusInfo('review_ready', 'ticket').tone, 'attention');
  assert.equal(statusInfo('approved', 'ticket').tone, 'queued', 'an approved ticket is not done');
});

test('states that differ in meaning have different icons', () => {
  const icon = (v: string, k?: Parameters<typeof statusInfo>[1]) => statusInfo(v, k).icon;
  assert.notEqual(icon('blocked'), icon('failed'));
  assert.notEqual(icon('cancelled'), icon('blocked'), 'cancelled used to share the blocked icon');
  assert.notEqual(icon('paused'), icon('waiting_approval'));
  assert.notEqual(icon('waiting_input'), icon('waiting_approval'));
  assert.notEqual(icon('queued'), icon('running'));
  assert.equal(statusInfo('blocked').tone, 'blocked');
  assert.equal(statusInfo('failed').tone, 'failed');
});

test('unknown and empty states are reported as unknown, not guessed', () => {
  const s = statusInfo('frobnicated');
  assert.equal(s.known, false);
  assert.equal(s.tone, 'idle');
  assert.equal(s.icon, 'question');
  assert.equal(s.label, 'Frobnicated');
  assert.equal(statusInfo(undefined).known, false);
  assert.equal(statusInfo('').label, 'No state');
});

test('state normalization accepts PascalCase and dashes', () => {
  assert.equal(statusInfo('WaitingApproval').label, 'Needs approval');
  assert.equal(statusInfo('not-ready', 'verdict').label, 'Not ready');
});

test('policy decisions, approvals and sessions map to their own meanings', () => {
  assert.equal(decisionState('Allow'), 'allow');
  assert.equal(decisionState('RequireApproval'), 'needs_approval');
  assert.equal(decisionState('Deny: write outside scope'), 'deny');
  assert.equal(statusInfo('deny', 'decision').label, 'Denied');
  const now = Date.parse('2026-12-23T00:00:00Z');
  assert.equal(approvalState({ consumed_at: null, expires_at: '2026-12-23T04:00:00Z' }, now), 'active');
  assert.equal(approvalState({ consumed_at: '2026-12-22T01:00:00Z', expires_at: '2026-12-23T04:00:00Z' }, now), 'consumed');
  assert.equal(approvalState({ consumed_at: null, expires_at: '2026-12-22T00:00:00Z' }, now), 'expired');
  // An unused approval is granted, not "waiting for approval".
  assert.equal(statusInfo('active', 'approval').tone, 'ok');
  assert.equal(sessionState({ exited: false, exitCode: null }, false), 'live');
  assert.equal(sessionState({ exited: false, exitCode: null }, true), 'activity');
  assert.equal(sessionState({ exited: true, exitCode: 0 }, true), 'exited');
  assert.equal(sessionState({ exited: true, exitCode: 2 }, false), 'failed');
});

test('agent activity prioritizes operator decisions, then work, then problems', () => {
  assert.equal(agentActivity({ liveSessions: 1, waitingRuns: 1, activeRuns: 1 }).label, 'Needs you');
  const working = agentActivity({ liveSessions: 0, waitingRuns: 0, activeRuns: 2 });
  assert.equal(working.tone, 'active');
  assert.equal(working.spin, true);
  assert.equal(agentActivity({ liveSessions: 1, waitingRuns: 0, activeRuns: 0 }).spin, false, 'an open terminal is not proof of work');
  assert.equal(agentActivity({ liveSessions: 0, waitingRuns: 0, activeRuns: 0, queuedRuns: 1 }).tone, 'queued');
  assert.equal(agentActivity({ liveSessions: 0, waitingRuns: 0, activeRuns: 0, lastState: 'blocked' }).label, 'Last run blocked');
  assert.equal(agentActivity({ liveSessions: 0, waitingRuns: 0, activeRuns: 0, lastState: 'succeeded' }).label, 'Idle');
  assert.equal(agentActivity({ liveSessions: 0, waitingRuns: 0, activeRuns: 0 }).tone, 'idle');
});

// ---------------------------------------------------------------- roles

const STATUS_HEX = ['#4ade80', '#60a5fa', '#fbbf24', '#f87171'];

test('the eight roles have distinct colors that stay clear of the status colors', () => {
  assert.equal(ROLES.length, 8);
  assert.deepEqual(new Set(SPECIALISTS).has(HUB_ROLE), false);
  const colors = ROLES.map((r) => ROLE_INFO[r]!.color.toLowerCase());
  assert.equal(new Set(colors).size, 8);
  const rgb = (h: string) => [1, 3, 5].map((i) => Number.parseInt(h.slice(i, i + 2), 16));
  for (const c of colors) {
    for (const s of STATUS_HEX) {
      const d = Math.hypot(...rgb(c).map((v, i) => v - rgb(s)[i]!));
      assert.ok(d > 60, `role color ${c} is too close to status color ${s} (${d.toFixed(0)})`);
    }
  }
});

// ---------------------------------------------------------------- skills

const skill = (name: string, roles: string[]): SkillSummary => ({ name, description: '', compatible_roles: roles, estimated_tokens: 10, skill_dir: `/ws/skills/${name}`, tags: [] });

test('skill scope, primary role and grouping', () => {
  const be = skill('be-only', ['back-end', 'god-mode']);
  const uni = skill('uni', [...ROLES]);
  const gm = skill('gm-only', ['god-mode']);
  const shared = skill('two', ['back-end', 'front-end', 'god-mode']);
  const open = skill('open', []);
  assert.equal(skillScope(be), 'role');
  assert.equal(primaryRole(be), 'back-end');
  assert.equal(skillScope(uni), 'universal');
  assert.equal(skillScope(gm), 'hub');
  assert.equal(primaryRole(gm), 'god-mode');
  assert.equal(skillScope(shared), 'shared');
  assert.equal(skillScope(open), 'universal', 'an empty manifest list means unrestricted, as in the native agent');
  assert.deepEqual(skillRoles(open), ROLES);
  const groups = groupSkills([gm, shared, be, uni]);
  assert.deepEqual(groups.map((g) => g.id), ['universal', 'back-end', 'shared', 'god-mode']);
  assert.deepEqual(coverage([be, uni])['back-end'], 2);
  assert.deepEqual(coverage([be, uni])['front-end'], 1);
});

test('skills are only dispatched to roles that can load them', () => {
  const be = skill('be-only', ['back-end', 'god-mode']);
  assert.equal(resolveSkillRole(be, 'back-end'), 'back-end');
  assert.equal(resolveSkillRole(be, 'god-mode'), 'god-mode');
  assert.equal(resolveSkillRole(be, 'front-end'), 'back-end', 'falls back to the skill owner, not the incompatible selection');
  assert.equal(resolveSkillRole(skill('gm-only', ['god-mode']), 'testing'), 'god-mode');
  assert.equal(resolveSkillRole(skill('custom', ['custom-role']), 'testing'), null);
  assert.equal(skillScope(skill('custom', ['custom-role'])), 'none');
  assert.equal(isCompatible(be, 'front-end'), false);
});

test('skill commands only accept harness skill names', () => {
  assert.equal(skillCommand('backend-api-design'), '/skill:backend-api-design');
  for (const bad of ['', 'A', 'x y', 'x\r/quit', '../x', '-x', 'x;rm']) {
    assert.equal(isSkillName(bad), false, JSON.stringify(bad));
    assert.throws(() => skillCommand(bad));
  }
});

/** Same parsing as harness-agent `read_manifest_roles` and `frontmatter` name lookup. */
function agentView(dir: string): { name: string; roles: string[] } {
  const manifest = readFileSync(join(dir, 'skill-manifest.toml'), 'utf8');
  const line = manifest.split(/\r?\n/).map((l) => l.trim()).find((l) => /^compatible_roles\s*=/.test(l)) ?? '';
  const inner = line.replace(/^compatible_roles\s*=\s*\[/, '').replace(/\]\s*$/, '');
  const roles = inner.split(',').map((s) => s.trim().replace(/^["']|["']$/g, '')).filter(Boolean);
  const md = readFileSync(join(dir, 'SKILL.md'), 'utf8');
  const fm = /^---\r?\n([\s\S]*?)\r?\n---/.exec(md)?.[1] ?? '';
  const name = /^name:\s*["']?([^"'\r\n]+)["']?\s*$/m.exec(fm)?.[1]?.trim() ?? dir.split(/[\\/]/).pop()!;
  return { name, roles };
}

test('all repository skills resolve to a role the native agent will expand, from every selected role', () => {
  const root = fileURLToPath(new URL('../../skills/', import.meta.url));
  const dirs = readdirSync(root, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => join(root, d.name));
  assert.equal(dirs.length, 29, 'the repository ships 29 skills');
  let checks = 0;
  for (const dir of dirs) {
    const { name, roles } = agentView(dir);
    assert.ok(isSkillName(name), `${name} is a valid skill name`);
    assert.ok(roles.length > 0, `${name} declares compatible_roles`);
    const s = skill(name, roles);
    for (const preferred of ROLES) {
      const used = resolveSkillRole(s, preferred);
      assert.ok(used && roles.includes(used), `${name} from ${preferred} resolved to ${used}`);
      if (roles.includes(preferred)) assert.equal(used, preferred, `${name} keeps the selected compatible role`);
      checks++;
    }
  }
  assert.equal(checks, 29 * 8);
});

// ---------------------------------------------------------------- 3D scene

const INPUT: SceneInput = {
  hub: 'god-mode',
  specialists: SPECIALISTS,
  hubDelegates: true,
  skills: [
    { name: 'uni-a', roles: [...ROLES] },
    { name: 'uni-b', roles: [...ROLES] },
    { name: 'be-a', roles: ['back-end', 'god-mode'] },
    { name: 'be-b', roles: ['back-end', 'god-mode'] },
    { name: 'gm-a', roles: ['god-mode'] },
  ],
  workflows: [{ command: 'plan', roles: ['project-manager', 'god-mode'] }],
  servers: [{ id: 'local-workspace', roles: ['back-end', 'front-end'] }],
};
const ALL = { skills: true, workflows: true, servers: true };
const VIEW = { width: 1000, height: 700 };

test('scene layout is deterministic with unique keys and the hub at the center', () => {
  const a = buildScene(INPUT, ALL);
  const b = buildScene(INPUT, ALL);
  assert.deepEqual(a, b);
  const keys = a.nodes.map((n) => n.key);
  assert.equal(new Set(keys).size, keys.length);
  assert.equal(a.nodes.length, 8 + 5 + 1 + 1);
  const hub = a.nodes.find((n) => n.key === 'role:god-mode')!;
  assert.deepEqual(hub.pos, { x: 0, y: 0, z: 0 });
  for (const r of SPECIALISTS) {
    const n = a.nodes.find((x) => x.key === `role:${r}`)!;
    assert.ok(Math.abs(Math.hypot(n.pos.x, n.pos.z) - LAYOUT.roleRing) < 1e-9);
  }
  assert.equal(a.edges.filter((e) => e.kind === 'delegates').length, 7);
});

test('skills sit where their compatibility says', () => {
  const s = buildScene(INPUT, ALL);
  const at = (k: string) => s.nodes.find((n) => n.key === k)!.pos;
  assert.ok(at('skill:uni-a').y < 0 && at('skill:uni-b').y < 0, 'universal skills float above the hub');
  const be = at('role:back-end');
  for (const k of ['skill:be-a', 'skill:be-b']) {
    const p = at(k);
    assert.ok(Math.hypot(p.x - be.x, p.z - be.z) <= LAYOUT.satelliteRing + 1e-9, `${k} orbits back-end`);
  }
  assert.ok(Math.hypot(at('skill:gm-a').x, at('skill:gm-a').z) <= LAYOUT.hubSkillRing + 1e-9);
  // Every compatibility is an edge; only the owner link is primary.
  const beEdges = s.edges.filter((e) => e.a === 'skill:be-a');
  assert.deepEqual(beEdges.map((e) => [e.b, e.primary]), [['role:back-end', true], ['role:god-mode', false]]);
  assert.equal(s.edges.filter((e) => e.a === 'skill:uni-a').length, 8);
  assert.ok(s.edges.filter((e) => e.a === 'skill:uni-a').every((e) => !e.primary));
});

test('layers can be hidden and the hub may be shown without delegation', () => {
  const s = buildScene({ ...INPUT, hubDelegates: false }, { skills: false, workflows: false, servers: false });
  assert.deepEqual([...new Set(s.nodes.map((n) => n.kind))], ['role']);
  assert.equal(s.edges.length, 0);
});

test('projection: origin at center, nearer is bigger, behind the camera is culled', () => {
  const o = project({ x: 0, y: 0, z: 0 }, DEFAULT_CAMERA, VIEW)!;
  assert.ok(Math.abs(o.x - 500) < 1e-9 && Math.abs(o.y - 350) < 1e-9);
  const cam = { yaw: 0, pitch: 0, distance: 1000 };
  const near = project({ x: 100, y: 0, z: -300 }, cam, VIEW)!;
  const far = project({ x: 100, y: 0, z: 300 }, cam, VIEW)!;
  assert.ok(near.scale > far.scale);
  assert.ok(near.x > far.x, 'the same x offset spreads wider when closer');
  assert.equal(project({ x: 0, y: 0, z: -2000 }, cam, VIEW), null);
  // Looking down: the near side of the ring appears lower on screen than the far side.
  const down = { yaw: 0, pitch: 0.5, distance: 1000 };
  assert.ok(project({ x: 0, y: 0, z: -200 }, down, VIEW)!.y > project({ x: 0, y: 0, z: 200 }, down, VIEW)!.y);
});

test('painter order and picking prefer the nearest node', () => {
  const s = buildScene(INPUT, ALL);
  const cam = { yaw: 0, pitch: 0, distance: 1000 };
  const pn = projectScene(s.nodes, cam, VIEW);
  for (let i = 1; i < pn.length; i++) assert.ok(pn[i - 1]!.p.depth >= pn[i]!.p.depth);
  // Straight on, Project Manager (angle -90deg, z = -260) is in front of the hub and wins the pick.
  const center = pn.find((x) => x.node.key === 'role:god-mode')!;
  assert.equal(hitTest(pn, center.p.x, center.p.y)?.key, 'role:project-manager');
  // Tilted down, the hub is clear.
  const tilted = projectScene(s.nodes, { yaw: 0, pitch: 0.5, distance: 1000 }, VIEW);
  const hub = tilted.find((x) => x.node.key === 'role:god-mode')!;
  assert.equal(hitTest(tilted, hub.p.x, hub.p.y)?.key, 'role:god-mode');
  assert.equal(hitTest(pn, -50, -50), null);
  // Two nodes stacked on the view axis: the nearer one wins.
  const stacked = projectScene(
    [
      { key: 'a', kind: 'role', ref: 'a', label: 'a', pos: { x: 0, y: 0, z: 200 }, radius: 30, colorRole: null },
      { key: 'b', kind: 'role', ref: 'b', label: 'b', pos: { x: 0, y: 0, z: -200 }, radius: 30, colorRole: null },
    ],
    cam,
    VIEW,
  );
  assert.equal(hitTest(stacked, 500, 350)?.key, 'b');
});

test('camera clamps pitch and zoom and wraps yaw', () => {
  const c = clampCamera({ yaw: -0.5, pitch: 9, distance: 1 });
  assert.ok(c.yaw >= 0 && c.yaw < Math.PI * 2);
  assert.equal(c.pitch, CAMERA_LIMITS.maxPitch);
  assert.equal(c.distance, CAMERA_LIMITS.minDistance);
  assert.equal(clampCamera({ yaw: 0, pitch: -9, distance: 1e6 }).distance, CAMERA_LIMITS.maxDistance);
});

test('neighborhood returns the node and its direct links', () => {
  const s = buildScene(INPUT, ALL);
  const n = neighborhood(s.edges, 'skill:be-a');
  assert.deepEqual([...n].sort(), ['role:back-end', 'role:god-mode', 'skill:be-a']);
  assert.equal(neighborhood(s.edges, null).size, 0);
});
