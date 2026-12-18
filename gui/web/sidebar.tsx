// Editor side bar views: Explorer, Search and Source Control.

import type { JSX } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { api, q } from './api.ts';
import {
  activeTab,
  confirm,
  fsVersion,
  notify,
  openDiff,
  openFile,
  prompt,
  stateVersion,
  status,
  workspaceName,
} from './state.ts';
import { Empty, ErrorBox, Icon, Loading } from './ui.tsx';

interface DirEntry {
  name: string;
  path: string;
  type: 'file' | 'dir';
  symlink: boolean;
  size: number;
  protected: boolean;
}

const FILE_ICONS: Record<string, string> = {
  md: 'markdown', json: 'json', toml: 'settings', yaml: 'settings', yml: 'settings', lock: 'lock',
  rs: 'file-code', ts: 'file-code', tsx: 'file-code', js: 'file-code', mjs: 'file-code', py: 'file-code', sh: 'terminal',
  png: 'file-media', jpg: 'file-media', svg: 'file-media', pdf: 'file-pdf', zip: 'file-zip', db: 'database', csv: 'table',
};

function fileIcon(name: string): string {
  const ext = name.includes('.') ? name.split('.').pop()!.toLowerCase() : '';
  return FILE_ICONS[ext] ?? 'file';
}

const expanded = new Set<string>(['']);
const SPECIAL: Record<string, { icon: string; hint: string }> = {
  'to-create': { icon: 'inbox', hint: 'Project intake: put requests and examples here, PM output lands in generated/' },
  skills: { icon: 'library', hint: 'Curated SKILL.md packages available to role sessions' },
  '.harness-state': { icon: 'database', hint: 'Durable harness state (read-only in the GUI)' },
};

function TreeNode({ entry, depth, onChanged }: { entry: DirEntry; depth: number; onChanged: () => void }): JSX.Element {
  const [open, setOpen] = useState(expanded.has(entry.path));
  const [children, setChildren] = useState<DirEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const fsv = fsVersion.value;
  const sv = stateVersion.value;

  useEffect(() => {
    if (entry.type !== 'dir' || !open) return;
    void api.get<{ entries: DirEntry[] }>(`/api/fs/list${q({ path: entry.path })}`).then((r) => {
      if (r.ok && r.data) {
        setChildren(r.data.entries);
        setError(null);
      } else setError(r.error ?? 'cannot list folder');
    });
  }, [open, entry.path, fsv, sv]);

  const toggle = (): void => {
    if (entry.type === 'file') {
      openFile(entry.path, { preview: true });
      return;
    }
    const next = !open;
    if (next) expanded.add(entry.path);
    else expanded.delete(entry.path);
    setOpen(next);
  };

  const special = depth === 0 ? SPECIAL[entry.name] : undefined;
  const active = activeTab.value === `file:${entry.path}`;
  return (
    <div>
      <div
        class={`tree-row ${active ? 'active' : ''} ${entry.protected ? 'protected' : ''}`}
        style={{ paddingLeft: `${8 + depth * 12}px` }}
        onClick={toggle}
        onDblClick={() => entry.type === 'file' && openFile(entry.path)}
        onContextMenu={(e) => {
          e.preventDefault();
          void fileMenu(entry, onChanged);
        }}
        title={special?.hint ?? entry.path}
        role="treeitem"
        aria-expanded={entry.type === 'dir' ? open : undefined}
      >
        {entry.type === 'dir' ? <Icon name={open ? 'chevron-down' : 'chevron-right'} class="twist" /> : <span class="twist" />}
        <Icon name={special?.icon ?? (entry.type === 'dir' ? (open ? 'folder-opened' : 'folder') : fileIcon(entry.name))} />
        <span class="tree-label">{entry.name}</span>
        {entry.symlink ? <Icon name="link" class="muted" title="Symbolic link" /> : null}
        {entry.protected ? <Icon name="lock" class="muted" title="Read-only" /> : null}
      </div>
      {open && error ? <div class="tree-error" style={{ paddingLeft: `${20 + depth * 12}px` }}>{error}</div> : null}
      {open && children
        ? children.map((c) => <TreeNode key={c.path} entry={c} depth={depth + 1} onChanged={onChanged} />)
        : null}
    </div>
  );
}

