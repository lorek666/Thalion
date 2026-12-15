import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import {createMemoryPanel, parseMemoryInbox} from '../src/memory-controller.ts';
import en from '../src/i18n/locales/en.json' with {type: 'json'};
import zh from '../src/i18n/locales/zh-CN.json' with {type: 'json'};

const row = {id: '01ARZ3NDEKTSV4RRFFQ69G5FAV', scope: 'workspace', content: 'Use short headings.'};
const inbox = {autoExtractEnabled: true, candidates: [row]};
const selection = {session: 13, folderId: 8};
function fixture() {
  const calls = [], views = [];
  const panel = createMemoryPanel(selection, (command, args) =>
    new Promise((resolve, reject) => calls.push({command, args, resolve, reject})), view => views.push(view), true);
  return {panel, calls, views, last: () => views.at(-1)};
}
async function load(f) {
  const read = f.panel.load();
  assert.equal(f.calls[0].command, 'read_confirmed_memories');
  f.calls[0].resolve([]);
  await Promise.resolve();
  assert.deepEqual(f.calls.map(call => call.command), ['read_confirmed_memories', 'read_memory_inbox']);
  f.calls[1].resolve(inbox);
  await read;
}

test('inbox projection strictly validates flag, identities, scopes, text bounds and fields', () => {
  assert.deepEqual(parseMemoryInbox(inbox), inbox);
  for (const invalid of [null, [], {}, {...inbox, autoExtractEnabled: 1}, {...inbox, path: '/private'},
    {...inbox, candidates: [row, row]}, {...inbox, candidates: Array(1001).fill(row)},
    ...[{...row, id: 'missing'}, {...row, scope: 'workspace:/private'}, {...row, content: ''},
      {...row, content: ' '}, {...row, content: '字'.repeat(501)}, {...row, content: 'a' + ' '.repeat(500)},
      {...row, path: '/private'}].map(value => ({...inbox, candidates: [value]}))]) {
    assert.throws(() => parseMemoryInbox(invalid));
  }
});

test('inbox confirmation uses CAS and refreshes both confirmed and candidate lists serially', async () => {
  const f = fixture();
  await load(f);
  assert.equal(f.last().autoExtractEnabled, true);
  assert.deepEqual(f.last().candidates, [row]);
  const change = {action: 'confirm', id: row.id, expected: row.content, edited: null};
  const write = f.panel.changeInbox(change);
  assert.equal(await f.panel.change({action: 'delete', id: row.id}), false);
  assert.equal(await f.panel.changeInbox(change), false);
  assert.equal(f.calls[2].command, 'change_memory_inbox');
  assert.deepEqual(f.calls[2].args, {...selection, change});
  f.calls[2].resolve(null);
  await Promise.resolve();
  assert.equal(f.calls[3].command, 'read_confirmed_memories');
  f.calls[3].resolve([row]);
  await Promise.resolve();
  assert.deepEqual(f.calls.slice(3).map(call => call.command), ['read_confirmed_memories', 'read_memory_inbox']);
  f.calls[4].resolve({...inbox, candidates: []});
  assert.equal(await write, true);
  assert.deepEqual(f.last().rows, [row]);
  assert.deepEqual(f.last().candidates, []);
});

test('edited confirmation and dismissal carry the displayed value without fallback or retry', async () => {
  for (const change of [
    {action: 'confirm', id: row.id, expected: row.content, edited: 'Use complete headings.'},
    {action: 'dismiss', id: row.id, expected: row.content},
  ]) {
    const f = fixture();
    await load(f);
    const write = f.panel.changeInbox(change);
    assert.deepEqual(f.calls[2].args.change, change);
    f.calls[2].reject('missing');
    assert.equal(await write, false);
    assert.equal(f.last().error, 'errors.memory.missing');
    assert.deepEqual(f.last().candidates, [row]);
    assert.equal(f.calls.length, 3);
  }
});

