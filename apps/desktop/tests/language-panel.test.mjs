import assert from 'node:assert/strict';
import test from 'node:test';
import {canContinueLanguagePanel as canContinue, createLanguagePanelPresenter as create, initialLanguagePanel as initial, languagePanelNotice as notice} from '../src/language-panel.ts';
const tick=()=>new Promise(resolve=>setImmediate(resolve));
const hold=()=>{let resolve;const promise=new Promise(r=>{resolve=r;});return {promise,resolve};};
const pick=(selected,source='explicit',persistence='idle')=>({selected,source,persistence});
function fixture(load){
  const history=[];
  const presenter=create(load,s=>history.push(s));
  return {presenter,history,read:()=>history.at(-1)??initial};
}
test('known source, not provisional baseline English, unlocks continue',()=>{
  const f=fixture(async()=>assert.fail('English should not load another catalog'));
  assert.equal(f.read().visible,'en');
  assert.equal(canContinue(f.read()),false);
  f.presenter.apply(pick('en','system'));
  assert.equal(canContinue(f.read()),true);
  assert.equal(notice(f.read()),null);
});
test('Chinese load stays in complete English; latest persistence status wins on success',async()=>{
  const gate=hold(),f=fixture(()=>gate.promise);
  f.presenter.apply(pick('zh-CN','explicit','saving'));
  assert.equal(f.read().visible,'en');
  assert.equal(f.read().selected,'zh-CN');
  assert.equal(notice(f.read()),'onboarding.language.loading');
  assert.equal(canContinue(f.read()),false);
  f.presenter.apply(pick('zh-CN','explicit','saved'));
  gate.resolve(true);await tick();
  assert.deepEqual(f.read(),{selected:'zh-CN',visible:'zh-CN',status:'ready',source:'explicit',persistence:'saved'});
  assert.equal(canContinue(f.read()),true);assert.equal(notice(f.read()),null);
});
test('old late Chinese bytes do not settle over an explicit English choice',async()=>{
  const gate=hold(),f=fixture(()=>gate.promise);
  f.presenter.apply(pick('zh-CN','saved'));
  await tick();
  f.presenter.apply(pick('en','explicit','saved'));
  const count=f.history.length;
  gate.resolve(true);await tick();
  assert.equal(f.history.length,count);
  assert.equal(f.read().visible,'en');assert.equal(f.read().persistence,'saved');
});
test('failed or rejected optional catalog shows complete English and an actionable status',async()=>{
  for(const loader of [async()=>false,async()=>{throw Error('synthetic unavailable catalog');}]){
    const f=fixture(loader);
    f.presenter.apply(pick('zh-CN','explicit','saved'));await tick();
    assert.equal(f.read().visible,'en');
    assert.equal(f.read().selected,'zh-CN');
    assert.equal(notice(f.read()),'onboarding.language.fallback');
    assert.equal(canContinue(f.read()),true);
  }
});
test('write failure alert takes priority and disposed routes cannot publish late',async()=>{
  const gate=hold(),f=fixture(()=>gate.promise);
  f.presenter.apply(pick('zh-CN','explicit','failed'));
  assert.equal(notice(f.read()),'errors.language.storage');
  const count=f.history.length;
  f.presenter.dispose();
  gate.resolve(true);await tick();
  f.presenter.apply(pick('en'));
  assert.equal(f.history.length,count);
});
