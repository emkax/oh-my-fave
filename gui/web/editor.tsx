// Editor area: tab strip, Monaco file editor, diff against HEAD, and
// read-only artifact / report viewers.

import type { JSX } from 'preact';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { api, q } from './api.ts';
import { renderMarkdown } from './markdown.ts';
import { EDITOR_OPTIONS, languageFor, monaco } from './monaco.ts';
import {
  activeTab,
  closeTab,
  confirm,
  dirtyTabs,
  fsVersion,
  notify,
  openFile,
  revealLine,
  setDirty,
  showManager,
  tabs,
  type EditorTab,
} from './state.ts';
import { CliLine, Empty, ErrorBox, Icon, Loading } from './ui.tsx';

// One Monaco model per file path, kept while its tab is open so undo history survives tab switches.
const models = new Map<string, { model: monaco.editor.ITextModel; mtimeMs: number; saved: number; readOnly: boolean }>();

function disposeModel(path: string): void {
  models.get(path)?.model.dispose();
  models.delete(path);
}

export async function saveFile(path: string): Promise<boolean> {
  const entry = models.get(path);
  if (!entry || entry.readOnly) return false;
  const content = entry.model.getValue();
  let r = await api.put<{ mtimeMs: number }>('/api/fs/write', { path, content, expectedMtimeMs: entry.mtimeMs });
  if (r.status === 409) {
    const overwrite = await confirm({
      title: 'File changed on disk',
      body: `${path} was modified outside the editor after you opened it, possibly by an agent. Overwrite it with your version?`,
      confirmLabel: 'Overwrite',
      danger: true,
    });
    if (!overwrite) return false;
    r = await api.put<{ mtimeMs: number }>('/api/fs/write', { path, content });
  }
  if (!r.ok || !r.data) {
    notify('error', `Could not save ${path}`, r.error);
    return false;
  }
  entry.mtimeMs = r.data.mtimeMs;
  entry.saved = entry.model.getAlternativeVersionId();
  setDirty(`file:${path}`, false);
  return true;
}

export async function requestCloseTab(tab: EditorTab): Promise<void> {
  if (tab.kind === 'file' && dirtyTabs.value.has(tab.id)) {
    const discard = await confirm({
      title: `Close ${tab.title}?`,
      body: 'This file has unsaved changes. Closing the tab discards them.',
      confirmLabel: 'Discard changes',
      danger: true,
    });
    if (!discard) return;
  }
  closeTab(tab.id);
  if (tab.kind === 'file' && !tabs.value.some((t) => t.kind === 'file' && t.path === tab.path)) disposeModel(tab.path);
}

function TabStrip(): JSX.Element {
  const list = tabs.value;
  return (
    <div class="tab-strip" role="tablist">
      {list.map((t) => {
        const active = t.id === activeTab.value;
        const dirty = dirtyTabs.value.has(t.id);
        const icon = t.kind === 'diff' ? 'git-compare' : t.kind === 'artifact' ? 'output' : t.kind === 'report' ? 'graph' : 'file';
        return (
          <div
            key={t.id}
            role="tab"
            aria-selected={active}
            class={`tab ${active ? 'active' : ''} ${t.kind === 'file' && t.preview ? 'preview' : ''}`}
            onClick={() => (activeTab.value = t.id)}
            onAuxClick={(e) => e.button === 1 && void requestCloseTab(t)}
            onDblClick={() => t.kind === 'file' && openFile(t.path)}
            title={'path' in t ? t.path : t.title}
          >
            <Icon name={icon} />
            <span class="tab-title">{t.title}</span>
            <button
              class={`tab-close ${dirty ? 'dirty' : ''}`}
              aria-label={`Close ${t.title}`}
              onClick={(e) => {
                e.stopPropagation();
                void requestCloseTab(t);
              }}
            >
              <Icon name={dirty ? 'circle-filled' : 'close'} />
            </button>
          </div>
        );
      })}
    </div>
  );
}

function Breadcrumbs({ path }: { path: string }): JSX.Element {
  return (
    <div class="breadcrumbs">
      {path.split('/').map((p, i, all) => (
        <span key={i}>
          {p}
          {i < all.length - 1 ? <Icon name="chevron-right" /> : null}
        </span>
      ))}
    </div>
  );
}

