// Standalone entry: `node dist/server/main.mjs [workspace] [options]`.
// Prints a loopback URL that carries the session token in its fragment.

import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { defaultConfigDir } from './settings.ts';
import { startGui } from './gui.ts';

const USAGE = `OhMyFAVE Desktop GUI server

Usage: ohmyfave-gui [workspace] [options]

Options:
  --workspace <dir>      Folder to open (default: current directory)
  --ohmyfave-bin <path>  ohmyfave binary (default: $OHMYFAVE_BIN, PATH, ~/.local/bin, ~/.cargo/bin)
  --state-dir <dir>      Harness state dir (default: <workspace>/.harness-state)
  --project <id>         Project ID (default: saved setting or proj-local)
  --port <n>             Port on 127.0.0.1 (default: random)
  --open                 Open the URL in the default browser
  -h, --help             Show this help
`;

function openBrowser(url: string): void {
  const cmd = process.platform === 'darwin' ? 'open' : process.platform === 'win32' ? 'explorer.exe' : 'xdg-open';
  try {
    spawn(cmd, [url], { stdio: 'ignore', detached: true, shell: false }).unref();
  } catch {
    // The URL is printed either way.
  }
}

async function main(): Promise<void> {
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: {
      workspace: { type: 'string' },
      'ohmyfave-bin': { type: 'string' },
      'state-dir': { type: 'string' },
      project: { type: 'string' },
      port: { type: 'string' },
      open: { type: 'boolean', default: false },
      help: { type: 'boolean', short: 'h', default: false },
    },
  });
  if (values.help) {
    process.stdout.write(USAGE);
    return;
  }

  const port = values.port === undefined ? 0 : Number(values.port);
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('--port must be 0..65535');

  const here = dirname(fileURLToPath(import.meta.url));
  const staticDir = join(here, '..', 'web');
  const gui = await startGui({
    workspace: values.workspace ?? positionals[0] ?? process.cwd(),
    bin: values['ohmyfave-bin'] ?? process.env.OHMYFAVE_BIN,
    stateDir: values['state-dir'],
    project: values.project,
    configDir: defaultConfigDir(),
    port,
    staticDir: existsSync(join(staticDir, 'index.html')) ? staticDir : undefined,
    log: (m) => process.stderr.write(`${m}\n`),
  });

  process.stdout.write(`OhMyFAVE GUI listening on ${gui.server.url}\n`);
  process.stdout.write(`workspace: ${gui.app.workspace}\n`);
  if (!gui.app.bin) {
    process.stdout.write('warning: ohmyfave binary not found; set --ohmyfave-bin or OHMYFAVE_BIN\n');
  }
  if (values.open) openBrowser(gui.server.url);

  const shutdown = (): void => {
    void gui.close().finally(() => process.exit(0));
  };
  process.on('SIGINT', shutdown);
  process.on('SIGTERM', shutdown);
}

main().catch((e: unknown) => {
  process.stderr.write(`ohmyfave-gui: ${e instanceof Error ? e.message : String(e)}\n`);
  process.exit(1);
});
