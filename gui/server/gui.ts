// Composition root shared by the standalone server (main.ts) and Electron.

import { App, type AppConfig } from './app.ts';
import { GitReader } from './git.ts';
import { Router, startGuiServer, type GuiServer } from './http.ts';
import { registerCoreRoutes } from './routes/core.ts';
import { registerFsRoutes } from './routes/fs.ts';
import { registerHarnessRoutes } from './routes/harness.ts';
import { StoreReader } from './store.ts';
import { Workspace } from './workspace.ts';

export interface StartGuiOptions extends AppConfig {
  port?: number;
  staticDir?: string | undefined;
  token?: string;
  log?: (message: string) => void;
}

export interface RunningGui {
  app: App;
  server: GuiServer;
  store: StoreReader;
  workspace: Workspace;
  close(): Promise<void>;
}

export async function startGui(options: StartGuiOptions): Promise<RunningGui> {
  const app = new App(options);
  const store = new StoreReader(
    () => app.stateDir,
    () => app.settings.project,
  );
  const workspace = new Workspace(() => app.workspace);
  const git = new GitReader(workspace);

  const router = new Router();
  registerCoreRoutes(router, app);
  registerHarnessRoutes(router, app, store, workspace);
  registerFsRoutes(router, app, workspace, git);

  const server = await startGuiServer({
    router,
    staticDir: options.staticDir,
    ...(options.port !== undefined ? { port: options.port } : {}),
    ...(options.token !== undefined ? { token: options.token } : {}),
    ...(options.log ? { log: options.log } : {}),
  });

  return {
    app,
    server,
    store,
    workspace,
    close: async () => {
      await server.close();
    },
  };
}