async function fileMenu(entry: DirEntry, onChanged: () => void): Promise<void> {
  if (entry.protected) {
    notify('info', `${entry.name} is read-only`, 'Harness state and git internals are only changed by the ohmyfave control plane.');
    return;
  }
  const action = await prompt({
    title: entry.path,
    fields: [
      {
        name: 'action',
        label: 'Action',
        value: entry.type === 'dir' ? 'newFile' : 'rename',
        options: [
          ...(entry.type === 'dir' ? [{ value: 'newFile', label: 'New file here' }, { value: 'newDir', label: 'New folder here' }] : []),
          { value: 'rename', label: 'Rename or move' },
          { value: 'delete', label: 'Delete' },
        ],
      },
    ],
    submitLabel: 'Continue',
  });
  if (!action) return;
  const base = entry.type === 'dir' ? entry.path : entry.path.split('/').slice(0, -1).join('/');
  if (action.action === 'newFile' || action.action === 'newDir') await createEntry(action.action === 'newFile' ? 'file' : 'dir', base);
  else if (action.action === 'rename') {
    const v = await prompt({ title: `Rename ${entry.name}`, fields: [{ name: 'to', label: 'New path', value: entry.path, required: true }], submitLabel: 'Rename' });
    if (!v) return;
    const r = await api.post('/api/fs/rename', { from: entry.path, to: v.to });
    if (r.ok) notify('success', `Renamed to ${v.to}`);
    else notify('error', 'Rename failed', r.error);
  } else if (action.action === 'delete') {
    const ok = await confirm({
      title: `Delete ${entry.name}?`,
      body: entry.type === 'dir' ? 'The folder and everything in it will be deleted from disk.' : 'The file will be deleted from disk.',
      facts: [['Path', entry.path]],
      confirmLabel: 'Delete',
      danger: true,
    });
    if (!ok) return;
    const r = await api.post('/api/fs/delete', { path: entry.path, confirm: true });
    if (r.ok) notify('success', `Deleted ${entry.path}`);
    else notify('error', 'Delete failed', r.error);
  }
  onChanged();
}

export async function createEntry(kind: 'file' | 'dir', base = ''): Promise<void> {
  const v = await prompt({
    title: kind === 'file' ? 'New file' : 'New folder',
    fields: [{ name: 'path', label: 'Path', value: base ? `${base}/` : '', placeholder: kind === 'file' ? 'src/new-file.ts' : 'src/new-folder', required: true }],
    submitLabel: 'Create',
  });
  if (!v) return;
  const r = await api.post<{ path: string }>('/api/fs/create', { path: v.path, kind });
  if (!r.ok || !r.data) {
    notify('error', 'Create failed', r.error);
    return;
  }
  if (kind === 'file') openFile(r.data.path);
}

