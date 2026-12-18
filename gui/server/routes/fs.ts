// File system and git routes used by the Editor view.

import type { App } from '../app.ts';
import type { GitReader } from '../git.ts';
import { ok, type Router } from '../http.ts';
import { bool, objectBody } from '../validate.ts';
import { MAX_WRITE_BYTES, type Workspace } from '../workspace.ts';

export function registerFsRoutes(router: Router, app: App, workspace: Workspace, git: GitReader): void {
  const changed = (path: string): void => app.events.publish({ type: 'fs.changed', path });

  router.get('/api/fs/list', (req) => ok(workspace.list(req.query.get('path') ?? '')));

  router.get('/api/fs/read', (req) => ok(workspace.read(req.query.get('path'))));

  router.put(
    '/api/fs/write',
    (req) => {
      const body = objectBody(req.body);
      const result = workspace.write(body.path, body.content, body.expectedMtimeMs);
      changed(result.path);
      return ok(result);
    },
    // JSON escaping can roughly double the size of the raw content.
    { maxBodyBytes: MAX_WRITE_BYTES * 2 + 4096 },
  );

  router.post('/api/fs/create', (req) => {
    const body = objectBody(req.body);
    const result = workspace.create(body.path, body.kind);
    changed(result.path);
    return ok(result);
  });

  router.post('/api/fs/rename', (req) => {
    const body = objectBody(req.body);
    const result = workspace.rename(body.from, body.to);
    changed(result.to);
    return ok(result);
  });

  router.post('/api/fs/delete', (req) => {
    const body = objectBody(req.body);
    const result = workspace.remove(body.path, body.confirm);
    changed(result.path);
    return ok(result);
  });

  router.get('/api/fs/files', async () => ok(await workspace.files()));

  router.post('/api/fs/search', async (req) => {
    const body = objectBody(req.body);
    return ok(
      await workspace.search(body.query, {
        caseSensitive: bool(body.caseSensitive, 'caseSensitive'),
        wholeWord: bool(body.wholeWord, 'wholeWord'),
      }),
    );
  });

  router.get('/api/git/status', async () => ok(await git.status()));

  router.get('/api/git/head', async (req) => ok(await git.headContent(req.query.get('path'))));
}
