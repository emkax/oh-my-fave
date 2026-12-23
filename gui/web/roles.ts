// The eight built-in roles as the GUI presents them. Pure data: no DOM or
// network access, so node:test can import it.
//
// Role colors identify *who*; they never signal *how it is going*. They are
// chosen away from the status hues in styles.css (green ok, blue active,
// amber attention, red blocked/failed) so a role chip is never mistaken for a
// status. God Mode uses the FAVE brand orange because it is the hub that
// coordinates the others.

export interface RoleInfo {
  label: string;
  short: string;
  color: string;
  /** Codicon name for the role's job. */
  icon: string;
  summary: string;
}

export const HUB_ROLE = 'god-mode';

export const ROLE_INFO: Record<string, RoleInfo> = {
  'project-manager': { label: 'Project Manager', short: 'PM', color: '#a78bfa', icon: 'project', summary: 'Turns requests in to-create/ into requirements, contracts and a ticket DAG.' },
  'back-end': { label: 'Back-end', short: 'BE', color: '#22d3ee', icon: 'server-process', summary: 'Implements approved backend tickets inside server write scopes.' },
  'front-end': { label: 'Front-end', short: 'FE', color: '#f472b6', icon: 'browser', summary: 'Implements approved UI tickets with accessibility and typed contracts.' },
  testing: { label: 'Testing', short: 'QA', color: '#a3e635', icon: 'beaker', summary: 'Independently verifies the exact integrated commit against acceptance criteria.' },
  'god-mode': { label: 'God Mode', short: 'GM', color: '#ea7a2e', icon: 'type-hierarchy', summary: 'Coordinates specialists. Cannot grant itself extra permissions.' },
  reviewer: { label: 'Reviewer', short: 'RV', color: '#e879f9', icon: 'eye', summary: 'Read-only code review with findings.' },
  security: { label: 'Security', short: 'SE', color: '#2dd4bf', icon: 'lock', summary: 'Read-only security audit.' },
  devops: { label: 'DevOps', short: 'DO', color: '#a5b4fc', icon: 'cloud-upload', summary: 'Release previews. Never deploys to production automatically.' },
};

export const ROLES = Object.keys(ROLE_INFO);

/** Specialist roles in display order (every role except the hub). */
export const SPECIALISTS = ROLES.filter((r) => r !== HUB_ROLE);

export function roleLabel(role: string | null | undefined): string {
  if (!role) return '';
  return ROLE_INFO[role]?.label ?? role;
}