export function ExplorerView(): JSX.Element {
  const [root, setRoot] = useState<DirEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const fsv = fsVersion.value;
  const sv = stateVersion.value;
  const ws = status.value?.workspace;
  useEffect(() => {
    void api.get<{ entries: DirEntry[] }>('/api/fs/list').then((r) => {
      if (r.ok && r.data) {
        setRoot(r.data.entries);
        setError(null);
      } else setError(r.error ?? 'cannot list workspace');
    });
  }, [fsv, sv, tick, ws]);
  return (
    <div class="side-view">
      <div class="side-header">
        <span>Explorer</span>
        <div class="side-actions">
          <button class="icon-btn" title="New file" aria-label="New file" onClick={() => void createEntry('file')}>
            <Icon name="new-file" />
          </button>
          <button class="icon-btn" title="New folder" aria-label="New folder" onClick={() => void createEntry('dir')}>
            <Icon name="new-folder" />
          </button>
          <button class="icon-btn" title="Refresh" aria-label="Refresh explorer" onClick={() => setTick(tick + 1)}>
            <Icon name="refresh" />
          </button>
        </div>
      </div>
      <div class="side-section-title" title={ws}>
        <Icon name="chevron-down" /> {workspaceName.value}
      </div>
      <div class="tree" role="tree">
        {error ? <ErrorBox error={error} /> : null}
        {!root && !error ? <Loading /> : null}
        {root?.length === 0 ? <Empty icon="folder" title="Empty folder" /> : null}
        {root?.map((e) => <TreeNode key={`${e.path}:${ws}`} entry={e} depth={0} onChanged={() => setTick((t) => t + 1)} />)}
      </div>
    </div>
  );
}

interface SearchResult {
  path: string;
  matches: Array<{ line: number; column: number; length: number; preview: string }>;
}

export function SearchView(): JSX.Element {
  const [query, setQuery] = useState('');
  const [caseSensitive, setCase] = useState(false);
  const [wholeWord, setWord] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ results: SearchResult[]; matchCount: number; truncated: boolean; filesSearched: number } | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = async (): Promise<void> => {
    if (!query) return;
    setBusy(true);
    const r = await api.post('/api/fs/search', { query, caseSensitive, wholeWord });
    setBusy(false);
    if (r.ok) {
      setResult(r.data);
      setError(null);
    } else setError(r.error ?? 'search failed');
  };

  return (
    <div class="side-view">
      <div class="side-header">
        <span>Search</span>
      </div>
      <div class="search-box">
        <input
          id="search-input"
          value={query}
          placeholder="Search"
          onInput={(e) => setQuery(e.currentTarget.value)}
          onKeyDown={(e) => e.key === 'Enter' && void run()}
          aria-label="Search text"
        />
        <button class={`toggle ${caseSensitive ? 'on' : ''}`} title="Match case" aria-pressed={caseSensitive} onClick={() => setCase(!caseSensitive)}>
          <Icon name="case-sensitive" />
        </button>
        <button class={`toggle ${wholeWord ? 'on' : ''}`} title="Match whole word" aria-pressed={wholeWord} onClick={() => setWord(!wholeWord)}>
          <Icon name="whole-word" />
        </button>
      </div>
      <div class="side-scroll">
        {busy ? <Loading label="Searching" /> : null}
        {error ? <ErrorBox error={error} /> : null}
        {result && !busy ? (
          <div class="muted small pad">
            {result.matchCount} results in {result.results.length} files ({result.filesSearched} searched)
            {result.truncated ? ', showing the first 2000' : ''}
          </div>
        ) : null}
        {result?.results.map((f) => (
          <div key={f.path} class="search-file">
            <div class="tree-row" title={f.path} onClick={() => openFile(f.path, { preview: true })}>
              <Icon name={fileIcon(f.path)} />
              <span class="tree-label">{f.path.split('/').pop()}</span>
              <span class="muted small ellipsis">{f.path}</span>
              <span class="count">{f.matches.length}</span>
            </div>
            {f.matches.slice(0, 50).map((m) => (
              <div key={`${m.line}:${m.column}`} class="search-match" onClick={() => openFile(f.path, { line: m.line, column: m.column, preview: true })}>
                <span class="muted">{m.line}</span> <span>{m.preview}</span>
              </div>
            ))}
          </div>
        ))}
      </div>
    </div>
  );
}

interface GitChange {
  path: string;
  from?: string;
  code: string;
  staged: boolean;
  unstaged: boolean;
  kind: string;
}

const KIND_LETTER: Record<string, string> = { modified: 'M', added: 'A', deleted: 'D', renamed: 'R', copied: 'C', untracked: 'U', conflict: '!', typechange: 'T' };

