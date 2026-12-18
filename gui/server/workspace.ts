// Workspace file access for the Editor view, confined to the open folder.
// Every path is a workspace-relative POSIX path. Paths are resolved with
// realpath so symlinks cannot escape the workspace, and writes into .git/,
// .harness-state/ and .harness/ are refused.

import { execFile } from 'node:child_process';
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { readFile, stat } from 'node:fs/promises';
import { dirname, isAbsolute, join, posix, relative, sep, win32 } from 'node:path';
import { ApiError } from './http.ts';
import { ValidationError } from './validate.ts';

export const MAX_READ_BYTES = 5 * 1024 * 1024;
export const MAX_WRITE_BYTES = 5 * 1024 * 1024;
const MAX_LIST_ENTRIES = 5000;
const MAX_INDEX_FILES = 50_000;
const MAX_SEARCH_RESULTS = 2000;
const MAX_SEARCH_FILE_BYTES = 1024 * 1024;
const PROTECTED_TOP = new Set(['.git', '.harness-state', '.harness']);
const HIDDEN_IN_TREE = new Set(['.git']);
const SKIP_WALK = new Set(['.git', 'node_modules', 'target', 'dist', '.harness-state', '.harness']);

export interface DirEntry {
  name: string;
  path: string;
  type: 'file' | 'dir';
  symlink: boolean;
  size: number;
  protected: boolean;
}

export interface FileContent {
  path: string;
  size: number;
  mtimeMs: number;
  binary: boolean;
  readOnly: boolean;
  content?: string;
}

export interface SearchMatch {
  line: number;
  column: number;
  length: number;
  preview: string;
}

export interface SearchFileResult {
  path: string;
  matches: SearchMatch[];
}

/** Normalizes a client path to a clean workspace-relative POSIX path ('' is the root). */
export function cleanRelPath(input: unknown, label = 'path'): string {
  if (input === undefined || input === null || input === '' || input === '.' || input === '/') return '';
  if (typeof input !== 'string' || input.length > 4096 || input.includes('\0')) {
    throw new ValidationError(`${label} must be a workspace-relative path`);
  }
  const unified = input.replace(/\\/g, '/');
  if (posix.isAbsolute(unified) || win32.isAbsolute(input) || /^[A-Za-z]:/.test(unified)) {
    throw new ValidationError(`${label} must be relative to the workspace`);
  }
  const norm = posix.normalize(unified).replace(/\/+$/, '');
  if (norm === '..' || norm.startsWith('../')) throw new ValidationError(`${label} must stay inside the workspace`);
  return norm === '.' ? '' : norm;
}

export function isProtectedRel(rel: string): boolean {
  const top = rel.split('/')[0]?.toLowerCase() ?? '';
  return PROTECTED_TOP.has(top);
}

function isInside(root: string, target: string): boolean {
  return target === root || target.startsWith(root.endsWith(sep) ? root : root + sep);
}

function toPosixRel(root: string, abs: string): string {
  return relative(root, abs).split(sep).join('/');
}

export class Workspace {
  private readonly getRoot: () => string;

  constructor(root: () => string) {
    this.getRoot = root;
  }

  get root(): string {
    return realpathSync(this.getRoot());
  }

  /** Resolves an existing path and proves its real location is inside the workspace. */
  resolveExisting(relInput: unknown, label = 'path'): { rel: string; abs: string; realRel: string } {
    const root = this.root;
    const rel = cleanRelPath(relInput, label);
    const abs = join(root, rel);
    let real: string;
    try {
      real = realpathSync(abs);
    } catch {
      throw new ApiError(404, `not found: ${rel || '.'}`);
    }
    if (!isInside(root, real)) throw new ApiError(403, `${rel} resolves outside the workspace`);
    return { rel, abs, realRel: toPosixRel(root, real) };
  }

