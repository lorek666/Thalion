import assert from 'node:assert/strict';
import test from 'node:test';
import { createDesktopLanguageRuntime } from '../src/host-language-runtime.ts';
import { canContinueLanguagePanel, createLanguagePanelPresenter, languagePanelNotice } from '../src/language-panel.ts';

test('a failed write can be explicitly kept for this session without changing the saved language', async () => {
  let writes = 0;
  const dependencies = {
    getSystemLocale: async () => 'zh-CN',
    settings: {
      read: async () => JSON.stringify({version: 1, locale: 'en'}),
      async compareAndSwap() { writes++; throw new Error('fixture unavailable'); },
    },
  };
  const runtime = createDesktopLanguageRuntime(dependencies);
  const panel = createLanguagePanelPresenter(async () => true, () => {});
  const first = runtime.mount(panel.apply);
  await first.ready;
  assert.equal(first.state().source, 'saved');
  assert.equal(first.useForThisSession(), false);
  assert.equal(await first.select('zh-CN'), false);
  assert.equal(canContinueLanguagePanel(panel.state()), false);
  assert.equal(first.useForThisSession(), true);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(panel.state().persistence, 'session');
  assert.equal(languagePanelNotice(panel.state()), 'onboarding.language.sessionOnly');
  assert.equal(panel.state().visible, 'zh-CN');
  assert.equal(canContinueLanguagePanel(panel.state()), true);
  const remount = runtime.mount();
  await remount.ready;
  assert.deepEqual(remount.state(), {source:'explicit', selected:'zh-CN', persistence:'session'});
  assert.equal(first.useForThisSession(), false);
  panel.dispose();
  runtime.dispose();
  const fresh = createDesktopLanguageRuntime(dependencies);
  const reopened = fresh.mount();
  await reopened.ready;
  assert.deepEqual(reopened.state(), {source:'saved', selected:'en', persistence:'idle'});
  assert.equal(writes, 1);
  fresh.dispose();
});

test('the temporary choice action cannot race a save in flight', async () => {
  const write = Promise.withResolvers();
  const runtime = createDesktopLanguageRuntime({
    getSystemLocale: async () => null,
    settings: {read: async () => null, compareAndSwap: () => write.promise},
  });
  const selection = runtime.mount();
  await selection.ready;
  const save = selection.select('zh-CN');
  assert.equal(selection.useForThisSession(), false);
  write.resolve(true);
  assert.equal(await save, true);
  assert.equal(selection.useForThisSession(), false);
  assert.equal(selection.state().persistence, 'saved');
  runtime.dispose();
});
