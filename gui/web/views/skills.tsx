// Agent Manager > Skills: every SKILL.md package, which roles can load it,
// and a one-click run in a compatible agent session.
//
// Data: GET /api/skills (ohmyfave skills list --skills-dir=./skills). Running
// a skill types /skill:<name> into an agent session of a role listed in the
// skill's compatible_roles (see catalog.ts for why that matters).

import type { CSSProperties, JSX } from 'preact';
import { useState } from 'preact/hooks';
import { SLUG, SLUG_HINT } from '../actions.ts';
import { api } from '../api.ts';
import {
  coverage,
  groupSkills,
  isCompatible,
  matchesSkill,
  primaryRole,
  relativeSkillPath,
  resolveSkillRole,
  skillCommand,
  skillRoles,
  skillScope,
  type SkillScope,
  type SkillSummary,
} from '../catalog.ts';
import { runSkill } from '../commands.ts';
import { HUB_ROLE, ROLE_INFO, ROLES } from '../roles.ts';
import { mapLayers, notify, openFile, prompt, selectedMapNode, selectedRole, selectedSkill, showManager, status } from '../state.ts';
import { CliLine, Empty, ErrorBox, Icon, Loading, RoleChip, useApi } from '../ui.tsx';
import { ViewHeader } from './common.tsx';

const SCOPE: Record<SkillScope, { label: string; hint: string; color: string }> = {
  universal: { label: 'Universal', hint: 'Every role can load it.', color: '#fab80c' },
  role: { label: 'Role', hint: 'One specialist (and God Mode) can load it.', color: '#c9d1e3' },
  shared: { label: 'Shared', hint: 'Several specialists can load it.', color: '#9ba8c6' },
  hub: { label: 'God Mode', hint: 'Only God Mode can load it.', color: '#ea7a2e' },
  none: { label: 'No built-in role', hint: 'compatible_roles lists no built-in role, so no session here can run it.', color: '#8b8f98' },
};

const FILTERS: Array<[SkillScope | 'all', string]> = [
  ['all', 'All'],
  ['universal', 'Universal'],
  ['role', 'Role-specific'],
  ['shared', 'Shared'],
  ['hub', 'God Mode only'],
];