  /** Resolves a path for creation or modification; the nearest existing ancestor must be inside. */
  resolveForWrite(relInput: unknown, label = 'path'): { rel: string; abs: string } {
    const root = this.root;
    const rel = cleanRelPath(relInput, label);
    if (rel === '') throw new ValidationError(`${label} must not be the workspace root`);
    if (isProtectedRel(rel)) throw new ApiError(403, `${rel} is read-only in the GUI (protected harness or git data)`);
    const abs = join(root, rel);
    let probe = abs;
    while (!existsSync(probe)) {
      const parent = dirname(probe);
      if (parent === probe) break;
      probe = parent;
    }
    const realProbe = realpathSync(probe);
    if (!isInside(root, realProbe)) throw new ApiError(403, `${rel} resolves outside the workspace`);
    if (probe === abs) {
      // The target exists. If it is a symlink, its destination must also be inside and unprotected.
      const realRel = toPosixRel(root, realProbe);
      if (isProtectedRel(realRel)) throw new ApiError(403, `${rel} points into protected data`);
    } else {
      const realRel = toPosixRel(root, realProbe);
      if (realRel !== '' && isProtectedRel(realRel)) throw new ApiError(403, `${rel} points into protected data`);
    }
    return { rel, abs };
  }

  list(relInput: unknown): { path: string; entries: DirEntry[]; truncated: boolean } {
    const { rel, abs } = this.resolveExisting(relInput);
    if (!statSync(abs).isDirectory()) throw new ValidationError(`${rel} is not a folder`);
    const root = this.root;
    const entries: DirEntry[] = [];
    let truncated = false;
    for (const d of readdirSync(abs, { withFileTypes: true })) {
      if (rel === '' && HIDDEN_IN_TREE.has(d.name)) continue;
      if (entries.length >= MAX_LIST_ENTRIES) {
        truncated = true;
        break;
      }
      const childRel = rel ? `${rel}/${d.name}` : d.name;
      let type: 'file' | 'dir' = d.isDirectory() ? 'dir' : 'file';
      let size = 0;
      const symlink = d.isSymbolicLink();
      try {
        const st = statSync(join(abs, d.name));
        type = st.isDirectory() ? 'dir' : 'file';
        size = st.size;
        if (symlink && !isInside(root, realpathSync(join(abs, d.name)))) continue; // hide escaping links
      } catch {
        if (symlink) continue; // dangling link
      }
      entries.push({ name: d.name, path: childRel, type, symlink, size, protected: isProtectedRel(childRel) });
    }
    entries.sort((a, b) => (a.type === b.type ? a.name.localeCompare(b.name) : a.type === 'dir' ? -1 : 1));
    return { path: rel, entries, truncated };
  }

  read(relInput: unknown): FileContent {
    const { rel, abs, realRel } = this.resolveExisting(relInput);
    const st = statSync(abs);
    if (st.isDirectory()) throw new ValidationError(`${rel} is a folder`);
    const base = {
      path: rel,
      size: st.size,
      mtimeMs: st.mtimeMs,
      readOnly: isProtectedRel(rel) || isProtectedRel(realRel),
    };
    if (st.size > MAX_READ_BYTES) {
      throw new ApiError(413, `${rel} is ${(st.size / 1048576).toFixed(1)} MB; the editor opens files up to 5 MB`);
    }
    const buf = readFileSync(abs);
    if (buf.subarray(0, 8000).includes(0)) return { ...base, binary: true };
    return { ...base, binary: false, content: buf.toString('utf8') };
  }

  write(relInput: unknown, content: unknown, expectedMtimeMs?: unknown): { path: string; mtimeMs: number; size: number } {
    if (typeof content !== 'string') throw new ValidationError('content must be a string');
    if (Buffer.byteLength(content) > MAX_WRITE_BYTES) throw new ApiError(413, 'file content exceeds 5 MB');
    const { rel, abs } = this.resolveForWrite(relInput);
    if (existsSync(abs)) {
      const st = statSync(abs);
      if (st.isDirectory()) throw new ValidationError(`${rel} is a folder`);
      if (typeof expectedMtimeMs === 'number' && Math.abs(st.mtimeMs - expectedMtimeMs) > 1) {
        throw new ApiError(409, `${rel} changed on disk since it was opened`);
      }
    } else if (!existsSync(dirname(abs))) {
      throw new ApiError(404, `folder does not exist for ${rel}`);
    }
    writeFileSync(abs, content, 'utf8');
    const after = statSync(abs);
    return { path: rel, mtimeMs: after.mtimeMs, size: after.size };
  }

