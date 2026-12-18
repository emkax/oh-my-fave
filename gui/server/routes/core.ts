// Core routes: status, settings, workspace switching and CLI history.

import { existsSync } from 'node:fs';
import { join } from 'node:path';
import type { App } from '../app.ts';
import { ok, type Router } from '../http.ts';
import {
  AGENT_BACKENDS,
  ROLES,
  RUNTIME_MODES,
  WORKFLOWS_MODES,
  objectBody,
  oneOf,
  slugId,
  ValidationError,
  type AgentBackend,
  type RuntimeMode,
  type WorkflowsMode,
} from '../validate.ts';

export const GUI_VERSION = '0.1.0';

export function registerCoreRoutes(router: Router, app: App): void {
  router.get('/api/status', async () => {
    const version = await app.cli.run<Record<string, unknown>>(['version']);
    return ok({
      guiVersion: GUI_VERSION,
      platform: process.platform,
      bin: app.bin ?? null,
      binFound: version.ok,
      binError: version.ok ? null : version.error,
      agentBin: app.agentBin ?? null,
      nativeAgentFound: Boolean(app.agentBin),
      version: version.ok ? version.data : null,
      workspace: app.workspace,
      stateDir: app.stateDir,
      initialized: existsSync(join(app.stateDir, 'harness.db')),
      toCreate: existsSync(join(app.workspace, 'to-create')),
      skillsDir: existsSync(join(app.workspace, 'skills')),
      settings: app.settings,
      roles: ROLES,
    });
  });

  router.get('/api/settings', () => ok(app.settings));

  router.post('/api/settings', (req) => {
    const body = objectBody(req.body);
    const patch: {
      project?: string;
      runtimeMode?: RuntimeMode | undefined;
      workflowsMode?: WorkflowsMode | undefined;
      agentBackend?: AgentBackend | undefined;
    } = {};
    if ('project' in body) patch.project = slugId(body.project, 'project');
    if ('runtimeMode' in body) {
      patch.runtimeMode = body.runtimeMode === null ? undefined : oneOf(body.runtimeMode, RUNTIME_MODES, 'runtimeMode');
    }
    if ('workflowsMode' in body) {
      patch.workflowsMode =
        body.workflowsMode === null ? undefined : oneOf(body.workflowsMode, WORKFLOWS_MODES, 'workflowsMode');
    }
    if ('agentBackend' in body) {
      patch.agentBackend =
        body.agentBackend === null ? undefined : oneOf(body.agentBackend, AGENT_BACKENDS, 'agentBackend');
    }
    if (Object.keys(patch).length === 0) throw new ValidationError('no supported settings in request');
    return ok(app.updateSettings(patch));
  });

  router.post('/api/workspace/open', (req) => {
    const body = objectBody(req.body);
    if (typeof body.path !== 'string') throw new ValidationError('path is required');
    return ok({ workspace: app.openWorkspace(body.path), settings: app.settings });
  });

  router.get('/api/cli/history', () => ok(app.cli.history()));
}
