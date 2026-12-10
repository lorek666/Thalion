import assert from 'node:assert/strict';
import test from 'node:test';
import { createDesktopLanguageRuntime } from '../src/host-language-runtime.ts';
import {canContinueLanguagePanel as canContinue, canRetryLanguagePanel as canRetry, createLanguagePanelPresenter as create, initialLanguagePanel as initial, languagePanelNotice as notice} from '../src/language-panel.ts';
const view=(persistence,source='explicit')=>({...initial,source,selected:'en',visible:'en',status:'ready',persistence});
test('an explicit save in flight keeps Continue locked',()=>{
  assert.equal(canContinue(view('saving')),false);
});
test('a failed explicit save remains in the language step',()=>{
  assert.equal(canContinue(view('failed')),false);
  assert.equal(notice(view('failed')),'errors.language.storage');
});
test('pending preference save announces why Continue is not available',()=>{
  assert.equal(notice(view('saving')),'onboarding.language.saving');
});
test('resolved detection remains usable and an actual successful save unlocks Continue',()=>{
  assert.equal(canContinue(initial),false);
  assert.equal(canContinue(view('idle','system')),true);
  assert.equal(canContinue(view('idle','fallback')),true);
  assert.equal(canContinue(view('idle','saved')),true);
  assert.equal(canContinue(view('saved')),true);
});

test('explicit idle and retrying do not bypass the save; retry is exposed only on write failure',()=>{
  assert.equal(canContinue(view('idle')),false);
  assert.equal(canRetry(view('failed')),true);
  assert.equal(canRetry(view('saving')),false);
  assert.equal(canRetry(view('failed','system')),false);
  assert.equal(canRetry(view('saved')),false);
});
test('a same-tick Continue handler sees the newly pending state, even before React repaints',()=>{
  const presenter=create(async()=>false,()=>{});
  presenter.apply({selected:'en',source:'system',persistence:'idle'});
  const rendered=presenter.state();
  assert.equal(canContinue(rendered),true);
  presenter.apply({selected:'en',source:'explicit',persistence:'saving'});
  assert.equal(canContinue(rendered),true);
  assert.equal(canContinue(presenter.state()),false);
  presenter.apply({selected:'en',source:'explicit',persistence:'failed'});
  assert.equal(canContinue(presenter.state()),false);
  assert.equal(canRetry(presenter.state()),true);
  presenter.apply({selected:'en',source:'explicit',persistence:'saved'});
  assert.equal(canContinue(presenter.state()),true);
});


test('a first choice before detection finishes is kept and still requires a successful save', async () => {
  const initialRead = Promise.withResolvers();
  const firstSave = Promise.withResolvers();
  let raw = JSON.stringify({version: 1, locale: 'en'});
  let reads = 0, saves = 0;
  const runtime = createDesktopLanguageRuntime({
    getSystemLocale: async () => null,
    settings: {
      async read() { return ++reads === 1 ? initialRead.promise : raw; },
      async compareAndSwap(previous, replacement) {
        assert.equal(previous, raw);
        if (++saves === 1) await firstSave.promise;
        raw = replacement;
        return true;
      },
    },
  });
  const panel = create(async () => true, () => {});
  const selection = runtime.mount(panel.apply);
  try {
    const first = selection.select('zh-CN');
    assert.equal(canContinue(panel.state()), false);
    initialRead.resolve(raw);
    await selection.ready;
    assert.equal(panel.state().selected, 'zh-CN');
    assert.equal(canContinue(panel.state()), false);
    firstSave.reject(new Error('synthetic write failure'));
    assert.equal(await first, false);
    assert.equal(canContinue(panel.state()), false);
    assert.equal(canRetry(panel.state()), true);
    assert.equal(await selection.select('zh-CN'), true);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(panel.state().visible, 'zh-CN');
    assert.equal(canContinue(panel.state()), true);
    assert.equal(saves, 2);
  } finally { panel.dispose(); runtime.dispose(); }
});

for (const timing of ['before', 'after']) {
  test(`a save rejected ${timing} remount stays blocked until explicit retry`, async () => {
    const started = Promise.withResolvers();
    const reply = Promise.withResolvers();
    let raw = JSON.stringify({version: 1, locale: 'en'});
    let attempts = 0;
    const runtime = createDesktopLanguageRuntime({
      getSystemLocale: async () => null,
      settings: {
        async read() { return raw; },
        async compareAndSwap(previous, replacement) {
          assert.equal(previous, raw);
          if (++attempts === 1) {
            started.resolve();
            await reply.promise;
          }
          raw = replacement;
          return true;
        },
      },
    });
    const panel = create(async () => true, () => {});
    try {
      const first = runtime.mount();
      await first.ready;
      const saving = first.select('zh-CN');
      await started.promise;
      if (timing === 'before') {
        reply.reject(new Error('synthetic save failure'));
        assert.equal(await saving, false);
      }
      const next = runtime.mount(panel.apply);
      await next.ready;
      if (timing === 'after') {
        assert.equal(canContinue(panel.state()), false);
        reply.reject(new Error('synthetic save failure'));
        assert.equal(await saving, false);
      }
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(canContinue(panel.state()), false);
      assert.equal(panel.state().selected, 'zh-CN');
      assert.equal(canRetry(panel.state()), true);
      assert.equal(attempts, 1);
      assert.equal(JSON.parse(raw).locale, 'en');
      assert.equal(await next.select(panel.state().selected), true);
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(canContinue(panel.state()), true);
      assert.equal(panel.state().visible, 'zh-CN');
      assert.equal(JSON.parse(raw).locale, 'zh-CN');
      assert.equal(attempts, 2);
    } finally { panel.dispose(); runtime.dispose(); }
  });
}

test('an older rejection cannot replace a newer choice made on the remounted page', async () => {
  const oldReply = Promise.withResolvers();
  const newReply = Promise.withResolvers();
  const newStarted = Promise.withResolvers();
  const runtime = createDesktopLanguageRuntime({
    getSystemLocale: async () => null,
    settings: {
      async read() { return null; },
      async compareAndSwap(_previous, replacement) {
        if (JSON.parse(replacement).locale === 'zh-CN') return oldReply.promise;
        newStarted.resolve();
        return newReply.promise;
      },
    },
  });
  const seen = [];
  try {
    const first = runtime.mount();
    await first.ready;
    const oldSave = first.select('zh-CN');
    const next = runtime.mount(state => seen.push(state));
    await next.ready;
    const newSave = next.select('en');
    seen.length = 0;
    oldReply.reject(new Error('late failure of old choice'));
    assert.equal(await oldSave, false);
    await newStarted.promise;
    assert.deepEqual(next.state(), {selected:'en', source:'explicit', persistence:'saving'});
    assert.equal(seen.length, 0);
    newReply.resolve(true);
    assert.equal(await newSave, true);
    assert.deepEqual(seen, [{selected:'en', source:'explicit', persistence:'saved'}]);
  } finally { runtime.dispose(); }
});