  create(relInput: unknown, kind: unknown): { path: string; type: 'file' | 'dir' } {
    if (kind !== 'file' && kind !== 'dir') throw new ValidationError("kind must be 'file' or 'dir'");
    const { rel, abs } = this.resolveForWrite(relInput);
    if (existsSync(abs)) throw new ApiError(409, `${rel} already exists`);
    if (kind === 'dir') {
      mkdirSync(abs, { recursive: true });
    } else {
      mkdirSync(dirname(abs), { recursive: true });
      writeFileSync(abs, '', { flag: 'wx' });
    }
    return { path: rel, type: kind };
  }

  rename(fromInput: unknown, toInput: unknown): { from: string; to: string } {
    const from = this.resolveForWrite(fromInput, 'from');
    if (!existsSync(from.abs)) throw new ApiError(404, `not found: ${from.rel}`);
    const to = this.resolveForWrite(toInput, 'to');
    if (existsSync(to.abs)) throw new ApiError(409, `${to.rel} already exists`);
    if (to.rel.startsWith(`${from.rel}/`)) throw new ValidationError('cannot move a folder into itself');
    mkdirSync(dirname(to.abs), { recursive: true });
    renameSync(from.abs, to.abs);
    return { from: from.rel, to: to.rel };
  }

  remove(relInput: unknown, confirm: unknown): { path: string } {
    if (confirm !== true) throw new ValidationError('deleting requires explicit confirmation');
    const { rel, abs } = this.resolveForWrite(relInput);
    // lstat: deleting a symlink removes the link, never its target.
    const st = lstatSync(abs, { throwIfNoEntry: false });
    if (!st) throw new ApiError(404, `not found: ${rel}`);
    rmSync(abs, { recursive: st.isDirectory(), force: false });
    return { path: rel };
  }

  /** All files for quick open. Uses git (respects .gitignore) when available, else a bounded walk. */
  async files(): Promise<{ files: string[]; truncated: boolean; source: 'git' | 'walk' }> {
    const root = this.root;
    if (existsSync(join(root, '.git'))) {
      const out = await runGit(root, ['ls-files', '-z', '--cached', '--others', '--exclude-standard']).catch(() => undefined);
      if (out !== undefined) {
        const files = out.split('\0').filter((f) => f.length > 0 && !isProtectedRel(f));
        const unique = [...new Set(files)];
        return { files: unique.slice(0, MAX_INDEX_FILES), truncated: unique.length > MAX_INDEX_FILES, source: 'git' };
      }
    }
    const files: string[] = [];
    let truncated = false;
    const walk = (dirAbs: string, dirRel: string): void => {
      if (truncated) return;
      let entries;
      try {
        entries = readdirSync(dirAbs, { withFileTypes: true });
      } catch {
        return;
      }
      for (const d of entries) {
        if (d.isSymbolicLink()) continue;
        const rel = dirRel ? `${dirRel}/${d.name}` : d.name;
        if (d.isDirectory()) {
          if (!SKIP_WALK.has(d.name)) walk(join(dirAbs, d.name), rel);
        } else if (d.isFile()) {
          if (files.length >= MAX_INDEX_FILES) {
            truncated = true;
            return;
          }
          files.push(rel);
        }
      }
    };
    walk(root, '');
    return { files, truncated, source: 'walk' };
  }

