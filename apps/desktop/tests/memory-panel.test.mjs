import assert from 'node:assert/strict';
import test from 'node:test';
import {createMemoryPanel, parseMemories} from '../src/memory-controller.ts';

const row = {id: '01ARZ3NDEKTSV4RRFFQ69G5FAV', scope: 'workspace', content: 'Use short headings.'};

function fixture() {
  const calls = [], views = [];
  const panel = createMemoryPanel({session: 13, folderId: 8}, (command, args) =>
    new Promise((resolve, reject) => calls.push({command, args, resolve, reject})), view => views.push(view));
  return {panel, calls, views, last: () => views.at(-1)};
}

test('native memory records require a valid ID, scope, bounded content and distinct identities', () => {
  assert.deepEqual(parseMemories([row]), [row]);
  for (const invalid of [[row, row], [{...row, scope: '/other'}], [{...row, id: 'other'}],
    [{...row, content: '字'.repeat(501)}], [{...row, content: ' '}], null]) {
    assert.throws(() => parseMemories(invalid));
  }
});

test('memory records use the selected folder and serialize writes, then read the committed list', async () => {
  const {panel, calls, last} = fixture();
  const load = panel.load();
  assert.equal(calls[0].command, 'read_confirmed_memories');
  assert.deepEqual(calls[0].args, {session: 13, folderId: 8});
  assert.equal(await panel.change({action: 'delete', id: row.id}), false);
  calls[0].resolve([]);
  await load;

  const change = {action: 'add', scope: row.scope, content: row.content};
  const write = panel.change(change);
  assert.equal(calls[1].command, 'change_confirmed_memory');
  assert.deepEqual(calls[1].args, {session: 13, folderId: 8, change});
  assert.equal(await panel.change(change), false);
  calls[1].resolve(null);
  await Promise.resolve();
  assert.equal(calls[2].command, 'read_confirmed_memories');
  calls[2].resolve([row]);
  assert.equal(await write, true);
  assert.deepEqual(last().rows, [row]);
  assert.equal(last().updated, true);
});

test('a stale replacement keeps the current view, never retries and cannot fall back to an edit', async () => {
  const {panel, calls, last} = fixture();
  const load = panel.load();
  calls[0].resolve([row]);
  await load;
  const change = {action: 'replace', id: row.id, expected: row.content, content: 'Use complete headings.'};
  const write = panel.change(change);
  assert.deepEqual(calls[1].args, {session: 13, folderId: 8, change});
  calls[1].reject('missing');
  assert.equal(await write, false);
  assert.equal(last().error, 'errors.memory.missing');
  assert.deepEqual(last().rows, [row]);
  assert.equal(last().updated, false);
  assert.equal(calls.length, 2);
});

test('errors are localized, and a failed list refresh never repeats a committed change', async () => {
  const {panel, calls, last} = fixture();
  const change = {action: 'edit', id: row.id, content: 'Updated note'};
  const rejected = panel.change(change);
  calls[0].reject('sensitive');
  assert.equal(await rejected, false);
  assert.equal(last().error, 'errors.memory.sensitive');
  const accepted = panel.change(change);
  calls[1].resolve(null);
  await Promise.resolve();
  calls[2].reject(new Error('private database details'));
  assert.equal(await accepted, true);
  assert.equal(last().updated, true);
  assert.equal(last().error, 'errors.memory.unavailable');
  assert.equal(last().rows, null);
});

test('closing the panel drops a late write receipt and prevents further calls', async () => {
  const {panel, calls, views} = fixture();
  const change = {action: 'delete', id: row.id};
  const write = panel.change(change);
  panel.dispose();
  const count = views.length;
  calls[0].resolve(null);
  assert.equal(await write, false);
  await panel.load();
  assert.equal(await panel.change(change), false);
  assert.equal(calls.length, 1);
  assert.equal(views.length, count);
});
