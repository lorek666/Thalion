import assert from 'node:assert/strict';
import test from 'node:test';
import { createDesktopLanguageRuntime } from '../src/host-language-runtime.ts';
import { nativeLanguageDependencies } from '../src/native-preferences.ts';
import { createLanguagePanelPresenter, languagePanelNotice } from '../src/language-panel.ts';

function nativeFixture(initial, system = null) {
  let record = initial;
  const calls = [];
  const dependencies = nativeLanguageDependencies(async (command, args) => {
    calls.push([command, args]);
    if (command === 'system_ui_language') return system;
    if (command === 'read_ui_language') return record;
    assert.equal(command, 'set_ui_language');
    assert.deepEqual(Object.keys(args).sort(), ['expected','replacement']);
    if ((record.kind === 'missing' ? null : record.locale) !== args.expected) return false;
    record = {kind:'present', locale:args.replacement};
    return true;
  });
  return { dependencies, calls, read: () => record };
}

test('a saved value takes priority without querying the system and edits send only typed languages', async () => {
  const host = nativeFixture({kind:'present',locale:'en'}, 'zh-CN');
  const runtime = createDesktopLanguageRuntime(host.dependencies);
  const view = runtime.mount();
  await view.ready;
  assert.deepEqual(view.state(), {source:'saved', selected:'en', persistence:'idle'});
  assert.deepEqual(host.calls, [['read_ui_language', undefined]]);
  assert.equal(await view.select('zh-CN'), true);
  assert.deepEqual(host.calls.at(-1), ['set_ui_language', {expected:'en', replacement:'zh-CN'}]);
  assert.deepEqual(host.read(), {kind:'present',locale:'zh-CN'});
  runtime.dispose();
});

test('a missing value consults only the native locale; no implicit preference is written', async () => {
  for (const [system, selected, source] of [['zh-CN','zh-CN','system'],['en','en','system'],[null,'en','fallback']]) {
    const host = nativeFixture({kind:'missing'}, system);
    const runtime = createDesktopLanguageRuntime(host.dependencies);
    const view = runtime.mount();
    await view.ready;
    assert.deepEqual(view.state(), {source, selected, persistence:'idle'});
    assert.deepEqual(host.calls, [['read_ui_language', undefined],['system_ui_language',undefined]]);
    assert.deepEqual(host.read(), {kind:'missing'});
    runtime.dispose();
  }
});

test('an unknown or malformed host reply is never converted to a missing record for writes', async () => {
  for (const record of [{kind:'unsupported'}, {kind:'future'}, {kind:'present',locale:'invalid'}, {kind:'missing',extra:true}]) {
    const host = nativeFixture(record);
    const runtime = createDesktopLanguageRuntime(host.dependencies);
    const panel = createLanguagePanelPresenter(async () => true, () => {});
    const view = runtime.mount(panel.apply);
    await view.ready;
    assert.equal(languagePanelNotice(panel.state()), 'errors.language.read');
    assert.equal(await view.select('zh-CN'), false);
    assert.equal(view.state().persistence, 'failed');
    assert.equal(host.calls.some(([name]) => name === 'set_ui_language'), false);
    assert.deepEqual(host.read(), record);
    panel.dispose();
    runtime.dispose();
  }
});

test('a concurrent first selection is preserved until the user explicitly tries again', async () => {
  let saved = null, swaps = 0;
  const dependencies = nativeLanguageDependencies(async (command, args) => {
    if (command === 'system_ui_language') return 'en';
    if (command === 'read_ui_language') return saved === null ? {kind:'missing'} : {kind:'present', locale:saved};
    assert.equal(command, 'set_ui_language');
    if (++swaps === 1) {
      assert.equal(args.expected, null);
      saved = 'zh-CN';
      return false;
    }
    assert.equal(args.expected, 'zh-CN');
    saved = args.replacement;
    return true;
  });
  const runtime = createDesktopLanguageRuntime(dependencies);
  const view = runtime.mount();
  await view.ready;
  assert.equal(await view.select('en'), false);
  assert.equal(view.state().persistence, 'failed');
  assert.equal(swaps, 1);
  assert.equal(saved, 'zh-CN');
  assert.equal(await view.select('en'), true);
  assert.equal(saved, 'en');
  runtime.dispose();
});

test('a matching concurrent save is accepted without writing twice', async () => {
  let saved = false, writes = 0;
  const runtime = createDesktopLanguageRuntime(nativeLanguageDependencies(async command => {
    if (command === 'system_ui_language') return 'en';
    if (command === 'read_ui_language') return saved ? {kind:'present',locale:'zh-CN'} : {kind:'missing'};
    assert.equal(command, 'set_ui_language');
    saved = true;
    writes++;
    return false;
  }));
  const view = runtime.mount();
  await view.ready;
  assert.equal(await view.select('zh-CN'), true);
  assert.equal(view.state().persistence, 'saved');
  assert.equal(writes, 1);
  runtime.dispose();
});
