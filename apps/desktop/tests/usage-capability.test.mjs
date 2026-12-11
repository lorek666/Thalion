import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const file = name => readFileSync(new URL('../src-tauri/' + name,import.meta.url),'utf8');

test('the local dashboard has one read-only command, not general database, file or network access', () => {
  const {capabilities} = JSON.parse(file('tauri.conf.json')).app.security;
  const grants = capabilities.filter(item => item.permissions.includes('usage-dashboard'));
  assert.deepEqual(grants.map(({local,webviews,windows,remote}) => ({local,webviews,windows,remote})),
    [{local:true,webviews:['main'],windows:undefined,remote:undefined}]);
  assert.deepEqual(grants[0].permissions,['usage-dashboard']);
  const commands = file('permissions/usage.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.deepEqual(JSON.parse(commands[1]),['read_usage_dashboard']);
});
