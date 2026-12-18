import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  bool,
  digest,
  freeText,
  objectBody,
  operationName,
  optionalRole,
  revision,
  role,
  slugId,
  ticketId,
  ValidationError,
  workflowCommand,
  workflowName,
} from '../server/validate.ts';

test('slugId accepts harness-core slugs and rejects traversal, flags and bad characters', () => {
  assert.equal(slugId('plan-demo_1', 'plan'), 'plan-demo_1');
  assert.equal(slugId('a'.repeat(64), 'plan'), 'a'.repeat(64));
  for (const bad of ['', 'a'.repeat(65), '../x', 'a/b', 'a\\b', 'a b', '-rf', '--confirm-operator', 'a\0b', 'é', 'a.b']) {
    assert.throws(() => slugId(bad, 'plan'), ValidationError, `expected rejection for ${JSON.stringify(bad)}`);
  }
  assert.throws(() => slugId(42, 'plan'), ValidationError);
});

test('ticketId follows the TKT-ddd format', () => {
  assert.equal(ticketId('TKT-001'), 'TKT-001');
  assert.equal(ticketId('TKT-12345'), 'TKT-12345');
  for (const bad of ['TKT-01', 'tkt-001', 'TKT-00a', 'TKT-001;ls', '']) assert.throws(() => ticketId(bad));
});

test('digest requires 64 lowercase hex characters and never rewrites the value', () => {
  const d = 'a'.repeat(64);
  assert.equal(digest(d), d);
  assert.throws(() => digest('A'.repeat(64)), /lowercase/);
  assert.throws(() => digest('a'.repeat(63)));
  assert.throws(() => digest(`${'a'.repeat(63)}g`));
});

test('revision defaults to 1 and enforces integer bounds', () => {
  assert.equal(revision(undefined), 1);
  assert.equal(revision(3), 3);
  assert.equal(revision('7'), 7);
  for (const bad of [0, -1, 1.5, 'x', 2_000_000]) assert.throws(() => revision(bad));
});

test('roles are limited to the eight built-in harness roles', () => {
  assert.equal(role('god-mode'), 'god-mode');
  assert.equal(role('devops'), 'devops');
  assert.equal(optionalRole(''), undefined);
  assert.throws(() => role('admin'));
  assert.throws(() => role('GodMode'));
});

test('workflow commands are normalized with and without slash', () => {
  assert.equal(workflowCommand('onboard'), '/onboard');
  assert.equal(workflowCommand('/review-loop'), '/review-loop');
  assert.equal(workflowName('/plan'), 'plan');
  for (const bad of ['//x', '/x y', '/../x', '-x', '/X', '']) assert.throws(() => workflowCommand(bad));
});

test('freeText rejects control characters but keeps newlines and leading dashes as data', () => {
  assert.equal(freeText('--evil brief\nsecond line', 'brief'), '--evil brief\nsecond line');
  assert.throws(() => freeText('bell\u0007', 'brief'), /control/);
  assert.throws(() => freeText('   ', 'brief'), /required/);
  assert.equal(freeText(undefined, 'brief', { allowEmpty: true }), '');
  assert.throws(() => freeText('x'.repeat(11), 'brief', { maxLen: 10 }));
});

test('operation names, booleans and object bodies', () => {
  assert.equal(operationName('github_sync'), 'github_sync');
  assert.throws(() => operationName('-x'));
  assert.equal(bool(undefined, 'x', true), true);
  assert.throws(() => bool('true', 'x'));
  assert.deepEqual(objectBody(undefined), {});
  assert.throws(() => objectBody([1]));
  assert.throws(() => objectBody('x'));
});
