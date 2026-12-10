import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

function config(name) {
  return JSON.parse(readFileSync(new URL(`../src-tauri/${name}`, import.meta.url), 'utf8'));
}

test('native language access is confined to the local main webview and the platform IPC origin', () => {
  const {security} = config('tauri.conf.json').app;
  const language = security.capabilities.find(capability => capability.identifier === 'main-language');
  assert.equal(language.local, true);
  assert.equal(language.remote, undefined);
  assert.equal(language.windows, undefined);
  assert.deepEqual(language.webviews, ['main']);
  assert.deepEqual(language.permissions, ['language-preference']);
  assert.equal(security.csp['connect-src'], 'ipc://localhost');
  assert.deepEqual(config('tauri.windows.conf.json').app.security, {csp:{'connect-src':'http://ipc.localhost'}});
});