function FileEditor({ tab }: { tab: Extract<EditorTab, { kind: 'file' }> }): JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<monaco.editor.IStandaloneCodeEditor | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [binary, setBinary] = useState(false);
  const [readOnly, setReadOnly] = useState(false);
  const [changedOnDisk, setChangedOnDisk] = useState(false);

  useEffect(() => {
    let live = true;
    let sub: monaco.IDisposable | undefined;
    setError(null);
    setBinary(false);
    setChangedOnDisk(false);
    const mount = (entry: { model: monaco.editor.ITextModel; readOnly: boolean; saved: number }): void => {
      if (!live || !host.current) return;
      setReadOnly(entry.readOnly);
      const ed = monaco.editor.create(host.current, { ...EDITOR_OPTIONS, model: entry.model, readOnly: entry.readOnly });
      editor.current = ed;
      sub = entry.model.onDidChangeContent(() => setDirty(tab.id, entry.model.getAlternativeVersionId() !== entry.saved));
      ed.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => void saveFile(tab.path));
      const target = revealLine.value;
      if (target && target.path === tab.path) {
        ed.revealLineInCenter(target.line);
        ed.setPosition({ lineNumber: target.line, column: target.column });
        revealLine.value = null;
      }
      ed.focus();
    };
    const existing = models.get(tab.path);
    if (existing) {
      mount(existing);
    } else {
      void api.get<{ content?: string; binary: boolean; mtimeMs: number; readOnly: boolean }>(`/api/fs/read${q({ path: tab.path })}`).then((r) => {
        if (!live) return;
        if (!r.ok || !r.data) {
          setError(r.error ?? 'could not open file');
          return;
        }
        if (r.data.binary) {
          setBinary(true);
          return;
        }
        const uri = monaco.Uri.from({ scheme: 'workspace', path: `/${tab.path}` });
        const model = monaco.editor.getModel(uri) ?? monaco.editor.createModel(r.data.content ?? '', languageFor(tab.path), uri);
        const entry = { model, mtimeMs: r.data.mtimeMs, saved: model.getAlternativeVersionId(), readOnly: r.data.readOnly };
        models.set(tab.path, entry);
        mount(entry);
      });
    }
    return () => {
      live = false;
      sub?.dispose();
      editor.current?.dispose();
      editor.current = null;
    };
  }, [tab.path]);

  // Pick up changes written by agents or the terminal while the file is open.
  const fsv = fsVersion.value;
  useEffect(() => {
    const entry = models.get(tab.path);
    if (!entry) return;
    void api.get<{ content?: string; mtimeMs: number }>(`/api/fs/read${q({ path: tab.path })}`).then((r) => {
      if (!r.ok || !r.data || Math.abs(r.data.mtimeMs - entry.mtimeMs) < 1) return;
      if (dirtyTabs.value.has(tab.id)) {
        setChangedOnDisk(true);
        return;
      }
      entry.model.setValue(r.data.content ?? '');
      entry.mtimeMs = r.data.mtimeMs;
      entry.saved = entry.model.getAlternativeVersionId();
      setDirty(tab.id, false);
    });
  }, [fsv]);

  if (error) return <ErrorBox error={error} />;
  if (binary) return <Empty icon="file-binary" title="Binary file">This file is not shown because it is binary.</Empty>;
  return (
    <div class="editor-pane">
      <Breadcrumbs path={tab.path} />
      {readOnly ? (
        <div class="editor-banner">
          <Icon name="lock" /> Read-only: harness state and git internals are only changed by the ohmyfave control plane.
        </div>
      ) : null}
      {changedOnDisk ? (
        <div class="editor-banner warn">
          <Icon name="warning" /> This file changed on disk while you were editing. Saving will ask before overwriting.
        </div>
      ) : null}
      <div class="monaco-host" ref={host} />
    </div>
  );
}

function DiffEditor({ tab }: { tab: Extract<EditorTab, { kind: 'diff' }> }): JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const fsv = fsVersion.value;
  useEffect(() => {
    let live = true;
    let diff: monaco.editor.IStandaloneDiffEditor | undefined;
    const created: monaco.editor.ITextModel[] = [];
    void Promise.all([
      api.get<{ content: string }>(`/api/git/head${q({ path: tab.path })}`),
      api.get<{ content?: string; binary?: boolean }>(`/api/fs/read${q({ path: tab.path })}`),
    ]).then(([head, work]) => {
      if (!live || !host.current) return;
      if (!head.ok) {
        setError(head.error ?? 'could not read HEAD');
        return;
      }
      const lang = languageFor(tab.path);
      const original = monaco.editor.createModel(head.data?.content ?? '', lang);
      const modified = monaco.editor.createModel(work.ok ? work.data?.content ?? '' : '', lang);
      created.push(original, modified);
      diff = monaco.editor.createDiffEditor(host.current, { ...EDITOR_OPTIONS, readOnly: true, renderSideBySide: true, originalEditable: false });
      diff.setModel({ original, modified });
    });
    return () => {
      live = false;
      diff?.dispose();
      for (const m of created) m.dispose();
    };
  }, [tab.path, fsv]);
  if (error) return <ErrorBox error={error} />;
  return (
    <div class="editor-pane">
      <div class="breadcrumbs">
        <Icon name="git-compare" /> {tab.path} <span class="muted">HEAD ↔ Working Tree</span>
        <button class="btn small" onClick={() => openFile(tab.path)}>
          Open file
        </button>
      </div>
      <div class="monaco-host" ref={host} />
    </div>
  );
}

export function MarkdownView({ source }: { source: string }): JSX.Element {
  const html = useMemo(() => renderMarkdown(source), [source]);
  return <div class="markdown" dangerouslySetInnerHTML={{ __html: html }} />;
}

