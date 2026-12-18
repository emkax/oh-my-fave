// Composition root shared by the standalone server (main.ts) and Electron.

import { App, type AppConfig } from './app.ts';
import { GitReader } from './git.ts';
import { Router, startGuiServer, type GuiServer } from './http.ts';
import { registerCoreRoutes } from './routes/core.ts';
import { registerFsRoutes } from './routes/fs.ts';
import { registerHarnessRoutes } from './routes/harness.ts';
import { StoreReader } from './store.ts';
import { TerminalManager, type PtyFactory } from './terminals.ts';
import { StateWatcher } from './watcher.ts';
import { Workspace } from './workspace.ts';
import { createWsHub, type WsHub } from './ws.ts';

export interface StartGuiOptions extends AppConfig {
  port?: number;
  staticDir?: string | undefined;
  token?: string;
  log?: (message: string) => void;
  /** Replaces node-pty (tests). */
  ptyFactory?: PtyFactory;
  watchIntervalMs?: number;
}

export interface RunningGui {
  app: App;
  server: GuiServer;
  store: StoreReader;
  workspace: Workspace;
  terminals: TerminalManager;
  watcher: StateWatcher;
  ws: WsHub;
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
  const terminals = new TerminalManager(app, options.ptyFactory);
  const watcher = new StateWatcher(app, options.watchIntervalMs);

  const router = new Router();
  registerCoreRoutes(router, app);
  registerHarnessRoutes(router, app, store, workspace);
  registerFsRoutes(router, app, workspace, git);

  let server: GuiServer | undefined;
  const ws = createWsHub({ app, terminals, watcher, token: () => server?.token ?? '' });

  server = await startGuiServer({
    router,
    staticDir: options.staticDir,
    onUpgrade: (req, socket, head) => ws.handleUpgrade(req, socket, head),
    ...(options.port !== undefined ? { port: options.port } : {}),
    ...(options.token !== undefined ? { token: options.token } : {}),
    ...(options.log ? { log: options.log } : {}),
  });
  const running = server;

  return {
    app,
    server: running,
    store,
    workspace,
    terminals,
    watcher,
    ws,
    close: async () => {
      watcher.stop();
      terminals.dispose();
      ws.close();
      await running.close();
    },
  };
}
