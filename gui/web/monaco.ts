// Monaco (the VS Code editor) setup: workers, theme and language mapping.

import * as monaco from 'monaco-editor';

const WORKERS: Record<string, string> = {
  json: 'json.worker',
  css: 'css.worker',
  scss: 'css.worker',
  less: 'css.worker',
  html: 'html.worker',
  handlebars: 'html.worker',
  razor: 'html.worker',
  typescript: 'ts.worker',
  javascript: 'ts.worker',
};

(self as unknown as { MonacoEnvironment: monaco.Environment }).MonacoEnvironment = {
  getWorkerUrl: (_moduleId: string, label: string) => `/workers/${WORKERS[label] ?? 'editor.worker'}.js`,
};

monaco.editor.defineTheme('ohmyfave-dark', {
  base: 'vs-dark',
  inherit: true,
  rules: [],
  colors: {
    'editor.background': '#111111',
    'editor.foreground': '#e5e7eb',
    'editor.lineHighlightBackground': '#1a1a1a',
    'editorGutter.background': '#111111',
    'editorLineNumber.foreground': '#4b5263',
    'editorLineNumber.activeForeground': '#c9d1e3',
    'editorCursor.foreground': '#ed8747',
    'editor.selectionBackground': '#ed874740',
    'editor.inactiveSelectionBackground': '#ed874726',
    'editor.findMatchHighlightBackground': '#fab80c33',
    'editorIndentGuide.background1': '#ffffff0f',
    'editorIndentGuide.activeBackground1': '#ffffff2e',
    'minimap.background': '#111111',
    'scrollbarSlider.background': '#ffffff14',
    'scrollbarSlider.hoverBackground': '#ffffff26',
    'diffEditor.insertedTextBackground': '#4ade8026',
    'diffEditor.removedTextBackground': '#f8717126',
  },
});

const EXT: Record<string, string> = {
  rs: 'rust', ts: 'typescript', tsx: 'typescript', mts: 'typescript', cts: 'typescript', js: 'javascript', jsx: 'javascript',
  mjs: 'javascript', cjs: 'javascript', json: 'json', jsonl: 'json', md: 'markdown', markdown: 'markdown', toml: 'ini', ini: 'ini',
  yaml: 'yaml', yml: 'yaml', py: 'python', go: 'go', java: 'java', kt: 'kotlin', c: 'c', h: 'c', cc: 'cpp', cpp: 'cpp',
  hpp: 'cpp', cs: 'csharp', css: 'css', scss: 'scss', less: 'less', html: 'html', htm: 'html', xml: 'xml', svg: 'xml',
  sh: 'shell', bash: 'shell', zsh: 'shell', ps1: 'powershell', sql: 'sql', dockerfile: 'dockerfile', rb: 'ruby', php: 'php',
  swift: 'swift', lua: 'lua', r: 'r', csv: 'plaintext', txt: 'plaintext', lock: 'plaintext', graphql: 'graphql',
};

export function languageFor(path: string): string {
  const name = path.split('/').pop()?.toLowerCase() ?? '';
  if (name === 'dockerfile') return 'dockerfile';
  if (name === 'makefile') return 'plaintext';
  if (name === 'cargo.lock') return 'ini';
  const ext = name.includes('.') ? name.split('.').pop() ?? '' : '';
  return EXT[ext] ?? 'plaintext';
}

export const EDITOR_OPTIONS: monaco.editor.IStandaloneEditorConstructionOptions = {
  theme: 'ohmyfave-dark',
  automaticLayout: true,
  fontFamily: "'JetBrains Mono', 'Cascadia Code', 'Fira Code', Menlo, Consolas, 'DejaVu Sans Mono', monospace",
  fontSize: 13,
  lineHeight: 20,
  minimap: { enabled: true, scale: 1, renderCharacters: false },
  smoothScrolling: true,
  scrollBeyondLastLine: false,
  renderWhitespace: 'selection',
  bracketPairColorization: { enabled: true },
  guides: { bracketPairs: 'active', indentation: true },
  stickyScroll: { enabled: true },
  padding: { top: 8 },
  tabSize: 2,
};

export { monaco };
