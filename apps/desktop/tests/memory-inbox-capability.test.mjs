import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const file = name => readFileSync(new URL('../src-tauri/' + name, import.meta.url), 'utf8');

test('inbox management grants exactly two commands only to the local main webview', () => {
  const {capabilities} = JSON.parse(file('tauri.conf.json')).app.security;
  const grants = capabilities.filter(item => item.permissions.includes('manage-memory-inbox'));
  assert.deepEqual(grants, [{
    identifier: 'main-memory-inbox',
    description: 'Manage memory candidates in the local main webview',
    local: true,
    webviews: ['main'],
    permissions: ['manage-memory-inbox'],
  }]);
  const permission = file('permissions/memory-inbox.toml');
  assert.deepEqual(JSON.parse(permission.match(/commands\.allow\s*=\s*(\[[^\]]*\])/s)[1]),
    ['read_memory_inbox', 'change_memory_inbox']);
  assert.match(permission, /identifier\s*=\s*"manage-memory-inbox"/u);
  assert.doesNotMatch(permission, /commands\.deny|default|\*/u);
  const host = file('src/lib.rs');
  for (const command of ['read_memory_inbox', 'change_memory_inbox']) {
    assert.match(host, new RegExp(`model_commands::chat::${command}`, 'u'));
  }
});
