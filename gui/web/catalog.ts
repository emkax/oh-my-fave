// Skill catalog helpers shared by the Skills view, the Agent Map and the side
// panels. Pure, so node:test can import it.
//
// Compatibility contract with the runtimes: `ohmyfave skills list` and the
// native agent (`harness-agent/src/resources.rs`) both read
// `compatible_roles` from skills/<name>/skill-manifest.toml. The native agent
// only expands `/skill:<name>` when the session's role is in that list (an
// empty list means unrestricted). Anything else is sent to the model as plain
// text, so the GUI must only ever dispatch a skill to a compatible role.

import { HUB_ROLE, ROLES, SPECIALISTS } from './roles.ts';

export interface SkillSummary {
  name: string;
  description: string;
  compatible_roles: string[];
  estimated_tokens: number;
  skill_dir: string;
  tags: string[];
  version?: string;
}

/** Same rule as harness-context `validate_skill_name`: lowercase ASCII letters, digits and '-'. */
const SKILL_NAME = /^[a-z0-9][a-z0-9-]{0,63}$/;

export function isSkillName(name: string): boolean {
  return SKILL_NAME.test(name);
}

/** The exact text typed into an agent session to run a skill. */
export function skillCommand(name: string): string {
  if (!isSkillName(name)) throw new Error(`invalid skill name: ${JSON.stringify(name)}`);
  return `/skill:${name}`;
}

/** Roles that may run the skill. An empty manifest list means every role, as in the native agent. */
export function skillRoles(s: Pick<SkillSummary, 'compatible_roles'>): string[] {
  const roles = s.compatible_roles.filter((r) => ROLES.includes(r));
  return s.compatible_roles.length === 0 ? [...ROLES] : roles;
}

export function isCompatible(s: Pick<SkillSummary, 'compatible_roles'>, role: string): boolean {
  return skillRoles(s).includes(role);
}

export type SkillScope = 'universal' | 'role' | 'shared' | 'hub' | 'none';

/**
 * universal: every specialist can load it; role: exactly one specialist (plus
 * God Mode); shared: several but not all specialists; hub: God Mode only;
 * none: no built-in role (for example a custom role only).
 */
export function skillScope(s: Pick<SkillSummary, 'compatible_roles'>): SkillScope {
  const roles = skillRoles(s);
  const specialists = roles.filter((r) => r !== HUB_ROLE);
  if (specialists.length === 0) return roles.includes(HUB_ROLE) ? 'hub' : 'none';
  if (specialists.length === 1) return 'role';
  if (SPECIALISTS.every((r) => specialists.includes(r))) return 'universal';
  return 'shared';
}

/** The specialist a skill belongs to, for grouping and coloring; null for universal or shared skills. */
export function primaryRole(s: Pick<SkillSummary, 'compatible_roles'>): string | null {
  const scope = skillScope(s);
  if (scope === 'hub') return HUB_ROLE;
  if (scope === 'role') return skillRoles(s).find((r) => r !== HUB_ROLE) ?? null;
  return null;
}

/**
 * The role to run a skill in. Uses the preferred role when it is compatible;
 * otherwise the skill's own specialist, then any compatible specialist, then
 * God Mode. Returns null only if no built-in role may run it.
 */
export function resolveSkillRole(s: Pick<SkillSummary, 'compatible_roles'>, preferred: string | null | undefined): string | null {
  const roles = skillRoles(s);
  if (preferred && roles.includes(preferred)) return preferred;
  return primaryRole(s) ?? roles.find((r) => r !== HUB_ROLE) ?? (roles.includes(HUB_ROLE) ? HUB_ROLE : null);
}

export interface SkillGroup {
  id: string;
  /** Role id for role groups, else null. */
  role: string | null;
  title: string;
  skills: SkillSummary[];
}

/** Universal first, then one group per specialist in role order, then shared, then God Mode only. Names sorted within a group. */
export function groupSkills(skills: SkillSummary[]): SkillGroup[] {
  const sorted = [...skills].sort((a, b) => a.name.localeCompare(b.name));
  const groups: SkillGroup[] = [{ id: 'universal', role: null, title: 'Universal', skills: sorted.filter((s) => skillScope(s) === 'universal') }];
  for (const r of SPECIALISTS) groups.push({ id: r, role: r, title: r, skills: sorted.filter((s) => skillScope(s) === 'role' && primaryRole(s) === r) });
  groups.push({ id: 'shared', role: null, title: 'Shared', skills: sorted.filter((s) => skillScope(s) === 'shared') });
  groups.push({ id: HUB_ROLE, role: HUB_ROLE, title: HUB_ROLE, skills: sorted.filter((s) => skillScope(s) === 'hub') });
  groups.push({ id: 'none', role: null, title: 'No built-in role', skills: sorted.filter((s) => skillScope(s) === 'none') });
  return groups.filter((g) => g.skills.length > 0);
}

/** Number of skills each role can load. */
export function coverage(skills: SkillSummary[]): Record<string, number> {
  const out: Record<string, number> = Object.fromEntries(ROLES.map((r) => [r, 0]));
  for (const s of skills) for (const r of skillRoles(s)) out[r] = (out[r] ?? 0) + 1;
  return out;
}

export function matchesSkill(s: SkillSummary, needle: string): boolean {
  const n = needle.trim().toLowerCase();
  if (!n) return true;
  return s.name.includes(n) || s.description.toLowerCase().includes(n) || s.tags.some((t) => t.toLowerCase().includes(n));
}

/** Workspace-relative skill folder (forward slashes), or null when the skill lives outside the workspace. */
export function relativeSkillPath(skillDir: string, workspace: string): string | null {
  const normDir = skillDir.replace(/\\/g, '/');
  const normWs = workspace.replace(/\\/g, '/').replace(/\/+$/, '');
  if (!normWs) return null;
  if (normDir.toLowerCase().startsWith(`${normWs.toLowerCase()}/`)) {
    return normDir.slice(normWs.length + 1);
  }
  const idx = normDir.lastIndexOf('/skills/');
  if (idx >= 0) return normDir.slice(idx + 1);
  return null;
}
