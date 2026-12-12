import assert from 'node:assert/strict';
import test from 'node:test';
import {createConversation} from '../src/conversation.ts';

const move = {from:'笔记.txt',to:'TXT/笔记.txt'};
const key = {task:'t1',call:'move',digest:'a'.repeat(64),ticket:'once'};
const meter = {step:1,usage:{input:12,output:0},estimated_input:19};
const receipt = (changes = {}) => ({task:'t1',answers:['final'],meter:[meter],steps:1,
  telemetry_saved:true,moves:[],outcome:'completed',detail:null,can_undo:false,
  moves_not_approved:false,needs_inspection:false,project_truncated:false,...changes});

function setup(reply = () => true) {
  let settle, channel, view;
  const calls = [];
  const chat = createConversation({session:3,folderId:5,locale:'zh-CN'},async (command,args) => {
    calls.push([command,args]);
    if (command === 'send_folder_message') return new Promise(resolve => {settle = resolve;});
    return reply(command,args);
  }, receive => {channel = receive; return 'channel-handle';}, next => {view=next;});
  return {chat,calls,get view() {return view;},emit:notice => channel(notice),finish:value => settle(value)};
}

test('local memory receipts never put the saved or rejected text into model turns', async () => {
  const fixture = setup();
  const rejected = fixture.chat.send('记住 password: synthetic-example');
  fixture.finish({memory:'rejected',reason:'sensitive'});
  assert.equal(await rejected,false);
  assert.equal(fixture.view.error,'errors.memory.sensitive');
  assert.equal(fixture.view.pending,null);
  assert.deepEqual(fixture.view.turns,[]);
  const saved = fixture.chat.send('记住：报表采用蓝色');
  fixture.finish({memory:'saved'});
  assert.equal(await saved,true);
  assert.equal(fixture.view.notice,'settings.memory.savedHere');
  assert.deepEqual(fixture.view.turns,[]);
  const next = fixture.chat.send('普通消息');
  assert.equal(fixture.view.notice,null);
  fixture.finish(receipt());
  await next;
  assert.equal(fixture.view.turns.length,1);
});

test('clarification and a late memory reply cannot create a turn or update a closed folder', async () => {
  const fixture = setup();
  const mixed = fixture.chat.send('记住蓝色，然后整理文件');
  fixture.finish({memory:'clarify'});
  assert.equal(await mixed,false);
  assert.equal(fixture.view.error,'errors.memory.separate');
  assert.deepEqual(fixture.view.turns,[]);
  const pending = fixture.chat.send('记住蓝色');
  fixture.chat.dispose();
  const closed = fixture.view;
  fixture.finish({memory:'saved'});
  assert.equal(await pending,false);
  assert.equal(fixture.view,closed);
  assert.equal(fixture.view.notice,null);
});

test('one explicit send binds the folder, keeps raw input and prefers the terminal answers and meter', async () => {
  const fixture = setup();
  assert.equal(fixture.calls.length,0);
  const running = fixture.chat.send('  请整理  ');
  await fixture.chat.send('second');
  assert.deepEqual(fixture.calls,[['send_folder_message',{session:3,folderId:5,locale:'zh-CN',message:'  请整理  ',notices:'channel-handle'}]]);
  fixture.emit({kind:'started',task:'t1'});
  fixture.emit({kind:'text',text:'streaming'});
  fixture.emit({kind:'usage',reading:meter});
  assert.equal(fixture.view.pending.text,'streaming');
  fixture.finish(receipt());
  await running;
  fixture.emit({kind:'text',text:'late'});
  assert.equal(fixture.view.pending,null);
  assert.deepEqual(fixture.view.turns[0].reply.answers,['final']);
  assert.deepEqual(fixture.view.turns[0].reply.meter,[meter]);
  await fixture.chat.undo('t1');
  assert.equal(fixture.calls.length,1);
});

test('a stop before the task number is known is issued once when the host starts', async () => {
  const fixture = setup(), running = fixture.chat.send('stop');
  await fixture.chat.stop();
  fixture.emit({kind:'started',task:'t1'});
  fixture.emit({kind:'review',preview:{key,moves:[move]}});
  await fixture.chat.stop();
  assert.deepEqual(fixture.calls.slice(1),[['stop_folder_task',{session:3,folderId:5,task:'t1'}]]);
  assert.equal(fixture.view.pending.review,null);
  fixture.finish(receipt({outcome:'cancelled',answers:[]}));
  await running;
  assert.equal(fixture.view.turns[0].reply.outcome,'cancelled');
});

