import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const native = name => readFileSync(new URL(`../src-tauri/${name}`, import.meta.url), 'utf8');

test('only the local main webview can use the narrow model setup commands', () => {
  const {security} = JSON.parse(native('tauri.conf.json')).app;
  const model = security.capabilities.filter(capability => capability.identifier === 'main-model');
  assert.equal(model.length, 1);
  assert.deepEqual(model[0].webviews, ['main']);
  assert.equal(model[0].local, true);
  assert.equal(model[0].remote, undefined);
  assert.equal(model[0].windows, undefined);
  assert.deepEqual(model[0].permissions, ['model-setup']);
  assert.equal(security.csp['connect-src'], 'ipc://localhost');
  const allowed = native('permissions/model.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.ok(allowed);
  assert.deepEqual(JSON.parse(allowed[1]).sort(), [
    'check_model_choice', 'close_model_setup', 'discover_model_choices', 'invalidate_model_work',
    'open_model_setup', 'save_model_choice', 'search_model_choices',
  ]);
});
