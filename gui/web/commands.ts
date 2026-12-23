// Shared slash-command catalog, skill type, and agent terminal dispatcher.
// Keeps 1-click chips, the Command & Skill Palette, and the sidebar in sync.

import { resolveSkillRole, skillCommand, type SkillSummary } from './catalog.ts';
import { ROLE_INFO } from './roles.ts';
import { socket } from './socket.ts';
import { activeTerminal, notify, panelTab, panelVisible, selectedRole, surface } from './state.ts';
import { focusTerminal } from './terminal.tsx';

export { relativeSkillPath, type SkillSummary } from './catalog.ts';

export interface SlashCommandItem {
  command: string;
  label: string;
  category: 'auth' | 'navigation' | 'session';
  summary: string;
  execute: boolean;
  icon: string;
}

export const SLASH_COMMANDS: SlashCommandItem[] = [
  // Auth & Providers
  {
    command: '/login',
    label: '/login',
    category: 'auth',
    summary: 'Connect a provider (OpenCode, Command Code, Gemini, OpenAI, Anthropic, Copilot…)',
    execute: true,
    icon: 'key',
  },
  {
    command: '/providers',
    label: '/providers',
    category: 'auth',
    summary: 'List connected & built-in providers',
    execute: true,
    icon: 'plug',
  },
  {
    command: '/logout',
    label: '/logout',
    category: 'auth',
    summary: 'Disconnect a saved provider',
    execute: true,
    icon: 'sign-out',
  },
  {
    command: '/model',
    label: '/model',
    category: 'auth',
    summary: 'Switch active model',
    execute: true,
    icon: 'sparkle',
  },
  // Navigation & Structure
  {
    command: '/map',
    label: '/map',
    category: 'navigation',
    summary: 'Show compact folder navigation map',
    execute: true,
    icon: 'list-tree',
  },
  {
    command: '/map audit',
    label: '/map audit',
    category: 'navigation',
    summary: 'Audit per-folder .md navigation guides',
    execute: true,
    icon: 'checklist',
  },
  {
    command: '/map scaffold',
    label: '/map scaffold',
    category: 'navigation',
    summary: 'Preview missing folder README.md templates',
    execute: true,
    icon: 'new-folder',
  },
  {
    command: '/context',
    label: '/context',
    category: 'navigation',
    summary: 'Inspect loaded context files and active role skills',
    execute: true,
    icon: 'library',
  },
  // Session & Controls
  {
    command: '/mode',
    label: '/mode',
    category: 'session',
    summary: 'Switch permission mode (plan, ask, auto-edit, yolo)',
    execute: true,
    icon: 'shield',
  },
  {
    command: '/thinking',
    label: '/thinking',
    category: 'session',
    summary: 'Change reasoning/thinking level',
    execute: true,
    icon: 'lightbulb',
  },
  {
    command: '/compact',
    label: '/compact',
    category: 'session',
    summary: 'Compact conversation context to save tokens',
    execute: true,
    icon: 'fold',
  },
  {
    command: '/new',
    label: '/new',
    category: 'session',
    summary: 'Start a fresh agent session',
    execute: true,
    icon: 'add',
  },
  {
    command: '/help',
    label: '/help',
    category: 'session',
    summary: 'Show all native agent commands & keybindings',
    execute: true,
    icon: 'question',
  },
];

export const QUICK_SLASH_COMMANDS: string[] = [
  '/login',
  '/providers',
  '/map',
  '/model',
  '/mode',
  '/compact',
];

export const SIDEBAR_SLASH_COMMANDS: string[] = [
  '/login',
  '/providers',
  '/map',
  '/map audit',
  '/model',
  '/mode',
  '/compact',
  '/context',
];

/**
 * Runs `/skill:<name>` in an agent session whose role may load the skill.
 * Uses `preferredRole` when compatible, otherwise the skill's own role, and
 * says so. Returns the role used, or null when no role may run it.
 */
export async function runSkill(
  skill: Pick<SkillSummary, 'name' | 'compatible_roles'>,
  preferredRole?: string | null,
  options?: { stayInManager?: boolean },
): Promise<string | null> {
  const preferred = preferredRole ?? selectedRole.value;
  const role = resolveSkillRole(skill, preferred);
  if (!role) {
    notify('warning', `No role can run ${skill.name}`, 'Its skill-manifest.toml lists no built-in role in compatible_roles.');
    return null;
  }
  let command: string;
  try {
    command = skillCommand(skill.name);
  } catch (e) {
    notify('error', 'Skill not run', e instanceof Error ? e.message : String(e));
    return null;
  }
  if (role !== preferred) {
    notify('info', `Running ${command} as ${ROLE_INFO[role]?.label ?? role}`, `${ROLE_INFO[preferred]?.label ?? preferred} cannot load this skill, so it would arrive as plain text.`);
  }
  await sendAgentCommand(command, { role, execute: true, stayInManager: options?.stayInManager ?? false });
  return role;
}

export async function sendAgentCommand(
  command: string,
  options?: { role?: string; execute?: boolean; stayInManager?: boolean },
): Promise<void> {
  const role = options?.role ?? selectedRole.value;
  const execute = options?.execute ?? true;
  const payload = `${command}${execute ? '\r' : ' '}`;

  const existing =
    socket.terminals.find((t) => t.kind === 'agent' && !t.exited && t.role === role) ??
    socket.terminals.find((t) => t.kind === 'agent' && !t.exited);

  if (existing) {
    activeTerminal.value = existing.id;
    if (!options?.stayInManager && surface.value === 'editor') {
      panelTab.value = 'terminal';
      panelVisible.value = true;
    }
    socket.input(existing.id, payload);
    requestAnimationFrame(() => focusTerminal(existing.id));
    return;
  }

  try {
    const term = await socket.createTerminal('agent', { role, cols: 120, rows: 32 });
    activeTerminal.value = term.id;
    if (!options?.stayInManager && surface.value === 'editor') {
      panelTab.value = 'terminal';
      panelVisible.value = true;
    }
    setTimeout(() => {
      socket.input(term.id, payload);
      focusTerminal(term.id);
    }, 500);
  } catch (err) {
    notify('error', `Could not run ${command}`, err instanceof Error ? err.message : String(err));
  }
}
