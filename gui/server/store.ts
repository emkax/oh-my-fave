// Read-only view of the harness SQLite store (.harness-state/harness.db).
// The GUI never writes here; every state change goes through the CLI.
// Each call opens the database read-only, runs parameterized queries and
// closes it again, so no long-lived handle or lock is held.

import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync, type SQLInputValue } from 'node:sqlite';

type Row = Record<string, unknown>;

export interface RunRow {
  id: string;
  planId: string | null;
  role: string;
  status: string;
  revision: number;
  policyRevision: number;
  createdAt: string;
  updatedAt: string;
}

export interface PlanTicket {
  id: string;
  title: string;
  role: string;
  priority: string | null;
  status: string;
  dependencies: string[];
  description: string;
  writePaths: string[];
  readPaths: string[];
  acceptanceIds: string[];
}

export interface PlanRow {
  planId: string;
  revision: number;
  digest: string;
  status: string;
  createdAt: string;
  requirementCount: number;
  acceptanceCount: number;
  ticketCount: number;
  openDecisionCount: number;
  tickets: PlanTicket[];
}

export interface ToolEventRow {
  seq: number;
  runId: string;
  sessionId: string | null;
  ticketId: string | null;
  role: string;
  correlationId: string;
  toolName: string;
  decision: string;
  reasonCode: string;
  latencyMs: number;
  policyRevision: number;
  createdAt: string;
}

export interface AuditSnapshot {
  toolEvents: ToolEventRow[];
  gates: Row[];
  outbox: Row[];
  githubMappings: Row[];
  sessions: Row[];
  leases: Row[];
  artifacts: Row[];
  customRoles: Row[];
}

export interface StoreSummary {
  initialized: boolean;
  schemaVersion: number | null;
  projects: Array<{ id: string; name: string; repoPath: string; createdAt: string }>;
  counts: Record<string, number>;
}

function str(v: unknown): string {
  return typeof v === 'string' ? v : v === null || v === undefined ? '' : String(v);
}

function strOrNull(v: unknown): string | null {
  return v === null || v === undefined ? null : String(v);
}

function num(v: unknown): number {
  if (typeof v === 'number') return v;
  if (typeof v === 'bigint') return Number(v);
  const n = Number(v);
  return Number.isFinite(n) ? n : 0;
}

function strList(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
}

