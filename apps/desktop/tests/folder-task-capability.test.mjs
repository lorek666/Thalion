import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

const native = name => readFileSync(new URL('../src-tauri/' + name, import.meta.url), 'utf8');

test('only the local main view may send, stop, review or undo a bound folder task', () => {
  const {capabilities} = JSON.parse(native('tauri.conf.json')).app.security;
  const grants = capabilities.filter(item => item.permissions.includes('folder-conversation'));
  assert.deepEqual(grants.map(({local,webviews,remote,windows}) => ({local,webviews,remote,windows})),
    [{local:true,webviews:['main'],remote:undefined,windows:undefined}]);
  assert.ok(!capabilities.flatMap(item => item.permissions).some(name => /^(?:dialog|fs|shell|http):/u.test(name)));
  const commands = native('permissions/conversation.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.deepEqual(JSON.parse(commands[1]).sort(), ['answer_move_review','send_folder_message','stop_folder_task','undo_folder_task']);
});
