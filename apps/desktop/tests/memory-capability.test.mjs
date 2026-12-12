import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const file = name => readFileSync(new URL('../src-tauri/' + name, import.meta.url), 'utf8');

test('memory management grants only two scoped commands to the local main webview', () => {
  const {capabilities} = JSON.parse(file('tauri.conf.json')).app.security;
  const grants = capabilities.filter(item => item.permissions.includes('manage-confirmed-memory'));
  assert.deepEqual(grants.map(({local, webviews, windows, remote, permissions}) =>
    ({local, webviews, windows, remote, permissions})),
  [{local: true, webviews: ['main'], windows: undefined, remote: undefined,
    permissions: ['manage-confirmed-memory']}]);
  const commands = file('permissions/memory.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.deepEqual(JSON.parse(commands[1]), ['read_confirmed_memories', 'change_confirmed_memory']);
});