function parseJson(text: unknown): unknown {
  if (typeof text !== 'string') return undefined;
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/** Normalizes rows (BigInt -> number, null-prototype -> plain object). */
function plain(row: Row): Row {
  const out: Row = {};
  for (const [k, v] of Object.entries(row)) out[k] = typeof v === 'bigint' ? Number(v) : v;
  return out;
}

function isMissingTable(e: unknown): boolean {
  return e instanceof Error && /no such table/i.test(e.message);
}

export function ticketsFromPayload(payload: unknown, overlay: Map<string, string> = new Map()): PlanTicket[] {
  const tickets = (payload as { tickets?: unknown })?.tickets;
  if (!Array.isArray(tickets)) return [];
  return tickets.map((t: Record<string, unknown>) => {
    const scope = (t.scope ?? {}) as Record<string, unknown>;
    const id = str(t.id);
    return {
      id,
      title: str(t.title),
      role: str(t.role),
      priority: strOrNull(t.priority),
      status: overlay.get(id) ?? str(t.status),
      dependencies: strList(t.dependencies),
      description: str(t.description),
      writePaths: strList(scope.write_paths),
      readPaths: strList(scope.read_paths),
      acceptanceIds: strList(t.acceptance_ids),
    };
  });
}

export class StoreReader {
  private readonly stateDir: () => string;
  private readonly project: () => string;

  constructor(stateDir: () => string, project: () => string) {
    this.stateDir = stateDir;
    this.project = project;
  }

  get dbPath(): string {
    return join(this.stateDir(), 'harness.db');
  }

  initialized(): boolean {
    return existsSync(this.dbPath);
  }

  private use<T>(fallback: T, fn: (db: DatabaseSync) => T): T {
    if (!this.initialized()) return fallback;
    const db = new DatabaseSync(this.dbPath, { readOnly: true, timeout: 2000 });
    try {
      return fn(db);
    } finally {
      db.close();
    }
  }

  private all(db: DatabaseSync, sql: string, ...params: SQLInputValue[]): Row[] {
    try {
      return (db.prepare(sql).all(...params) as Row[]).map(plain);
    } catch (e) {
      if (isMissingTable(e)) return [];
      throw e;
    }
  }

  summary(): StoreSummary {
    return this.use<StoreSummary>({ initialized: false, schemaVersion: null, projects: [], counts: {} }, (db) => {
      const project = this.project();
      const version = this.all(db, 'SELECT MAX(version) AS v FROM schema_migrations')[0]?.v;
      const projects = this.all(db, 'SELECT id, name, repo_path, created_at FROM projects ORDER BY created_at').map((r) => ({
        id: str(r.id),
        name: str(r.name),
        repoPath: str(r.repo_path),
        createdAt: str(r.created_at),
      }));
      const counts: Record<string, number> = {};
      for (const table of ['runs', 'plan_revisions', 'tickets', 'approvals', 'tool_events', 'gate_results', 'agent_sessions']) {
        counts[table] = num(this.all(db, `SELECT COUNT(*) AS c FROM ${table} WHERE project_id = ?`, project)[0]?.c);
      }
      return { initialized: true, schemaVersion: version === undefined || version === null ? null : num(version), projects, counts };
    });
  }

  runs(limit = 200): RunRow[] {
    return this.use<RunRow[]>([], (db) =>
      this.all(
        db,
        `SELECT id, plan_id, role, status, revision, policy_revision, created_at, updated_at
           FROM runs WHERE project_id = ? ORDER BY created_at DESC LIMIT ?`,
        this.project(),
        limit,
      ).map((r) => ({
        id: str(r.id),
        planId: strOrNull(r.plan_id),
        role: str(r.role),
        status: str(r.status),
        revision: num(r.revision),
        policyRevision: num(r.policy_revision),
        createdAt: str(r.created_at),
        updatedAt: str(r.updated_at),
      })),
    );
  }

  /** Current ticket statuses from the tickets table, keyed by ticket ID, for one plan. */
  private ticketOverlay(db: DatabaseSync, planId: string): Map<string, string> {
    const overlay = new Map<string, string>();
    for (const r of this.all(db, 'SELECT id, status FROM tickets WHERE project_id = ? AND plan_id = ?', this.project(), planId)) {
      overlay.set(str(r.id), str(r.status));
    }
    return overlay;
  }

  plans(): PlanRow[] {
    return this.use<PlanRow[]>([], (db) =>
      this.all(
        db,
        `SELECT plan_id, revision, digest, status, created_at, payload_json
           FROM plan_revisions WHERE project_id = ? ORDER BY created_at DESC, revision DESC`,
        this.project(),
      ).map((r) => {
        const payload = parseJson(r.payload_json) as Record<string, unknown> | undefined;
        const planId = str(r.plan_id);
        const tickets = ticketsFromPayload(payload, this.ticketOverlay(db, planId));
        return {
          planId,
          revision: num(r.revision),
          digest: str(r.digest),
          status: str(r.status),
          createdAt: str(r.created_at),
          requirementCount: Array.isArray(payload?.requirements) ? payload.requirements.length : 0,
          acceptanceCount: Array.isArray(payload?.acceptance_criteria) ? payload.acceptance_criteria.length : 0,
          ticketCount: tickets.length,
          openDecisionCount: Array.isArray(payload?.open_decisions) ? payload.open_decisions.length : 0,
          tickets,
        };
      }),
    );
  }

  /** Ticket statuses for a plan, used to color DAG nodes from `plan review` output. */
  ticketStatuses(planId: string): Record<string, string> {
    return this.use<Record<string, string>>({}, (db) => Object.fromEntries(this.ticketOverlay(db, planId)));
  }

  toolEvents(limit = 200, runId?: string): ToolEventRow[] {
    return this.use<ToolEventRow[]>([], (db) => {
      const rows = runId
        ? this.all(
            db,
            `SELECT * FROM tool_events WHERE project_id = ? AND run_id = ? ORDER BY seq DESC LIMIT ?`,
            this.project(),
            runId,
            limit,
          )
        : this.all(db, `SELECT * FROM tool_events WHERE project_id = ? ORDER BY seq DESC LIMIT ?`, this.project(), limit);
      return rows.map((r) => ({
        seq: num(r.seq),
        runId: str(r.run_id),
        sessionId: strOrNull(r.session_id),
        ticketId: strOrNull(r.ticket_id),
        role: str(r.role),
        correlationId: str(r.correlation_id),
        toolName: str(r.tool_name),
        decision: str(r.decision),
        reasonCode: str(r.reason_code),
        latencyMs: num(r.latency_ms),
        policyRevision: num(r.policy_revision),
        createdAt: str(r.created_at),
      }));
    });
  }

  audit(limit = 100): AuditSnapshot {
    const empty: AuditSnapshot = {
      toolEvents: [],
      gates: [],
      outbox: [],
      githubMappings: [],
      sessions: [],
      leases: [],
      artifacts: [],
      customRoles: [],
    };
    const toolEvents = this.toolEvents(limit);
    return this.use<AuditSnapshot>(empty, (db) => {
      const p = this.project();
      return {
        toolEvents,
        gates: this.all(
          db,
          `SELECT id, run_id, ticket_id, git_sha, profile, exit_code, passed, evidence_kind, invalidated_by_sha, recorded_at
             FROM gate_results WHERE project_id = ? ORDER BY recorded_at DESC LIMIT ?`,
          p,
          limit,
        ),
        outbox: this.all(
          db,
          `SELECT id, plan_id, ticket_id, kind, status, revision, attempts, last_error, updated_at
             FROM outbox_operations WHERE project_id = ? ORDER BY updated_at DESC LIMIT ?`,
          p,
          limit,
        ),
        githubMappings: this.all(
          db,
          `SELECT ticket_id, issue_number, project_item_id, last_synced_revision, updated_at
             FROM github_mappings WHERE project_id = ? ORDER BY ticket_id`,
          p,
        ),
        sessions: this.all(
          db,
          `SELECT id, run_id, role, ticket_id, pi_session_id, policy_revision, base_sha, status, updated_at
             FROM agent_sessions WHERE project_id = ? ORDER BY updated_at DESC LIMIT ?`,
          p,
          limit,
        ),
        leases: this.all(
          db,
          `SELECT id, run_id, ticket_id, role, write_paths_json, acquired_at, expires_at, released_at
             FROM leases WHERE project_id = ? ORDER BY acquired_at DESC LIMIT ?`,
          p,
          limit,
        ),
        artifacts: this.all(
          db,
          `SELECT id, owner_role, run_id, relative_path, media_type, sha256, size_bytes, provenance, created_at
             FROM artifact_refs WHERE project_id = ? ORDER BY created_at DESC LIMIT ?`,
          p,
          limit,
        ),
        customRoles: this.all(
          db,
          'SELECT name, inherits_from, spec_digest, tests_passed, created_at FROM custom_roles ORDER BY created_at DESC',
        ),
      };
    });
  }
}