/** Creates skills/<name>/ via `ohmyfave skills scaffold`; returns the new skill name. */
export async function scaffoldSkill(role: string): Promise<string | null> {
  const v = await prompt({
    title: 'New skill package',
    body: 'Creates skills/<name>/SKILL.md and skill-manifest.toml with a SHA-256 digest. Skills add context for a role; they never grant permissions.',
    fields: [
      { name: 'name', label: 'Name', placeholder: 'custom-lint', pattern: SLUG, patternHint: SLUG_HINT, required: true },
      { name: 'role', label: 'Role', value: role, options: ROLES.map((r) => ({ value: r, label: ROLE_INFO[r]?.label ?? r })) },
      { name: 'description', label: 'Description', value: 'Custom scoped role skill package.', required: true },
    ],
    submitLabel: 'Create skill',
    cli: (v) => `ohmyfave skills scaffold ${v.name || '…'} --role=${v.role} --description='${(v.description ?? '').replace(/'/g, `'\\''`)}' --out=./skills`,
  });
  if (!v) return null;
  const r = await api.post<{ name: string; skill_dir: string }>('/api/skills/scaffold', v);
  if (!r.ok || !r.data) {
    notify('error', 'Skill was not created', r.error, r.cli);
    return null;
  }
  notify('success', `Skill ${r.data.name} created`, undefined, r.cli);
  const p = relativeSkillPath(r.data.skill_dir, status.value?.workspace ?? '');
  if (p) openFile(`${p}/SKILL.md`);
  return r.data.name;
}

function TokenBar({ value, max }: { value: number; max: number }): JSX.Element {
  return (
    <div class="row gap" title={`About ${value} tokens for this skill's name and description in the role's skill index. The full SKILL.md is loaded only when the skill runs.`}>
      <div class="meter grow">
        <div style={{ width: `${Math.max(4, (value / Math.max(1, max)) * 100)}%` }} />
      </div>
      <span class="muted small nowrap" style={{ minWidth: '36px', textAlign: 'right' }}>
        ~{value}t
      </span>
    </div>
  );
}

async function run(skill: SkillSummary, role: string): Promise<void> {
  const used = await runSkill(skill, role, { stayInManager: true });
  if (used) showManager('agents');
}

function SkillDetail({ skill }: { skill: SkillSummary }): JSX.Element {
  const ws = status.value?.workspace ?? '';
  const rel = relativeSkillPath(skill.skill_dir, ws);
  const roles = skillRoles(skill);
  const scope = skillScope(skill);
  const [runAs, setRunAs] = useState<string | null>(resolveSkillRole(skill, selectedRole.value));
  const target = runAs && roles.includes(runAs) ? runAs : resolveSkillRole(skill, selectedRole.value);
  const owner = primaryRole(skill);
  return (
    <aside class="skill-detail" aria-label={`Skill ${skill.name}`}>
      <div class="row gap wrap">
        <span class="tag scope-tag" style={{ color: SCOPE[scope].color }} title={SCOPE[scope].hint}>
          {SCOPE[scope].label}
        </span>
        {skill.version ? <span class="muted small">v{skill.version}</span> : null}
        <span class="grow" />
        <span class="token-pill" title="Estimated index tokens (name and description)">~{skill.estimated_tokens}t</span>
      </div>
      <h2>{skill.name}</h2>
      <div class="muted">{skill.description}</div>
      {skill.tags.length ? (
        <div class="row gap wrap">
          {skill.tags.map((t) => (
            <span key={t} class="tag">
              {t}
            </span>
          ))}
        </div>
      ) : null}
      <div class="section-title">Who can load it</div>
      <div class="role-grid">
        {ROLES.map((r) => {
          const yes = roles.includes(r);
          return (
            <div key={r} class={`role-cell ${yes ? 'yes' : 'no'}`} style={{ '--role': ROLE_INFO[r]?.color } as CSSProperties}>
              <span class="role-dot">{ROLE_INFO[r]?.short}</span>
              <span class="ellipsis">{ROLE_INFO[r]?.label}</span>
              <Icon name={yes ? 'check' : 'dash'} />
              <span class="sr-only">{yes ? 'can load' : 'cannot load'}</span>
            </div>
          );
        })}
      </div>
      {owner && owner !== HUB_ROLE ? <div class="muted small">Written for {ROLE_INFO[owner]?.label}. God Mode can also load it to coordinate.</div> : null}
      <div class="section-title">Run it</div>
      {target ? (
        <>
          <label class="field">
            <span>Agent session role</span>
            <select value={target} onChange={(e) => setRunAs(e.currentTarget.value)}>
              {roles.map((r) => (
                <option key={r} value={r}>
                  {ROLE_INFO[r]?.label ?? r}
                </option>
              ))}
            </select>
          </label>
          {!isCompatible(skill, selectedRole.value) ? (
            <div class="hint warn">
              <Icon name="info" /> Your selected role, {ROLE_INFO[selectedRole.value]?.label}, cannot load this skill. It will run as {ROLE_INFO[target]?.label} instead.
            </div>
          ) : null}
          <button class="btn primary" onClick={() => void run(skill, target)}>
            <Icon name="play" /> Run {skillCommand(skill.name)} as {ROLE_INFO[target]?.short ?? target}
          </button>
          <div class="muted small">Types {skillCommand(skill.name)} into a {ROLE_INFO[target]?.label} agent session (opening one if needed) and shows it in Agents.</div>
        </>
      ) : (
        <div class="hint warn">
          <Icon name="warning" /> No built-in role is listed in this skill's compatible_roles, so no agent session here can run it.
        </div>
      )}
      <div class="row gap wrap">
        {rel ? (
          <>
            <button class="btn small" onClick={() => openFile(`${rel}/SKILL.md`)}>
              <Icon name="book" /> Open SKILL.md
            </button>
            <button class="btn small" onClick={() => openFile(`${rel}/skill-manifest.toml`)}>
              <Icon name="file-code" /> Manifest
            </button>
          </>
        ) : null}
        <button
          class="btn small"
          onClick={() => {
            mapLayers.value = { ...mapLayers.value, skills: true };
            selectedMapNode.value = `skill:${skill.name}`;
            showManager('map');
          }}
        >
          <Icon name="globe" /> Show in Agent Map
        </button>
      </div>
      <CliLine cli={`ohmyfave skills list --skills-dir=./skills --role=${target ?? HUB_ROLE}`} />
    </aside>
  );
}

export function SkillsView(): JSX.Element {
  const { data, error, loading, reload } = useApi<SkillSummary[]>('/api/skills');
  const [query, setQuery] = useState('');
  const [scope, setScope] = useState<SkillScope | 'all'>('all');
  const [roleFilter, setRoleFilter] = useState<string | null>(null);
  const skills = data ?? [];
  const cov = coverage(skills);
  const maxTok = Math.max(1, ...skills.map((s) => s.estimated_tokens));
  const shown = skills.filter((s) => matchesSkill(s, query) && (scope === 'all' || skillScope(s) === scope) && (!roleFilter || isCompatible(s, roleFilter)));
  const groups = groupSkills(shown);
  const current = skills.find((s) => s.name === selectedSkill.value) ?? shown[0] ?? null;

  return (
    <div class="view">
      <ViewHeader
        icon="sparkle"
        title="Skills"
        subtitle={`${skills.length} SKILL.md packages in ./skills. A skill adds instructions to a role's context; it never grants permissions. Agents expand /skill:<name> only for roles listed in the skill's compatible_roles.`}
      >
        <button
          class="btn"
          onClick={() => {
            mapLayers.value = { ...mapLayers.value, skills: true };
            showManager('map');
          }}
        >
          <Icon name="globe" /> Agent Map
        </button>
        <button class="btn" onClick={() => void scaffoldSkill(roleFilter ?? selectedRole.value).then((n) => n && ((selectedSkill.value = n), reload()))}>
          <Icon name="new-file" /> New skill
        </button>
      </ViewHeader>
      {error ? <ErrorBox error={error} onRetry={reload} /> : null}
      {loading && !data ? <Loading label="Loading skills" /> : null}
      {data && skills.length === 0 ? (
        <Empty icon="sparkle" title="No skills in this workspace">
          <span>This folder has no skills/ directory. Create one with a new skill package.</span>
          <button class="btn primary" onClick={() => void scaffoldSkill(selectedRole.value).then(() => reload())}>
            <Icon name="new-file" /> New skill
          </button>
        </Empty>
      ) : null}
      {skills.length ? (
        <div class="skills-layout">
          <div class="skills-main">
            <div class="coverage" role="group" aria-label="Skills each role can load">
              {ROLES.map((r) => {
                const info = ROLE_INFO[r]!;
                const on = roleFilter === r;
                return (
                  <button
                    key={r}
                    class={`coverage-cell ${on ? 'on' : ''}`}
                    style={{ '--role': info.color } as CSSProperties}
                    aria-pressed={on}
                    title={`${info.label} can load ${cov[r]} of ${skills.length} skills. Click to filter.`}
                    onClick={() => setRoleFilter(on ? null : r)}
                  >
                    <span class="row gap">
                      <span class="role-dot">{info.short}</span>
                      <span class="muted small ellipsis">{info.label}</span>
                    </span>
                    <span class="coverage-num">
                      {cov[r]}
                      <span class="muted small" style={{ fontWeight: 400 }}>
                        {' '}
                        / {skills.length}
                      </span>
                    </span>
                    <div class="meter" style={{ '--bar': info.color } as CSSProperties}>
                      <div style={{ width: `${((cov[r] ?? 0) / skills.length) * 100}%` }} />
                    </div>
                  </button>
                );
              })}
            </div>
            <div class="skills-toolbar">
              <input value={query} placeholder="Search name, description or tag…" onInput={(e) => setQuery(e.currentTarget.value)} aria-label="Search skills" />
              <div class="chips" style={{ padding: 0 }}>
                {FILTERS.map(([id, label]) => (
                  <button key={id} class={`chip ${scope === id ? 'on' : ''}`} onClick={() => setScope(id)} aria-pressed={scope === id}>
                    {label}
                  </button>
                ))}
              </div>
              {roleFilter ? (
                <button class="chip on" onClick={() => setRoleFilter(null)} title="Clear role filter">
                  <RoleChip role={roleFilter} compact /> loadable <Icon name="close" />
                </button>
              ) : null}
              <span class="grow" />
              <span class="muted small">
                {shown.length} of {skills.length}
              </span>
            </div>
            <div class="legend">
              <span class="legend-item">
                <span class="dot-yes dot-owner" style={{ '--role': '#9ba8c6' } as CSSProperties} /> Written for this role
              </span>
              <span class="legend-item">
                <span class="dot-yes" style={{ '--role': '#9ba8c6' } as CSSProperties} /> Can load
              </span>
              <span class="legend-item">
                <span class="dot-no" /> Cannot load
              </span>
            </div>
            {shown.length === 0 ? <Empty icon="search" title="No skills match" /> : null}
            {shown.length ? (
              <div class="matrix-wrap">
                <table class="matrix">
                  <thead>
                    <tr>
                      <th scope="col">Skill</th>
                      <th scope="col" class="tok-cell" title="Estimated tokens for the skill index entry (name and description)">
                        Index size
                      </th>
                      {ROLES.map((r) => (
                        <th key={r} scope="col" title={ROLE_INFO[r]?.label} style={{ '--role': ROLE_INFO[r]?.color } as CSSProperties}>
                          <span class="role-dot">{ROLE_INFO[r]?.short}</span>
                          <span class="sr-only">{ROLE_INFO[r]?.label}</span>
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {groups.flatMap((g) => [
                      <tr key={`g:${g.id}`} class="group-row">
                        <th colSpan={2 + ROLES.length} scope="colgroup">
                          {g.role ? `${ROLE_INFO[g.role]?.label}${g.role === HUB_ROLE ? ' only' : ''}` : g.title} · {g.skills.length}
                        </th>
                      </tr>,
                      ...g.skills.map((s) => {
                        const owner = primaryRole(s);
                        const roles = skillRoles(s);
                        return (
                          <tr
                            key={s.name}
                            class={`skill ${current?.name === s.name ? 'on' : ''}`}
                            onClick={() => (selectedSkill.value = s.name)}
                            tabIndex={0}
                            aria-selected={current?.name === s.name}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' || e.key === ' ') {
                                e.preventDefault();
                                selectedSkill.value = s.name;
                              }
                            }}
                          >
                            <td class="name-cell">
                              <code>{s.name}</code>
                              <div class="muted small ellipsis" style={{ maxWidth: '420px' }}>
                                {s.description}
                              </div>
                            </td>
                            <td class="tok-cell">
                              <TokenBar value={s.estimated_tokens} max={maxTok} />
                            </td>
                            {ROLES.map((r) => {
                              const yes = roles.includes(r);
                              return (
                                <td key={r} class="cell" style={{ '--role': ROLE_INFO[r]?.color } as CSSProperties}>
                                  <span
                                    class={yes ? `dot-yes ${owner === r ? 'dot-owner' : ''}` : 'dot-no'}
                                    role="img"
                                    aria-label={`${ROLE_INFO[r]?.label}: ${yes ? (owner === r ? 'written for this role' : 'can load') : 'cannot load'}`}
                                  />
                                </td>
                              );
                            })}
                          </tr>
                        );
                      }),
                    ])}
                  </tbody>
                </table>
              </div>
            ) : null}
            <CliLine cli="ohmyfave skills list --skills-dir=./skills" />
          </div>
          {current ? <SkillDetail key={current.name} skill={current} /> : <div class="skill-detail" />}
        </div>
      ) : null}
    </div>
  );
}
