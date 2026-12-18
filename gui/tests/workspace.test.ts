import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { ApiError } from '../server/http.ts';
import { ValidationError } from '../server/validate.ts';
import { cleanRelPath, isProtectedRel, Workspace } from '../server/workspace.ts';
import { tempDir } from './helpers.ts';

const ws = tempDir('fs-ws');
const outside = tempDir('fs-outside');
after(() => {
  ws.cleanup();
  outside.cleanup();
});

writeFileSync(join(outside.path, 'secret.txt'), 'outside secret');
mkdirSync(join(ws.path, 'src'));
writeFileSync(join(ws.path, 'src', 'main.ts'), 'export const answer = 42;\nconst Answer = 1;\n');
writeFileSync(join(ws.path, 'README.md'), '# Demo\nanswer here\n');
mkdirSync(join(ws.path, '.harness-state'));
writeFileSync(join(ws.path, '.harness-state', 'harness.db'), 'db');
mkdirSync(join(ws.path, '.git'));
const dirLinkType = process.platform === 'win32' ? 'junction' : 'dir';
symlinkSync(outside.path, join(ws.path, 'escape-dir'), dirLinkType);
symlinkSync(join(ws.path, '.harness-state'), join(ws.path, 'state-link'), dirLinkType);
let hasFileSymlinks = false;
try {
  symlinkSync(join(outside.path, 'secret.txt'), join(ws.path, 'escape-file'), 'file');
  symlinkSync(join(ws.path, 'src', 'main.ts'), join(ws.path, 'inside-link.ts'), 'file');
  hasFileSymlinks = true;
} catch (err) {
  if (process.platform !== 'win32' || (err as NodeJS.ErrnoException)?.code !== 'EPERM') {
    throw err;
  }
}
writeFileSync(join(ws.path, 'image.bin'), Buffer.from([0x89, 0x50, 0x00, 0x01]));

const w = new Workspace(() => ws.path);

test('cleanRelPath normalizes and rejects absolute or escaping paths', () => {
  assert.equal(cleanRelPath(''), '');
  assert.equal(cleanRelPath('./src//main.ts'), 'src/main.ts');
  assert.equal(cleanRelPath('src\\main.ts'), 'src/main.ts');
  assert.equal(cleanRelPath('src/../README.md'), 'README.md');
  for (const bad of ['/etc/passwd', '../x', 'src/../../x', 'C:\\Windows', 'C:/x', 'a\0b']) {
    assert.throws(() => cleanRelPath(bad), ValidationError, bad);
  }
  assert.equal(isProtectedRel('.git/config'), true);
  assert.equal(isProtectedRel('.Harness-State/x'), true);
  assert.equal(isProtectedRel('src/.git'), false);
});

test('list hides .git, hides escaping symlinks and marks protected folders', () => {
  const names = w.list('').entries.map((e) => e.name);
  assert.ok(!names.includes('.git'));
  assert.ok(!names.includes('escape-dir'));
  if (hasFileSymlinks) {
    assert.ok(!names.includes('escape-file'));
    assert.ok(names.includes('inside-link.ts'));
  }
  assert.equal(w.list('').entries.find((e) => e.name === '.harness-state')?.protected, true);
  assert.equal(w.list('').entries[0]?.type, 'dir', 'folders sort first');
});

test('reads refuse symlinks that resolve outside the workspace', () => {
  assert.throws(() => w.read('escape-dir/secret.txt'), (e: unknown) => e instanceof ApiError && e.status === 403);
  if (hasFileSymlinks) {
    assert.throws(() => w.read('escape-file'), (e: unknown) => e instanceof ApiError && e.status === 403);
    assert.equal(w.read('inside-link.ts').content?.startsWith('export const answer'), true);
  }
  assert.throws(() => w.read('missing.txt'), (e: unknown) => e instanceof ApiError && e.status === 404);
});

test('protected data is readable but read-only', () => {
  const f = w.read('.harness-state/harness.db');
  assert.equal(f.readOnly, true);
  assert.equal(w.read('state-link/harness.db').readOnly, true);
  for (const p of ['.harness-state/harness.db', '.git/config', '.harness/x', 'state-link/harness.db', 'state-link/new.txt']) {
    assert.throws(() => w.write(p, 'x'), (e: unknown) => e instanceof ApiError && e.status === 403, p);
  }
  assert.throws(() => w.create('.git/hooks/pre-commit', 'file'), (e: unknown) => e instanceof ApiError && e.status === 403);
  assert.throws(() => w.remove('.harness-state', true), (e: unknown) => e instanceof ApiError && e.status === 403);
});

