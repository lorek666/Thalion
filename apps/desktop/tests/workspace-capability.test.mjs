import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const native = name => readFileSync(new URL(`../src-tauri/${name}`, import.meta.url), 'utf8');

test('the folder page receives a native picker, not a filesystem or generic dialog permission', () => {
  const {capabilities} = JSON.parse(native('tauri.conf.json')).app.security;
  const grants = capabilities.filter(item => item.permissions.includes('choose-workspace'));
  assert.deepEqual(grants.map(({local,webviews,remote,windows}) => ({local,webviews,remote,windows})),
    [{local:true,webviews:['main'],remote:undefined,windows:undefined}]);
  assert.ok(!capabilities.flatMap(item => item.permissions).some(name => /^(?:dialog|fs):/u.test(name)));
  const allowed = native('permissions/workspace.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.deepEqual(JSON.parse(allowed[1]).sort(), ['choose_work_folder','leave_work_folder']);
});