function ReadOnlyCode({ content, path }: { content: string; path: string }): JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!host.current) return;
    const model = monaco.editor.createModel(content, languageFor(path));
    const ed = monaco.editor.create(host.current, { ...EDITOR_OPTIONS, model, readOnly: true, minimap: { enabled: false } });
    return () => {
      ed.dispose();
      model.dispose();
    };
  }, [content, path]);
  return <div class="monaco-host" ref={host} />;
}

function ArtifactView({ tab }: { tab: Extract<EditorTab, { kind: 'artifact' }> }): JSX.Element {
  const [data, setData] = useState<{ content?: string; binary: boolean } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [raw, setRaw] = useState(false);
  useEffect(() => {
    void api.get<{ content?: string; binary: boolean }>(`/api/artifacts${q({ path: tab.path })}`).then((r) => {
      if (r.ok && r.data) setData(r.data);
      else setError(r.error ?? 'could not read artifact');
    });
  }, [tab.path]);
  if (error) return <ErrorBox error={error} />;
  if (!data) return <Loading />;
  if (data.binary) return <Empty icon="file-binary" title="Binary artifact" />;
  const isMd = /\.(md|markdown)$/i.test(tab.path);
  return (
    <div class="editor-pane">
      <div class="breadcrumbs">
        <Icon name="output" /> Artifact <span class="muted">{tab.path}</span>
        {isMd ? (
          <button class="btn small" onClick={() => setRaw(!raw)}>
            {raw ? 'Rendered' : 'Source'}
          </button>
        ) : null}
      </div>
      {isMd && !raw ? (
        <div class="doc-scroll">
          <MarkdownView source={data.content ?? ''} />
        </div>
      ) : (
        <ReadOnlyCode content={data.content ?? ''} path={tab.path} />
      )}
    </div>
  );
}

function ReportView({ tab }: { tab: Extract<EditorTab, { kind: 'report' }> }): JSX.Element {
  const [md, setMd] = useState<{ text: string; cli?: string | undefined } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    void api.get<string>(`/api/runs/${encodeURIComponent(tab.runId)}/report?format=md`).then((r) => {
      if (r.ok) setMd({ text: r.data ?? '', cli: r.cli });
      else setError(r.error ?? 'could not render report');
    });
  }, [tab.runId]);
  const exportReport = async (format: 'md' | 'json'): Promise<void> => {
    const r = await api.post<{ path: string }>(`/api/runs/${encodeURIComponent(tab.runId)}/report/export`, { format });
    if (r.ok && r.data) {
      notify('success', `Report saved to ${r.data.path}`, undefined, r.cli);
      openFile(r.data.path);
    } else notify('error', 'Export failed', r.error, r.cli);
  };
  if (error) return <ErrorBox error={error} />;
  if (!md) return <Loading label="Rendering redacted report" />;
  return (
    <div class="editor-pane">
      <div class="breadcrumbs">
        <Icon name="graph" /> Run report <span class="muted">{tab.runId}</span>
        <button class="btn small" onClick={() => void exportReport('md')}>
          <Icon name="save" /> Save .md
        </button>
        <button class="btn small" onClick={() => void exportReport('json')}>
          <Icon name="json" /> Save .json
        </button>
      </div>
      <div class="doc-scroll">
        <CliLine cli={md.cli} />
        <MarkdownView source={md.text} />
      </div>
    </div>
  );
}

function Watermark(): JSX.Element {
  const keys: Array<[string, string]> = [
    ['Show all commands', 'Ctrl+Shift+P'],
    ['Go to file', 'Ctrl+P'],
    ['Toggle Editor / Agent Manager', 'Ctrl+Shift+M'],
    ['Toggle terminal', 'Ctrl+`'],
    ['Find in files', 'Ctrl+Shift+F'],
  ];
  return (
    <div class="watermark">
      <div class="watermark-logo">
        <img src="/favicon.svg" alt="" width="72" height="72" />
        <div class="brand" style={{ fontSize: '22px' }}>
          <span class="brand-oh">OhMy</span>
          <span class="brand-fave">FAVE</span>
        </div>
      </div>
      <dl>
        {keys.map(([label, key]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>
              {key.split('+').map((k, i) => (
                <kbd key={i}>{k}</kbd>
              ))}
            </dd>
          </div>
        ))}
      </dl>
      <button class="btn primary" onClick={() => showManager('start')}>
        <Icon name="rocket" /> Getting started
      </button>
    </div>
  );
}

export function EditorArea(): JSX.Element {
  const tab = tabs.value.find((t) => t.id === activeTab.value);
  return (
    <div class="editor-area">
      {tabs.value.length ? <TabStrip /> : null}
      <div class="editor-body">
        {!tab ? <Watermark /> : null}
        {tab?.kind === 'file' ? <FileEditor key={tab.id} tab={tab} /> : null}
        {tab?.kind === 'diff' ? <DiffEditor key={tab.id} tab={tab} /> : null}
        {tab?.kind === 'artifact' ? <ArtifactView key={tab.id} tab={tab} /> : null}
        {tab?.kind === 'report' ? <ReportView key={tab.id} tab={tab} /> : null}
      </div>
    </div>
  );
}