test('writes cannot follow symlinks out of the workspace', () => {
  if (hasFileSymlinks) {
    assert.throws(() => w.write('escape-file', 'pwned'), (e: unknown) => e instanceof ApiError && e.status === 403);
  }
  assert.throws(() => w.write('escape-dir/new.txt', 'pwned'), (e: unknown) => e instanceof ApiError && e.status === 403);
  assert.equal(readFileSync(join(outside.path, 'secret.txt'), 'utf8'), 'outside secret');
  assert.equal(existsSync(join(outside.path, 'new.txt')), false);
});

test('binary detection and size limits', () => {
  assert.equal(w.read('image.bin').binary, true);
  assert.equal(w.read('image.bin').content, undefined);
  writeFileSync(join(ws.path, 'big.txt'), Buffer.alloc(5 * 1024 * 1024 + 1, 0x61));
  assert.throws(() => w.read('big.txt'), (e: unknown) => e instanceof ApiError && e.status === 413);
  assert.throws(() => w.write('big2.txt', 'a'.repeat(5 * 1024 * 1024 + 1)), (e: unknown) => e instanceof ApiError && e.status === 413);
});

test('write detects files changed on disk since they were opened', () => {
  const opened = w.read('README.md');
  const saved = w.write('README.md', '# Demo v2\n', opened.mtimeMs);
  assert.equal(readFileSync(join(ws.path, 'README.md'), 'utf8'), '# Demo v2\n');
  utimesSync(join(ws.path, 'README.md'), new Date(), new Date(Date.now() + 60_000));
  assert.throws(() => w.write('README.md', 'stale', saved.mtimeMs), (e: unknown) => e instanceof ApiError && e.status === 409);
  assert.throws(() => w.write('nofolder/x.txt', 'x'), (e: unknown) => e instanceof ApiError && e.status === 404);
});

test('create, rename and delete with confirmation', () => {
  w.create('notes/todo.md', 'file');
  assert.ok(existsSync(join(ws.path, 'notes', 'todo.md')));
  assert.throws(() => w.create('notes/todo.md', 'file'), (e: unknown) => e instanceof ApiError && e.status === 409);
  w.create('notes/sub', 'dir');
  w.rename('notes/todo.md', 'notes/done.md');
  assert.ok(existsSync(join(ws.path, 'notes', 'done.md')));
  assert.throws(() => w.rename('notes', 'notes/sub/inner'), ValidationError);
  assert.throws(() => w.remove('notes', false), ValidationError);
  w.remove('notes', true);
  assert.equal(existsSync(join(ws.path, 'notes')), false);
  // Deleting a link removes only the link.
  if (hasFileSymlinks) {
    w.remove('inside-link.ts', true);
    assert.ok(existsSync(join(ws.path, 'src', 'main.ts')));
  }
});

test('file index skips protected and generated folders', async () => {
  mkdirSync(join(ws.path, 'node_modules', 'pkg'), { recursive: true });
  writeFileSync(join(ws.path, 'node_modules', 'pkg', 'index.js'), 'x');
  const { files, source } = await w.files();
  assert.equal(source, 'walk', '.git here is a plain folder, so git ls-files fails and the walk is used');
  assert.ok(files.includes('src/main.ts'));
  assert.ok(!files.some((f) => f.startsWith('node_modules/') || f.startsWith('.harness-state/')));
});

test('search is literal, supports case and whole-word options', async () => {
  const plain = await w.search('answer');
  const paths = plain.results.map((r) => r.path).sort();
  assert.deepEqual(paths, ['src/main.ts']);
  assert.equal((await w.search('answer', { caseSensitive: false })).matchCount, 2);
  assert.equal((await w.search('Answer', { caseSensitive: true })).matchCount, 1);
  assert.equal((await w.search('answ', { wholeWord: true })).matchCount, 0);
  assert.equal((await w.search('(a+)+$')).matchCount, 0, 'regex syntax is matched literally');
  await assert.rejects(() => w.search(''), ValidationError);
});

test('artifacts may come from the state dir or the workspace only', () => {
  const art = join(ws.path, '.harness-state', 'PROJECT-CONTEXT.md');
  writeFileSync(art, '# ctx');
  assert.equal(w.readArtifact(art, join(ws.path, '.harness-state')).content, '# ctx');
  assert.equal(w.readArtifact('.harness-state/PROJECT-CONTEXT.md', join(ws.path, '.harness-state')).readOnly, true);
  assert.throws(
    () => w.readArtifact(join(outside.path, 'secret.txt'), join(ws.path, '.harness-state')),
    (e: unknown) => e instanceof ApiError && e.status === 403,
  );
  assert.throws(() => w.readArtifact('/etc/passwd', join(ws.path, '.harness-state')), (e: unknown) => e instanceof ApiError);
});
