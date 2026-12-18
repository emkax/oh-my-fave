// Build script for the OhMyFAVE GUI. Uses esbuild only; no Rust compilation.
//   node build.mjs          production build (minified, no sourcemaps)
//   node build.mjs --dev    development build (sourcemaps, not minified)
import { build } from 'esbuild';
import { cpSync, existsSync, mkdirSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = dirname(fileURLToPath(import.meta.url));
const dev = process.argv.includes('--dev');
const out = join(root, 'dist');

rmSync(out, { recursive: true, force: true });
mkdirSync(join(out, 'web'), { recursive: true });

const common = {
  bundle: true,
  minify: !dev,
  sourcemap: dev ? 'linked' : false,
  logLevel: 'warning',
  legalComments: 'none',
};

const started = Date.now();
const jobs = [
  // Local API + WebSocket server (Node). npm packages stay external so the
  // native node-pty addon is resolved from node_modules at runtime.
  build({
    ...common,
    entryPoints: [join(root, 'server/main.ts')],
    outfile: join(out, 'server/main.mjs'),
    platform: 'node',
    format: 'esm',
    target: 'node22',
    packages: 'external',
  }),
  // Web UI (Preact + Monaco + xterm.js + codicons).
  build({
    ...common,
    entryPoints: { app: join(root, 'web/main.tsx') },
    outdir: join(out, 'web'),
    platform: 'browser',
    format: 'esm',
    target: 'es2022',
    jsx: 'automatic',
    jsxImportSource: 'preact',
    loader: { '.ttf': 'file', '.woff': 'file', '.woff2': 'file', '.svg': 'file', '.png': 'file' },
    assetNames: 'assets/[name]-[hash]',
  }),
  // Monaco language workers, bundled as classic workers.
  build({
    ...common,
    entryPoints: {
      'editor.worker': 'monaco-editor/editor/editor.worker.js',
      'json.worker': 'monaco-editor/language/json/json.worker.js',
      'css.worker': 'monaco-editor/language/css/css.worker.js',
      'html.worker': 'monaco-editor/language/html/html.worker.js',
      'ts.worker': 'monaco-editor/language/typescript/ts.worker.js',
    },
    outdir: join(out, 'web/workers'),
    platform: 'browser',
    format: 'iife',
    target: 'es2022',
  }),
];

// Electron main process (runs the same server in-process) and preload.
if (existsSync(join(root, 'desktop/main.ts'))) {
  jobs.push(
    build({
      ...common,
      entryPoints: [join(root, 'desktop/main.ts')],
      outfile: join(out, 'desktop/main.cjs'),
      platform: 'node',
      format: 'cjs',
      target: 'node22',
      packages: 'external',
    }),
    build({
      ...common,
      entryPoints: [join(root, 'desktop/preload.ts')],
      outfile: join(out, 'desktop/preload.cjs'),
      platform: 'node',
      format: 'cjs',
      target: 'node22',
      external: ['electron'],
    }),
  );
}

await Promise.all(jobs);

cpSync(join(root, 'web/index.html'), join(out, 'web/index.html'));
cpSync(join(root, 'web/favicon.svg'), join(out, 'web/favicon.svg'));

console.log(`ohmyfave-gui build ${dev ? '(dev) ' : ''}done in ${Date.now() - started} ms -> ${out}`);