test('only the currently displayed exact ticket can be answered, never twice', async () => {
  const fixture = setup(), running = fixture.chat.send('organize');
  fixture.emit({kind:'started',task:'t1'});
  fixture.emit({kind:'review',preview:{key:{...key,task:'old'},moves:[move]}});
  assert.equal(fixture.view.pending.review,null);
  fixture.emit({kind:'review',preview:{key,moves:[move]}});
  assert.deepEqual(fixture.view.pending.review.moves,[move]);
  await fixture.chat.answer({...key,ticket:'old'},true);
  await Promise.all([fixture.chat.answer(key,false),fixture.chat.answer(key,true)]);
  assert.deepEqual(fixture.calls.slice(1),[['answer_move_review',{session:3,folderId:5,key,approve:false}]]);
  fixture.finish(receipt({moves_not_approved:true}));
  await running;
  assert.equal(fixture.view.turns[0].reply.can_undo,false);
});

test('undo uses only a verified task; conflicts stay visible and a clean undo cannot be repeated', async () => {
  let undo = {files_restored:1,conflicts:['笔记.txt',null]};
  const fixture = setup(() => undo), running = fixture.chat.send('organize');
  fixture.finish(receipt({moves:[move],can_undo:true}));
  await running;
  await fixture.chat.undo('other');
  await fixture.chat.undo('t1');
  assert.deepEqual(fixture.view.turns[0].undo,undo);
  undo = {files_restored:1,conflicts:[]};
  await fixture.chat.undo('t1');
  await fixture.chat.undo('t1');
  assert.deepEqual(fixture.calls.slice(1),Array(2).fill(['undo_folder_task',{session:3,folderId:5,task:'t1'}]));
});

test('wrong-task receipts cannot expose undo and disposed conversations discard late responses', async () => {
  const fixture = setup(), first = fixture.chat.send('first');
  fixture.emit({kind:'started',task:'t1'});
  fixture.finish(receipt({task:'someone-else',can_undo:true,moves:[move]}));
  await first;
  assert.equal(fixture.view.turns[0].reply,null);
  await fixture.chat.undo('someone-else');
  const second = fixture.chat.send('second');
  fixture.emit({kind:'started',task:'t2'});
  fixture.chat.dispose();
  const last = fixture.view;
  fixture.finish(receipt({task:'t2'}));
  await second;
  fixture.emit({kind:'text',text:'stale'});
  assert.equal(fixture.view,last);
  assert.equal(fixture.calls.some(([cmd]) => cmd === 'undo_folder_task'),false);
});

test('unreadable move previews stop rather than offering a blind approval', async () => {
  const fixture = setup(), running = fixture.chat.send('preview');
  fixture.emit({kind:'started',task:'t1'});
  fixture.emit({kind:'review',preview:{key,moves:[{from:'a.txt'}]}});
  assert.equal(fixture.view.pending.review,null);
  assert.equal(fixture.view.error,'errors.chat.review');
  assert.deepEqual(fixture.calls.slice(1),[['stop_folder_task',{session:3,folderId:5,task:'t1'}]]);
  fixture.finish(receipt({outcome:'cancelled'}));
  await running;
});

test('missing native evidence is not presented as a successful move or a zero-token reading', async () => {
  for (const invalid of [receipt({can_undo:'true'}),receipt({meter:[{...meter,usage:{input:-1}}]})]) {
    const fixture = setup(), running = fixture.chat.send('receipt');
    fixture.finish(invalid);
    await running;
    assert.equal(fixture.view.turns[0].reply,null);
    await fixture.chat.undo('t1');
    assert.equal(fixture.calls.length,1);
  }
  const fixture = setup(), running = fixture.chat.send('usage');
  fixture.finish(receipt({meter:[{step:1,usage:{},estimated_input:45}]}));
  await running;
  assert.deepEqual(fixture.view.turns[0].reply.meter[0].usage,{});
});

test('a large provider counter preserves exact digits without hiding verified file undo', async () => {
  const fixture = setup(), running = fixture.chat.send('move');
  fixture.finish(receipt({moves:[move],can_undo:true,meter:[
    {step:2,usage:{total:'9007199254740993'},estimated_input:128},
  ]}));
  await running;
  const turn = fixture.view.turns[0];
  assert.equal(turn.reply?.can_undo,true);
  assert.equal(turn.reply.meter[0].usage.total,'9007199254740993');
});
