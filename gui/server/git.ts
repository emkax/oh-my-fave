// Read-only git information for the Source Control view and diff editor.

import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { ApiError } from './http.ts';
import { cleanRelPath, runGit, type Workspace } from './workspace.ts';

export interface GitChange {
  path: string;
  /** Previous path for renames and copies. */
  from?: string;
  /** Two-letter porcelain code: index status then worktree status, e.g. "M.", ".M", "??". */
  code: string;
  staged: boolean;
  unstaged: boolean;
  kind: 'modified' | 'added' | 'deleted' | 'renamed' | 'copied' | 'untracked' | 'conflict' | 'typechange';
}

export interface GitStatus {
  repo: boolean;
  branch: string | null;
  head: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  changes: GitChange[];
  truncated: boolean;
}

const MAX_CHANGES = 5000;

function kindFor(code: string): GitChange['kind'] {
  if (code === '??') return 'untracked';
  if (code.includes('U') || code === 'AA' || code === 'DD') return 'conflict';
  if (code.includes('R')) return 'renamed';
  if (code.includes('C')) return 'copied';
  if (code.includes('T')) return 'typechange';
  if (code.includes('D')) return 'deleted';
  if (code.includes('A')) return 'added';
  return 'modified';
}

/** Parses `git status --porcelain=v2 --branch -z` output. */
export function parsePorcelainV2(out: string): Omit<GitStatus, 'repo'> {
  const status: Omit<GitStatus, 'repo'> = {
    branch: null,
    head: null,
    upstream: null,
    ahead: 0,
    behind: 0,
    changes: [],
    truncated: false,
  };
  const records = out.split('\0');
  for (let i = 0; i < records.length; i++) {
    const rec = records[i];
    if (!rec) continue;
    if (rec.startsWith('# ')) {
      const [, key, ...rest] = rec.split(' ');
      const value = rest.join(' ');
      if (key === 'branch.oid') status.head = value === '(initial)' ? null : value;
      else if (key === 'branch.head') status.branch = value === '(detached)' ? null : value;
      else if (key === 'branch.upstream') status.upstream = value;
      else if (key === 'branch.ab') {
        const m = /^\+(\d+) -(\d+)$/.exec(value);
        if (m) {
          status.ahead = Number(m[1]);
          status.behind = Number(m[2]);
        }
      }
      continue;
    }
    if (status.changes.length >= MAX_CHANGES) {
      status.truncated = true;
      break;
    }
    const type = rec[0];
    if (type === '?') {
      status.changes.push({ path: rec.slice(2), code: '??', staged: false, unstaged: true, kind: 'untracked' });
    } else if (type === '1') {
      // 1 XY sub mH mI mW hH hI path
      const parts = rec.split(' ');
      const code = parts[1] ?? '..';
      const path = parts.slice(8).join(' ');
      status.changes.push({ path, code, staged: code[0] !== '.', unstaged: code[1] !== '.', kind: kindFor(code) });
    } else if (type === '2') {
      // 2 XY sub mH mI mW hH hI Xscore path \0 origPath
      const parts = rec.split(' ');
      const code = parts[1] ?? '..';
      const path = parts.slice(9).join(' ');
      const from = records[++i] ?? '';
      status.changes.push({ path, from, code, staged: code[0] !== '.', unstaged: code[1] !== '.', kind: kindFor(code) });
    } else if (type === 'u') {
      // u XY sub m1 m2 m3 mW h1 h2 h3 path
      const parts = rec.split(' ');
      const code = parts[1] ?? 'UU';
      status.changes.push({ path: parts.slice(10).join(' '), code, staged: false, unstaged: true, kind: 'conflict' });
    }
  }
  return status;
}

export class GitReader {
  private readonly workspace: Workspace;

  constructor(workspace: Workspace) {
    this.workspace = workspace;
  }

  private isRepo(root: string): boolean {
    return existsSync(join(root, '.git'));
  }

  async status(): Promise<GitStatus> {
    const root = this.workspace.root;
    const empty: GitStatus = { repo: false, branch: null, head: null, upstream: null, ahead: 0, behind: 0, changes: [], truncated: false };
    if (!this.isRepo(root)) return empty;
    try {
      const out = await runGit(root, ['status', '--porcelain=v2', '--branch', '-z', '--untracked-files=all']);
      return { repo: true, ...parsePorcelainV2(out) };
    } catch {
      return empty;
    }
  }

  /** File content at HEAD, for the left side of the diff editor. Empty for new files. */
  async headContent(relInput: unknown): Promise<{ path: string; exists: boolean; content: string }> {
    const root = this.workspace.root;
    if (!this.isRepo(root)) throw new ApiError(400, 'workspace is not a git repository');
    // Validate the path shape without requiring it to exist in the worktree (deleted files).
    const rel = cleanRelPath(relInput);
    if (rel === '') throw new ApiError(400, 'path is required');
    try {
      const content = await runGit(root, ['show', `HEAD:${rel}`], 5 * 1024 * 1024);
      return { path: rel, exists: true, content };
    } catch {
      return { path: rel, exists: false, content: '' };
    }
  }
}