test('sensitive failures stay localized and a malformed receipt never triggers a refresh', async () => {
  for (const failure of ['sensitive', new Error('private storage details')]) {
    const f = fixture();
    await load(f);
    const write = f.panel.changeInbox({action: 'dismiss', id: row.id, expected: row.content});
    f.calls[2].reject(failure);
    assert.equal(await write, false);
    assert.equal(f.last().error, failure === 'sensitive' ? 'errors.memory.sensitive' : 'errors.memory.unavailable');
    assert.equal(f.calls.length, 3);
  }
  const f = fixture();
  const write = f.panel.changeInbox({action: 'set_auto_extract', enabled: false});
  f.calls[0].resolve({ok: true});
  assert.equal(await write, false);
  assert.equal(f.last().error, 'errors.memory.unavailable');
  assert.equal(f.calls.length, 1);
});

test('the extraction toggle refreshes actual host state and keeps existing candidates', async () => {
  const f = fixture();
  await load(f);
  for (const enabled of [false, true]) {
    const offset = f.calls.length;
    const write = f.panel.changeInbox({action: 'set_auto_extract', enabled});
    assert.deepEqual(f.calls[offset].args.change, {action: 'set_auto_extract', enabled});
    f.calls[offset].resolve(null);
    await Promise.resolve();
    f.calls[offset + 1].resolve([]);
    await Promise.resolve();
    f.calls[offset + 2].resolve({autoExtractEnabled: enabled, candidates: [row]});
    assert.equal(await write, true);
    assert.equal(f.last().autoExtractEnabled, enabled);
    assert.deepEqual(f.last().candidates, [row]);
  }
});

test('closing the dialog suppresses late inbox receipts and never refreshes a disposed panel', async () => {
  const f = fixture();
  await load(f);
  const write = f.panel.changeInbox({action: 'dismiss', id: row.id, expected: row.content});
  f.panel.dispose();
  const count = f.views.length;
  f.calls[2].resolve(null);
  assert.equal(await write, false);
  await f.panel.load();
  assert.equal(await f.panel.changeInbox({action: 'set_auto_extract', enabled: true}), false);
  assert.equal(f.calls.length, 3);
  assert.equal(f.views.length, count);
});

test('closing during the first list read cannot start an inbox read for a stale document', async () => {
  const f = fixture();
  const read = f.panel.load();
  f.panel.dispose();
  const count = f.views.length;
  f.calls[0].resolve([]);
  await Promise.resolve();
  assert.equal(f.calls.length, 1);
  await read;
  assert.equal(f.views.length, count);
});

test('inbox copy is bilingual, explains consent and current scope, and uses separate DOM selectors', () => {
  const keys = Object.keys(en).filter(key => key.startsWith('settings.memory.inbox.'));
  assert.ok(keys.length >= 7);
  assert.deepEqual(keys.sort(), Object.keys(zh).filter(key => key.startsWith('settings.memory.inbox.')).sort());
  for (const key of keys) {
    assert.equal(typeof en[key], 'string'); assert.ok(en[key].trim());
    assert.equal(typeof zh[key], 'string'); assert.ok(zh[key].trim());
  }
  assert.match(en['settings.memory.inbox.intro'], /not sent to the model until confirmed/i);
  assert.match(zh['settings.memory.inbox.intro'], /确认前不会发送给模型/u);
  assert.match(en['settings.memory.inbox.toggleHint'], /existing candidates.*kept/i);
  assert.match(zh['settings.memory.inbox.toggleHint'], /已有候选.*保留/u);
  assert.match(en['settings.memory.inbox.scopeHint'], /not yet.*connected|follow.up/i);
  const panel = readFileSync(new URL('../src/memory-panel.tsx', import.meta.url), 'utf8');
  for (const selector of ['memory-auto-extract', 'memory-inbox-list', 'memory-inbox-row',
    'data-inbox-confirm', 'data-inbox-edit', 'data-inbox-dismiss']) assert.ok(panel.includes(selector));
  assert.match(panel, /edited: null/u);
  assert.match(panel, /expected: row\.content/u);
});
