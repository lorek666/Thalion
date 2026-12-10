import assert from 'node:assert/strict';
import test from 'node:test';
import en from '../src/i18n/locales/en.json' with {type:'json'};
import zh from '../src/i18n/locales/zh-CN.json' with {type:'json'};
import { buildLocaleDisplay,isCompleteCatalog,sameInterpolations } from '../src/locale-display.ts';
import { createDesktopLanguageRuntime } from '../src/host-language-runtime.ts';
import { createSessionSlot } from '../src/desktop-runtime.ts';
test('both desktop catalogs have matching complete sets',()=>{assert.equal(isCompleteCatalog(en),true);assert.equal(isCompleteCatalog(zh),true);assert.equal(Object.keys(en).length,16);});
test('English exists before Chinese is loaded; Chinese uses the complete catalog',async()=>{let calls=0;const l=buildLocaleDisplay(async()=>{calls++;return zh;});await l.ready;assert.equal(calls,0);assert.equal(l.text('en','onboarding.language.title'),'Choose your language');assert.equal(await l.loadChinese(),true);assert.equal(l.text('zh-CN','onboarding.language.title'),'选择界面语言');assert.equal(l.text('zh-CN','onboarding.language.sessionOnly'),zh['onboarding.language.sessionOnly']);assert.equal(calls,1);});
test('partial Chinese bundles cannot replace English and can be retried',async()=>{let calls=0;const l=buildLocaleDisplay(async()=>++calls===1?{...zh,'common.app.name':''}:zh);await l.ready;assert.equal(await l.loadChinese(),false);assert.equal(l.text('en','common.app.name'),'Thalion');assert.equal(l.text('zh-CN','onboarding.language.title'),'Choose your language');assert.equal(await l.loadChinese(),true);assert.equal(l.text('zh-CN','onboarding.language.title'),'选择界面语言');});
test('explicit language carries across in-app remount, not to a fresh session',async()=>{const settings=createSessionSlot(),owner=createDesktopLanguageRuntime({settings,getSystemLocale:async()=>null});const view=owner.mount();await view.ready;assert.equal(await view.select('zh-CN'),true);view.dispose();const next=owner.mount();await next.ready;assert.equal(next.state().selected,'zh-CN');assert.equal(next.state().source,'saved');owner.dispose();assert.equal(await createSessionSlot().read(),null);});

test('ordinary bootstrap falls back to English without reading browser or system preferences',async()=>{
  let reads=0;
  const old=Object.getOwnPropertyDescriptor(globalThis,'navigator');
  Object.defineProperty(globalThis,'navigator',{
    configurable:true,value:{get language(){reads++;return 'zh-CN';}},
  });
  try {
    const {desktopRuntime}=await import('../src/desktop-runtime.ts');
    const view=desktopRuntime.mount();
    try {
      await view.ready;
      assert.equal(view.state().selected,'en');
      assert.equal(view.state().source,'fallback');
      assert.equal(reads,0);
      assert.equal(await view.select('zh-CN'),true);
      view.dispose();
      const next=desktopRuntime.mount();
      try {
        await next.ready;
        assert.equal(next.state().selected,'zh-CN');
        assert.equal(next.state().source,'saved');
        assert.equal(reads,0);
      } finally { next.dispose(); }
    } finally { view.dispose(); }
  } finally {
    if(old) Object.defineProperty(globalThis,'navigator',old);
    else Reflect.deleteProperty(globalThis,'navigator');
  }
});

test('a damaged lazy catalog never exposes an extra interpolation token', async () => {
  const key = 'onboarding.language.title';
  for (const extra of ['{{profile.name}}', '{{count, number}}', '{{- label}}', '{{name', 'name}}']) {
    let attempts = 0;
    const invalid = {...zh, [key]: `${zh[key]} ${extra}`};
    const display = buildLocaleDisplay(async () => ++attempts === 1 ? invalid : zh);
    await display.ready;
    assert.equal(await display.loadChinese(), false, extra);
    assert.equal(display.text('zh-CN', key), en[key], extra);
    assert.equal(await display.loadChinese(), true, extra);
    assert.equal(display.text('zh-CN', key), zh[key], extra);
  }
});

test('translations can reorder complete expressions but not drop, duplicate, or change them', () => {
  const source = '{{profile.name}}: {{count, number}} / {{profile.name}}';
  assert.equal(sameInterpolations(source, '{{count, number}} – {{ profile.name }} {{profile.name}}'), true);
  for (const wrong of [
    '{{profile.name}} {{count, number}}',
    '{{profile.name}} {{profile.name}} {{count, number}} {{count, number}}',
    '{{- profile.name}} {{profile.name}} {{count, number}}',
    '{{profile.name}} {{profile.name}} {{count}}',
  ]) assert.equal(sameInterpolations(source, wrong), false, wrong);
  for (const invalid of ['{{}}', '{{ a {{b}} }}', '{{unfinished', 'unopened}}']) {
    assert.equal(sameInterpolations(invalid, invalid), false, invalid);
  }
});
