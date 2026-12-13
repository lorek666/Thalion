import assert from 'node:assert/strict';
import test from 'node:test';
import {createFolderPicker} from '../src/folder-picker.ts';

test('the page sends only its confirmed session and preserves the last choice on cancel or error', async () => {
  let view;
  const calls = [];
  const replies = [{kind:'selected',id:1,display_path:'/fixture/资料',tools_available:false}, {kind:'cancelled'}, 'restricted'];
  const picker = createFolderPicker(4, async (command, args) => {
    calls.push([command,args]);
    const reply = replies.shift();
    if (typeof reply === 'string') throw reply;
    return reply;
  }, next => { view=next; });
  await picker.choose();
  assert.deepEqual(view.folder,{id:1,displayPath:'/fixture/资料',toolsAvailable:false,diagnosticsAvailable:false});
  await picker.choose();
  assert.equal(view.message,'onboarding.folder.cancelled');
  await picker.choose();
  assert.equal(view.folder.id,1);
  assert.equal(view.error,'errors.folder.restricted');
  assert.deepEqual(calls,Array.from({length:3},() => ['choose_work_folder',{session:4}]));
});

test('only an explicit native availability flag enables the diagnostics control', async () => {
  for (const flag of [false, null, 1, 'true', true]) {
    let view;
    const picker = createFolderPicker(1,async () => ({
      kind:'selected',id:1,display_path:'/fixture',tools_available:false,diagnostics_available:flag,
    }), next => { view=next; });
    await picker.choose();
    assert.equal(view.folder.diagnosticsAvailable,flag === true);
  }
});

test('only a host-acknowledged release clears the selected folder, not the model', async () => {
  const calls = [];
  let acknowledged = false, view;
  const picker = createFolderPicker(9,async (command,args) => {
    calls.push([command,args]);
    return command === 'choose_work_folder'
      ? {kind:'selected',id:7,display_path:'/fixture',tools_available:true} : acknowledged;
  }, next => { view = next; });
  await picker.choose();
  assert.equal(view.folder.toolsAvailable,true);
  assert.equal(await picker.release(),false);
  assert.equal(view.folder.id,7);
  acknowledged = true;
  assert.equal(await picker.release(),true);
  assert.equal(view.folder,null);
  assert.deepEqual(calls.slice(1),Array(2).fill(['leave_work_folder',{session:9,folderId:7}]));
});

test('while a picker is open a second click does not open another, and Back discards its late reply', async () => {
  let resolve, updates = 0;
  const calls = [];
  const picker = createFolderPicker(6, (command, args) => {
    calls.push([command,args]);
    return command === 'leave_work_folder' ? Promise.resolve(true) : new Promise(done => {resolve=done;});
  }, () => { ++updates; });
  const started = picker.choose();
  await picker.choose();
  picker.leave();
  resolve({kind:'selected',id:3,display_path:'/old'});
  await started;
  assert.equal(updates,1);
  assert.deepEqual(calls,[['choose_work_folder',{session:6}],['leave_work_folder',{session:6}]]);
});