export function ScmView(): JSX.Element {
  const [st, setSt] = useState<{ repo: boolean; branch: string | null; head: string | null; ahead: number; behind: number; changes: GitChange[] } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const fsv = fsVersion.value;
  const sv = stateVersion.value;
  useEffect(() => {
    void api.get('/api/git/status').then((r) => {
      if (r.ok) {
        setSt(r.data);
        setError(null);
      } else setError(r.error ?? 'git status failed');
    });
  }, [fsv, sv, tick]);
  const isState = (c: GitChange): boolean => /^\.harness(-state)?(\/|$)/.test(c.path);
  const staged = st?.changes.filter((c) => c.staged && !isState(c)) ?? [];
  const unstaged = st?.changes.filter((c) => c.unstaged && !isState(c)) ?? [];
  const stateChanges = st?.changes.filter(isState) ?? [];
  const [showState, setShowState] = useState(false);
  const row = (c: GitChange): JSX.Element => (
    <div key={`${c.path}:${c.code}`} class="tree-row" title={c.from ? `${c.from} → ${c.path}` : c.path} onClick={() => (c.kind === 'deleted' ? openDiff(c.path) : c.kind === 'untracked' ? openFile(c.path, { preview: true }) : openDiff(c.path))}>
      <Icon name={fileIcon(c.path)} />
      <span class="tree-label">{c.path.split('/').pop()}</span>
      <span class="muted small ellipsis">{c.path.split('/').slice(0, -1).join('/')}</span>
      <span class={`scm-letter kind-${c.kind}`}>{KIND_LETTER[c.kind] ?? '?'}</span>
    </div>
  );
  return (
    <div class="side-view">
      <div class="side-header">
        <span>Source Control</span>
        <div class="side-actions">
          <button class="icon-btn" title="Refresh" aria-label="Refresh source control" onClick={() => setTick(tick + 1)}>
            <Icon name="refresh" />
          </button>
        </div>
      </div>
      <div class="side-scroll">
        {error ? <ErrorBox error={error} /> : null}
        {st && !st.repo ? <Empty icon="source-control" title="Not a git repository">Run <code>git init</code> in the terminal to track changes.</Empty> : null}
        {st?.repo ? (
          <>
            <div class="pad small">
              <Icon name="git-branch" /> {st.branch ?? '(detached)'} {st.head ? <span class="muted">{st.head.slice(0, 8)}</span> : <span class="muted">no commits</span>}
              {st.ahead || st.behind ? (
                <span class="muted"> · ↑{st.ahead} ↓{st.behind}</span>
              ) : null}
            </div>
            <div class="pad small muted">Changes are read-only here. Commit from the terminal with git.</div>
            {staged.length ? (
              <>
                <div class="side-section-title">Staged Changes <span class="count">{staged.length}</span></div>
                {staged.map(row)}
              </>
            ) : null}
            <div class="side-section-title">Changes <span class="count">{unstaged.length}</span></div>
            {unstaged.length === 0 ? <div class="pad small muted">No changes in the working tree.</div> : unstaged.map(row)}
            {stateChanges.length ? (
              <>
                <div class="tree-row" onClick={() => setShowState(!showState)} title="Harness state written by ohmyfave. Add .harness-state/ to .gitignore to hide it.">
                  <Icon name={showState ? 'chevron-down' : 'chevron-right'} class="twist" />
                  <Icon name="database" />
                  <span class="tree-label muted">Harness state (.harness-state/)</span>
                  <span class="count">{stateChanges.length}</span>
                </div>
                {showState ? stateChanges.map(row) : null}
                {showState ? <div class="pad small muted">Tip: add <code>.harness-state/</code> to <code>.gitignore</code>.</div> : null}
              </>
            ) : null}
          </>
        ) : null}
      </div>
    </div>
  );
}
