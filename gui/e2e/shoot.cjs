// Electron-based UI smoke runner. Starts the GUI server against a seeded
// workspace with the real ohmyfave binary, loads the UI in Chromium,
// runs steps from a script file and saves PNG screenshots.
//   xvfb-run -a electron --no-sandbox e2e/shoot.cjs <steps.json> <outDir>
// Each step: {"js": "...", "type": "text", "keys": ["Return"], "wait": ms, "shot": "name", "expect": "js returning truthy"}
const { app, BrowserWindow } = require('electron');
const { readFileSync, mkdirSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');
const { spawn } = require('node:child_process');

app.disableHardwareAcceleration();
app.commandLine.appendSwitch('force-device-scale-factor', '1');

const [stepsFile, outDir, workspace] = process.argv.slice(-3);

function startServer() {
  return new Promise((resolve, reject) => {
    const child = spawn(process.env.NODE_BIN || 'node', [join(__dirname, '..', 'dist', 'server', 'main.mjs'), '--workspace', workspace], {
      stdio: ['ignore', 'pipe', 'inherit'],
      env: { ...process.env, ELECTRON_RUN_AS_NODE: undefined },
    });
    let out = '';
    child.stdout.on('data', (d) => {
      out += d;
      const m = /listening on (\S+)/.exec(out);
      if (m) resolve({ child, url: m[1] });
    });
    child.on('exit', (code) => reject(new Error(`server exited ${code}: ${out}`)));
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

app.whenReady().then(async () => {
  mkdirSync(outDir, { recursive: true });
  const steps = JSON.parse(readFileSync(stepsFile, 'utf8'));
  const { child, url } = await startServer();
  const win = new BrowserWindow({ width: 1600, height: 960, show: true, backgroundColor: '#0f1115', webPreferences: { contextIsolation: true, sandbox: true } });
  const logs = [];
  win.webContents.on('console-message', (e) => logs.push(`[${e.level}] ${e.message}`));
  win.webContents.on('render-process-gone', (_e, d) => logs.push(`renderer gone: ${d.reason}`));
  let failed = 0;
  try {
    await win.loadURL(url);
    await sleep(2500);
    for (const step of steps) {
      if (step.js) {
        try {
          await win.webContents.executeJavaScript(`(async () => { ${step.js} })()`);
        } catch (e) {
          logs.push(`step js error (${step.shot || step.js.slice(0, 40)}): ${e.message}`);
        }
      }
      // "type" inserts text into the focused element (a terminal, for example);
      // "keys" presses named keys in order, e.g. ["Return"] or ["Tab", "Down"].
      if (step.type) await win.webContents.insertText(step.type);
      for (const key of step.keys || []) {
        win.webContents.sendInputEvent({ type: 'keyDown', keyCode: key });
        win.webContents.sendInputEvent({ type: 'keyUp', keyCode: key });
        await sleep(60);
      }
      if (step.wait) await sleep(step.wait);
      if (step.expect) {
        const ok = await win.webContents.executeJavaScript(`(() => { try { return !!(${step.expect}); } catch (e) { return false; } })()`);
        console.log(`${ok ? 'PASS' : 'FAIL'} ${step.name || step.shot || step.expect}`);
        if (!ok) failed++;
      }
      if (step.shot) {
        const img = await win.webContents.capturePage();
        writeFileSync(join(outDir, `${step.shot}.png`), img.toPNG());
        console.log(`shot ${step.shot}.png`);
      }
    }
  } catch (e) {
    console.log(`FATAL ${e.stack}`);
    failed++;
  } finally {
    writeFileSync(join(outDir, 'console.log'), logs.join('\n'));
    const errors = logs.filter((l) => /^\[(error|3)\]|renderer gone|step js error/.test(l));
    console.log(`console errors: ${errors.length}`);
    for (const e of errors.slice(0, 20)) console.log(`  ${e}`);
    child.kill();
    app.exit(failed ? 1 : 0);
  }
});