  /** Literal text search (no regular expressions, so a query can never hang the server). */
  async search(
    query: unknown,
    options: { caseSensitive?: boolean; wholeWord?: boolean } = {},
  ): Promise<{ results: SearchFileResult[]; matchCount: number; truncated: boolean; filesSearched: number }> {
    if (typeof query !== 'string' || query.length === 0) throw new ValidationError('search query is required');
    if (query.length > 500) throw new ValidationError('search query must be at most 500 characters');
    const root = this.root;
    const { files } = await this.files();
    const needle = options.caseSensitive ? query : query.toLowerCase();
    const wordChar = /[A-Za-z0-9_]/;
    const results: SearchFileResult[] = [];
    let matchCount = 0;
    let truncated = false;
    let filesSearched = 0;

    for (const rel of files) {
      if (truncated) break;
      const abs = join(root, rel);
      let size: number;
      try {
        const st = await stat(abs);
        if (!st.isFile()) continue;
        size = st.size;
      } catch {
        continue;
      }
      if (size > MAX_SEARCH_FILE_BYTES) continue;
      let buf: Buffer;
      try {
        buf = await readFile(abs);
      } catch {
        continue;
      }
      if (buf.subarray(0, 8000).includes(0)) continue;
      filesSearched++;
      const lines = buf.toString('utf8').split('\n');
      const matches: SearchMatch[] = [];
      lines.forEach((line, i) => {
        if (truncated) return;
        const hay = options.caseSensitive ? line : line.toLowerCase();
        let from = 0;
        for (;;) {
          const at = hay.indexOf(needle, from);
          if (at < 0) break;
          from = at + Math.max(needle.length, 1);
          if (options.wholeWord) {
            const before = at > 0 ? line[at - 1] ?? '' : '';
            const after = line[at + needle.length] ?? '';
            if (wordChar.test(before) || wordChar.test(after)) continue;
          }
          const start = Math.max(0, at - 60);
          matches.push({
            line: i + 1,
            column: at + 1,
            length: needle.length,
            preview: `${start > 0 ? '…' : ''}${line.slice(start, at + needle.length + 120).replace(/\r$/, '')}`,
          });
          matchCount++;
          if (matchCount >= MAX_SEARCH_RESULTS) {
            truncated = true;
            break;
          }
        }
      });
      if (matches.length) results.push({ path: rel, matches });
    }
    return { results, matchCount, truncated, filesSearched };
  }

  /** Reads a harness artifact. Absolute paths must lie inside the state dir or the workspace. */
  readArtifact(input: unknown, stateDir: string): FileContent {
    if (typeof input !== 'string' || input.length === 0 || input.length > 4096 || input.includes('\0')) {
      throw new ValidationError('artifact path is required');
    }
    const root = this.root;
    const abs = isAbsolute(input) ? input : join(root, input);
    let real: string;
    try {
      real = realpathSync(abs);
    } catch {
      throw new ApiError(404, `artifact not found: ${input}`);
    }
    const roots = [root];
    try {
      roots.push(realpathSync(stateDir));
    } catch {
      // No state dir yet.
    }
    if (!roots.some((r) => isInside(r, real))) throw new ApiError(403, 'artifact is outside the workspace and state directory');
    const st = statSync(real);
    if (!st.isFile()) throw new ValidationError('artifact is not a file');
    if (st.size > MAX_READ_BYTES) throw new ApiError(413, 'artifact is larger than 5 MB');
    const buf = readFileSync(real);
    const shown = isInside(root, real) ? toPosixRel(root, real) : input;
    if (buf.subarray(0, 8000).includes(0)) return { path: shown, size: st.size, mtimeMs: st.mtimeMs, binary: true, readOnly: true };
    return { path: shown, size: st.size, mtimeMs: st.mtimeMs, binary: false, readOnly: true, content: buf.toString('utf8') };
  }
}

/**
 * Runs git with an argv array. Background status calls must not take the
 * index lock (GIT_OPTIONAL_LOCKS=0) and must not run a repo-configured
 * fsmonitor program.
 */
export function runGit(cwd: string, args: string[], maxBuffer = 16 * 1024 * 1024): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(
      'git',
      ['-c', 'core.fsmonitor=false', '-c', 'core.quotepath=false', ...args],
      {
        cwd,
        maxBuffer,
        timeout: 15_000,
        windowsHide: true,
        env: { ...process.env, GIT_OPTIONAL_LOCKS: '0', GIT_TERMINAL_PROMPT: '0', LC_ALL: 'C' },
      },
      (err, stdout) => {
        if (err) reject(err);
        else resolve(stdout);
      },
    );
  });
}
