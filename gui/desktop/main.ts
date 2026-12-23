import { app, BrowserWindow, dialog, ipcMain, session } from 'electron';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { startGui, type RunningGui } from '../server/gui.ts';
import { defaultConfigDir } from '../server/settings.ts';

let running: RunningGui | null = null;
let mainWindow: BrowserWindow | null = null;
let quitting = false;

async function createDesktopWindow(): Promise<void> {
  const staticDir = join(__dirname, '..', 'web');
  const workspace = process.env.OHMYFAVE_WORKSPACE || process.cwd();
  running = await startGui({
    workspace,
    bin: process.env.OHMYFAVE_BIN,
    agentBin: process.env.OHMYFAVE_AGENT_BIN,
    stateDir: process.env.OHMYFAVE_STATE_DIR,
    project: process.env.OHMYFAVE_PROJECT,
    configDir: defaultConfigDir(),
    staticDir: existsSync(join(staticDir, 'index.html')) ? staticDir : undefined,
    log: (m) => process.stderr.write(`${m}\n`),
  });

  const allowedOrigin = new URL(running.server.url).origin;

  session.defaultSession.setPermissionRequestHandler((_webContents, _permission, callback) => {
    callback(false);
  });

  mainWindow = new BrowserWindow({
    width: 1380,
    height: 880,
    minWidth: 960,
    minHeight: 620,
    backgroundColor: '#0c0c0c',
    title: 'OhMyFAVE',
    webPreferences: {
      contextIsolation: true,
      sandbox: true,
      nodeIntegration: false,
      webSecurity: true,
      allowRunningInsecureContent: false,
      preload: join(__dirname, 'preload.cjs'),
    },
  });

  mainWindow.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
  mainWindow.webContents.on('will-navigate', (event, targetUrl) => {
    try {
      if (new URL(targetUrl).origin !== allowedOrigin) {
        event.preventDefault();
      }
    } catch {
      event.preventDefault();
    }
  });

  mainWindow.on('closed', () => {
    mainWindow = null;
  });

  await mainWindow.loadURL(running.server.url);
}

ipcMain.handle('ohmyfave:pick-folder', async () => {
  const target = mainWindow ?? BrowserWindow.getFocusedWindow();
  const options = { properties: ['openDirectory' as const] };
  const result = target
    ? await dialog.showOpenDialog(target, options)
    : await dialog.showOpenDialog(options);
  if (result.canceled || result.filePaths.length === 0) {
    return null;
  }
  return result.filePaths[0] ?? null;
});

app.whenReady().then(async () => {
  try {
    await createDesktopWindow();
  } catch (err) {
    process.stderr.write(`ohmyfave-desktop: ${err instanceof Error ? err.message : String(err)}\n`);
    app.quit();
  }

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0 && running) {
      void createDesktopWindow();
    }
  });
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit();
  }
});

app.on('before-quit', () => {
  if (quitting || !running) return;
  quitting = true;
  const active = running;
  running = null;
  void active.close();
});
