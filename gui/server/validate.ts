// Input validation at the GUI trust boundary (HTTP/WebSocket -> CLI argv).
// Mirrors harness-core::ids so bad input is rejected before a process is
// spawned. The Rust CLI re-validates everything; this layer exists to keep
// argv well-formed and to stop values from being read as flags.

export class ValidationError extends Error {
  readonly status = 400;
  constructor(message: string) {
    super(message);
    this.name = 'ValidationError';
  }
}

export const ROLES = [
  'project-manager',
  'back-end',
  'front-end',
  'testing',
  'god-mode',
  'reviewer',
  'security',
  'devops',
] as const;
export type Role = (typeof ROLES)[number];

export const RUNTIME_MODES = ['specialized', 'legacy-rpc'] as const;
export type RuntimeMode = (typeof RUNTIME_MODES)[number];

export const WORKFLOWS_MODES = ['enabled', 'disabled'] as const;
export type WorkflowsMode = (typeof WORKFLOWS_MODES)[number];

export const AGENT_BACKENDS = ['pi', 'native'] as const;
export type AgentBackend = (typeof AGENT_BACKENDS)[number];

// harness-core slug: ASCII alphanumeric, '-' or '_'. The GUI additionally
// forbids a leading '-' so a positional value can never parse as a flag.
const SLUG = /^[A-Za-z0-9_][A-Za-z0-9_-]*$/;
const TICKET = /^TKT-[0-9]{3,9}$/;
const DIGEST = /^[0-9a-f]{64}$/;
const WORKFLOW_COMMAND = /^\/?[a-z][a-z0-9-]{0,47}$/;
const OPERATION = /^[A-Za-z0-9_][A-Za-z0-9_.:-]{0,63}$/;
// Control characters other than tab, newline and carriage return.
const CONTROL = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/;

function isMissing(value: unknown): boolean {
  return value === undefined || value === null || value === '';
}

export function slugId(value: unknown, label: string, maxLen = 64): string {
  if (typeof value !== 'string') throw new ValidationError(`${label} must be a string`);
  if (value.length < 1 || value.length > maxLen) {
    throw new ValidationError(`${label} must be 1..${maxLen} characters`);
  }
  if (!SLUG.test(value)) {
    throw new ValidationError(
      `${label} may only contain ASCII letters, digits, '-' or '_' and must not start with '-'`,
    );
  }
  return value;
}

export function optionalSlug(value: unknown, label: string, maxLen = 64): string | undefined {
  return isMissing(value) ? undefined : slugId(value, label, maxLen);
}

export function ticketId(value: unknown, label = 'ticket'): string {
  if (typeof value !== 'string' || !TICKET.test(value)) {
    throw new ValidationError(`${label} must look like TKT-001`);
  }
  return value;
}

export function optionalTicketId(value: unknown, label = 'ticket'): string | undefined {
  return isMissing(value) ? undefined : ticketId(value, label);
}

export function oneOf<T extends string>(value: unknown, allowed: readonly T[], label: string): T {
  if (typeof value !== 'string' || !(allowed as readonly string[]).includes(value)) {
    throw new ValidationError(`${label} must be one of: ${allowed.join(', ')}`);
  }
  return value as T;
}

export function role(value: unknown, label = 'role'): Role {
  return oneOf(value, ROLES, label);
}

export function optionalRole(value: unknown, label = 'role'): Role | undefined {
  return isMissing(value) ? undefined : role(value, label);
}

export function digest(value: unknown, label = 'digest'): string {
  if (typeof value !== 'string' || !DIGEST.test(value)) {
    throw new ValidationError(`${label} must be a 64-character lowercase SHA-256 hex digest`);
  }
  return value;
}

export function revision(value: unknown, label = 'revision'): number {
  if (isMissing(value)) return 1;
  const n = typeof value === 'string' ? Number(value) : value;
  if (typeof n !== 'number' || !Number.isInteger(n) || n < 1 || n > 1_000_000) {
    throw new ValidationError(`${label} must be an integer between 1 and 1000000`);
  }
  return n;
}

/** Returns the command with a leading slash, e.g. "onboard" -> "/onboard". */
export function workflowCommand(value: unknown, label = 'command'): string {
  if (typeof value !== 'string' || !WORKFLOW_COMMAND.test(value)) {
    throw new ValidationError(`${label} must be a workflow command such as /onboard`);
  }
  return value.startsWith('/') ? value : `/${value}`;
}

/** Returns the workflow name without a leading slash, e.g. "/plan" -> "plan". */
export function workflowName(value: unknown, label = 'workflow'): string {
  return workflowCommand(value, label).slice(1);
}

export function operationName(value: unknown, label = 'operation'): string {
  if (typeof value !== 'string' || !OPERATION.test(value)) {
    throw new ValidationError(`${label} must be 1..64 characters of letters, digits, '_', '.', ':' or '-'`);
  }
  return value;
}

export function freeText(
  value: unknown,
  label: string,
  options: { maxLen?: number; allowEmpty?: boolean } = {},
): string {
  const { maxLen = 4000, allowEmpty = false } = options;
  if (isMissing(value)) {
    if (allowEmpty) return '';
    throw new ValidationError(`${label} is required`);
  }
  if (typeof value !== 'string') throw new ValidationError(`${label} must be a string`);
  if (value.length > maxLen) throw new ValidationError(`${label} must be at most ${maxLen} characters`);
  if (CONTROL.test(value)) throw new ValidationError(`${label} must not contain control characters`);
  if (!allowEmpty && value.trim().length === 0) throw new ValidationError(`${label} is required`);
  return value;
}

export function bool(value: unknown, label: string, fallback = false): boolean {
  if (isMissing(value)) return fallback;
  if (typeof value !== 'boolean') throw new ValidationError(`${label} must be true or false`);
  return value;
}

/** Narrow an unknown request body to a plain object. */
export function objectBody(value: unknown): Record<string, unknown> {
  if (value === undefined || value === null) return {};
  if (typeof value !== 'object' || Array.isArray(value)) {
    throw new ValidationError('request body must be a JSON object');
  }
  return value as Record<string, unknown>;
}
