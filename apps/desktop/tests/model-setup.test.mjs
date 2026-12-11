import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import {createModelSetup} from '../src/model-setup.ts';

const definitions = JSON.parse(readFileSync(new URL('../../../crates/thalion-providers/src/desktop/presets.json', import.meta.url), 'utf8'));
const presets = definitions.map(({id, endpoint}) => ({id, custom_endpoint:endpoint === null}));
const report = {items:['tools','streaming','long_context','prompt_cache'].map(kind => ({kind, passed:false}))};
const modelList = ids => ids.map(id => ({id, context_window:null}));

function fixture(overrides = {}, saved = {kind:'missing'}) {
  const calls = [];
  let visible;
  const host = async (command, args = {}) => {
    calls.push({command, args});
    if (Object.hasOwn(overrides, command)) return overrides[command](args);
    switch (command) {
      case 'open_model_setup': return {session:1,presets,saved};
      case 'discover_model_choices': return {catalog:args.ticket.revision,models:modelList(['first','second']),partial:true};
      case 'search_model_choices': return modelList(['ninth']);
      case 'check_model_choice': return report;
      case 'save_model_choice': return {choice:{preset:'relay',address:'https://relay.invalid/',model:'manual'},previous_retired:true};
      case 'invalidate_model_work': case 'close_model_setup': return true;
      default: throw Error('unexpected fixture command');
    }
  };
  const setup = createModelSetup(host, view => { visible = view; });
  return {setup, calls, view:()=>visible};
}

test('verifying, searching locally, checking and publishing are separate explicit actions', async () => {
  const {setup,calls,view} = fixture();
  await setup.open();
  assert.equal(view().preset, 'relay');
  assert.equal(view().address, '');
  assert.deepEqual(calls.map(item => item.command), ['open_model_setup']);
  setup.address('https://relay.invalid/');
  assert.equal(await setup.discover('sk-test-editor'), true);
  assert.equal(view().model,'first');
  assert.equal(view().partial,true);
  assert.ok(!JSON.stringify(view()).includes('sk-test-editor'));
  await setup.search('ninth');
  assert.deepEqual(view().suggestions,['ninth']);
  assert.equal(view().model,'first');
  setup.pick('manual');
  await setup.check(false);
  assert.equal(view().stage,'review');
  assert.deepEqual(view().checks,[false,false,false,false]);
  assert.ok(!calls.some(item => item.command === 'save_model_choice'));
  await setup.save();
  assert.equal(view().stage,'saved');
  const saved = calls.find(item => item.command === 'save_model_choice');
  assert.deepEqual(Object.keys(saved.args).sort(),['proof','ticket']);
  assert.equal(calls.filter(item => JSON.stringify(item.args).includes('sk-test-editor')).length,1);
  setup.dispose();
});

test('a superseded connection and a late model check cannot unlock save', async () => {
  let answer, finish;
  const {setup,view,calls} = fixture({
    discover_model_choices: args => new Promise(resolve => {answer = () => resolve({catalog:args.ticket.revision,models:modelList(['stale']),partial:false});}),
    check_model_choice: () => new Promise(resolve => {finish = () => resolve(report);}),
  });
  await setup.open();
  setup.address('https://first.invalid/');
  const old = setup.discover('sk-test-old');
  setup.address('https://next.invalid/');
  answer();
  assert.equal(await old,false);
  assert.deepEqual(view().suggestions,[]);
  const next = setup.discover('sk-test-new');
  answer();
  await next;
  const checking = setup.check(false);
  setup.pick('my-new-choice');
  finish();
  await checking;
  assert.equal(view().stage,'models');
  assert.equal(view().model,'my-new-choice');
  assert.equal(view().checks,null);
  await setup.save();
  assert.ok(!calls.some(item => item.command === 'save_model_choice'));
});

test('restored keys are never sent by the UI, and failure detail is not displayed', async () => {
  const saved = {kind:'present',choice:{preset:'openai',address:null,model:'saved-model'}};
  const {setup,view,calls} = fixture({discover_model_choices:()=>Promise.reject({request:'invalid_key',detail:'private fixture detail'})},saved);
  await setup.open();
  assert.equal(view().preset,'openai');
  assert.equal(view().reuse,true);
  assert.equal(await setup.discover(''),false);
  assert.equal(calls.at(-1).args.apiKey,null);
  assert.equal(view().error,'errors.model.invalidKey');
  assert.ok(!JSON.stringify(view()).includes('fixture detail'));
  setup.service('relay');
  assert.equal(view().reuse,false);
  assert.equal(view().address,'');
});

