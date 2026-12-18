// Composition root shared by the standalone server (main.ts) and Electron.

import { App, type AppConfig } from './app.ts';
import { Router, startGuiServer, type GuiServer } from './http.ts';
import { registerCoreRoutes } from './routes/core.ts';

export interface StartGuiOptions extends AppConfig {
  port?: number;
  staticDir?: string | undefined;
  token?: string;
  log?: (message: string) => void;
}

export interface RunningGui {
  app: App;
  server: GuiServer;
  close(): Promise<void>;
}

export async function startGui(options: StartGuiOptions): Promise<RunningGui> {
  const app = new App(options);
  const router = new Router();
  registerCoreRoutes(router, app);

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
    close: async () => {
      await server.close();
    },
  };
}
