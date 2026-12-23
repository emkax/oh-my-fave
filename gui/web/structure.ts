// One read model of the agent structure, shared by the Agents roster, the 3D
// Agent Map and the Skills view. Every field comes from an existing endpoint
// backed by the ohmyfave CLI or the read-only store; nothing is inferred.

import type { WorkflowDef, WorkflowRun } from './agent.tsx';
import { isCompatible, type SkillSummary } from './catalog.ts';
import { useTerminals } from './panel.tsx';
import { ROLES } from './roles.ts';
import { agentActivity, EXECUTING_STATES, WAITING_STATES, type AgentActivity } from './status.ts';
import { useApi } from './ui.tsx';

export interface RoleProfile {
  role: string;
  description?: string;
  allowed_capabilities: string[];
  denied_capabilities?: string[];
  requires_approval?: string[];
  allowed_tools: string[];
  allowed_write_globs: string[];
  allowed_command_profiles?: string[];
  can_spawn_specialists: boolean;
}

export interface McpTool {
  tool: string;
  server_id: string;
  capability: string;
  schema_hash: string;
  roles: string[];
}

export interface RoleStats {
  role: string;
  profile: RoleProfile | undefined;
  activity: AgentActivity;
  liveSessions: number;
  waitingRuns: number;
  activeRuns: number;
  queuedRuns: number;
  totalRuns: number;
  lastRun: WorkflowRun | undefined;
  skills: number;
  workflows: number;
}

export interface Structure {
  profiles: RoleProfile[] | undefined;
  skills: SkillSummary[] | undefined;
  workflows: WorkflowDef[] | undefined;
  tools: McpTool[] | undefined;
  runs: WorkflowRun[] | undefined;
  stats: Record<string, RoleStats>;
  /** First load error, if any endpoint failed. */
  error: string | undefined;
  loading: boolean;
}

export function useStructure(): Structure {
  const roles = useApi<RoleProfile[]>('/api/roles');
  const skills = useApi<SkillSummary[]>('/api/skills');
  const workflows = useApi<{ workflows: WorkflowDef[] }>('/api/workflows');
  const mcp = useApi<{ tools: McpTool[] }>('/api/mcp');
  const runs = useApi<WorkflowRun[]>('/api/workflow-runs');
  const terminals = useTerminals();

  const stats: Record<string, RoleStats> = {};
  for (const r of ROLES) {
    const mine = (runs.data ?? []).filter((w) => w.effective_role === r);
    const liveSessions = terminals.filter((t) => t.kind === 'agent' && t.role === r && !t.exited).length;
    const waitingRuns = mine.filter((w) => WAITING_STATES.has(w.state)).length;
    const activeRuns = mine.filter((w) => EXECUTING_STATES.has(w.state)).length;
    const queuedRuns = mine.filter((w) => w.state === 'queued').length;
    stats[r] = {
      role: r,
      profile: roles.data?.find((p) => p.role === r),
      activity: agentActivity({ liveSessions, waitingRuns, activeRuns, queuedRuns, lastState: mine[0]?.state }),
      liveSessions,
      waitingRuns,
      activeRuns,
      queuedRuns,
      totalRuns: mine.length,
      lastRun: mine[0],
      skills: (skills.data ?? []).filter((s) => isCompatible(s, r)).length,
      workflows: (workflows.data?.workflows ?? []).filter((w) => w.eligible_roles.includes(r)).length,
    };
  }

  return {
    profiles: roles.data,
    skills: skills.data,
    workflows: workflows.data?.workflows,
    tools: mcp.data?.tools,
    runs: runs.data,
    stats,
    error: roles.error ?? skills.error ?? workflows.error ?? mcp.error,
    loading: roles.loading || skills.loading || workflows.loading,
  };
}