test('an incomplete or malformed check is not a compatibility result', async () => {
  const {setup,view,calls} = fixture({check_model_choice:async()=>({items:[{kind:'tools',passed:true}]})});
  await setup.open();
  setup.service('gemini');
  await setup.discover('sk-test-ui');
  await setup.check(false);
  assert.equal(view().stage,'unavailable');
  assert.equal(view().error,'errors.model.host');
  assert.equal(view().checks,null);
  await setup.save();
  assert.ok(!calls.some(item => item.command === 'save_model_choice'));
});

test('a temporary storage failure retries the same proof; a competing save requires reopening', async () => {
  let attempts = 0;
  const {setup,view,calls} = fixture({save_model_choice:() => { throw ++attempts === 1 ? 'keyring' : 'changed'; }});
  await setup.open();
  setup.address('https://relay.invalid/');
  await setup.discover('sk-test-save');
  await setup.check(false);
  await setup.save();
  assert.equal(view().stage,'review');
  assert.equal(view().error,'errors.model.keyring');
  await setup.save();
  assert.equal(view().stage,'unavailable');
  assert.equal(view().error,'errors.model.changed');
  const saves = calls.filter(item => item.command === 'save_model_choice');
  assert.equal(saves[0].args.proof,saves[1].args.proof);
  assert.ok(saves[1].args.ticket.revision > saves[0].args.ticket.revision);
  await setup.save();
  assert.equal(attempts,2);
});

test('an unexpected confirmation destination is never shown as saved or submitted again', async () => {
  const {setup,view,calls} = fixture({save_model_choice:() => ({
    choice:{preset:'relay',address:'https://different.invalid/',model:'first'},previous_retired:true,
  })});
  await setup.open();
  setup.address('https://relay.invalid');
  await setup.discover('sk-test-scope');
  await setup.check(false);
  await setup.save();
  assert.equal(view().stage,'unavailable');
  assert.equal(view().error,'errors.model.host');
  assert.equal(view().address,'https://relay.invalid');
  await setup.save();
  assert.equal(calls.filter(call => call.command === 'save_model_choice').length,1);
});

const savedRelay = {kind:'present',choice:{preset:'relay',address:'https://relay.invalid/',model:'manual'}};

test('equivalent HTTPS relay roots may ask the native host for the saved key', async t => {
  for (const address of ['https://relay.invalid','https://relay.invalid:443/','https://ReLaY.invalid/']) {
    await t.test(address, async () => {
      const {setup,view,calls} = fixture({},savedRelay);
      await setup.open();
      setup.address(address);
      assert.equal(view().reuse,true);
      assert.equal(await setup.discover(''),true);
      const request = calls.filter(call => call.command === 'discover_model_choices');
      assert.equal(request.length,1);
      assert.equal(request[0].args.preset,'relay');
      assert.equal(request[0].args.address,address);
      assert.equal(request[0].args.apiKey,null);
      assert.equal(view().model,'manual');
      await setup.check(false);
      await setup.save();
      assert.equal(view().stage,'saved');
      assert.equal(view().address,savedRelay.choice.address);
      setup.dispose();
    });
  }
});

test('changing the target or service still requires a key before discovery', async () => {
  const {setup,view,calls} = fixture({},savedRelay);
  await setup.open();
  for (const address of ['https://other.invalid/','https://relay.invalid:8443/','https://relay.invalid/team/',
    'https://relay.invalid/v1','http://relay.invalid/','https://relay.invalid/?mode=demo','not a URL']) {
    setup.address(address);
    assert.equal(view().reuse,false,address);
    assert.equal(await setup.discover(''),false,address);
    assert.equal(view().error,'errors.model.missingKey',address);
  }
  setup.service('openai');
  assert.equal(await setup.discover(''),false);
  assert.equal(view().error,'errors.model.missingKey');
  assert.ok(!calls.some(call => call.command === 'discover_model_choices'));
  setup.dispose();
});

test('equivalent presentation never overrides the native binding or remembers a key', async () => {
  const {setup,view,calls} = fixture({discover_model_choices:() => Promise.reject('missing_key')},savedRelay);
  await setup.open();
  setup.address('https://relay.invalid:443/');
  assert.equal(await setup.discover(''),false);
  const request = calls.filter(call => call.command === 'discover_model_choices');
  assert.equal(request.length,1);
  assert.equal(request[0].args.apiKey,null);
  assert.equal(view().stage,'entry');
  assert.equal(view().error,'errors.model.missingKey');
  assert.ok(!calls.some(call => call.command === 'save_model_choice'));
  setup.dispose();
});
