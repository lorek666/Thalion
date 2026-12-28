import assert from 'node:assert/strict';
import test from 'node:test';
import en from '../src/i18n/locales/en.json' with {type:'json'};
import zh from '../src/i18n/locales/zh-CN.json' with {type:'json'};
import { buildLocaleDisplay,isCompleteCatalog,sameInterpolations } from '../src/locale-display.ts';
import { createDesktopLanguageRuntime } from '../src/host-language-runtime.ts';
function createSessionSlot() {
  let raw = null;
  return {
    async read() { return raw; },
    async compareAndSwap(expected, next) {
      if (raw !== expected) return false;
      raw = next;
      return true;
    },
  };
}
test('both desktop catalogs have matching complete sets',()=>{
  assert.equal(isCompleteCatalog(en),true);
  assert.equal(isCompleteCatalog(zh),true);
  const modelKeys = Object.keys(en).filter(key => /^(onboarding\.(model|preset|feature|fallback)|errors\.model)\./u.test(key));
  const folderKeys = Object.keys(en).filter(key => /^(onboarding|errors)\.folder\./u.test(key));
  const chatKeys = Object.keys(en).filter(key => /^(onboarding|errors)\.chat\./u.test(key));
  const usageKeys = Object.keys(en).filter(key => /^(settings|errors)\.usage\./u.test(key));
  const diagnosticsKeys = Object.keys(en).filter(key => key.startsWith('settings.diagnostics.'));
  const memoryKeys = Object.keys(en).filter(key => /^(settings|errors)\.memory\./u.test(key));
  const mcpKeys = Object.keys(en).filter(key => /^(settings|errors)\.mcp\./u.test(key));
  const jobsKeys = Object.keys(en).filter(key => /^(settings|errors)\.jobs\./u.test(key));
  const scheduleKeys = Object.keys(en).filter(key => /^(settings|errors)\.schedules\./u.test(key));
  assert.equal(Object.keys(en).length - modelKeys.length - folderKeys.length - chatKeys.length - usageKeys.length - memoryKeys.length - mcpKeys.length - jobsKeys.length - scheduleKeys.length - diagnosticsKeys.length,19);
  assert.equal(diagnosticsKeys.length,14);
  assert.equal(memoryKeys.length,40);
  assert.match(en['settings.memory.archivePrevious'],/archive/i);
  assert.match(zh['settings.memory.archivePrevious'],/归档/u);
  assert.match(en['settings.memory.replace'],/Replace/u);
  assert.match(zh['settings.memory.replace'],/替换/u);
  assert.equal(usageKeys.length,23);
  assert.equal(jobsKeys.length,31);
  assert.equal(scheduleKeys.length,33);
  assert.equal(chatKeys.length,61);
  assert.match(en['onboarding.chat.projectTruncated'],/truncated at 4 KiB/u);
  assert.match(zh['onboarding.chat.projectTruncated'],/4 KiB.*截断/u);
  assert.equal(folderKeys.length,12);
  assert.equal(modelKeys.length,57);
});
test('task receipts interpolate localized counts without inventing missing usage', async () => {
  const display = buildLocaleDisplay(async () => zh);
  await display.ready;
  await display.loadChinese();
  assert.equal(display.text('en','onboarding.chat.step',{step:2}),'Model step 2');
  assert.equal(display.text('zh-CN','onboarding.chat.restored',{amount:5}),'本次已恢复的文件数：5。');
});
test('English exists before Chinese is loaded; Chinese uses the complete catalog',async()=>{let calls=0;const l=buildLocaleDisplay(async()=>{calls++;return zh;});await l.ready;assert.equal(calls,0);assert.equal(l.text('en','onboarding.language.title'),'Choose your language');assert.equal(await l.loadChinese(),true);assert.equal(l.text('zh-CN','onboarding.language.title'),'选择界面语言');assert.equal(l.text('zh-CN','onboarding.language.sessionOnly'),zh['onboarding.language.sessionOnly']);assert.equal(calls,1);});
test('partial Chinese bundles cannot replace English and can be retried',async()=>{let calls=0;const l=buildLocaleDisplay(async()=>++calls===1?{...zh,'common.app.name':''}:zh);await l.ready;assert.equal(await l.loadChinese(),false);assert.equal(l.text('en','common.app.name'),'Thalion');assert.equal(l.text('zh-CN','onboarding.language.title'),'Choose your language');assert.equal(await l.loadChinese(),true);assert.equal(l.text('zh-CN','onboarding.language.title'),'选择界面语言');});
test('explicit language carries across in-app remount, not to a fresh session',async()=>{const settings=createSessionSlot(),owner=createDesktopLanguageRuntime({settings,getSystemLocale:async()=>null});const view=owner.mount();await view.ready;assert.equal(await view.select('zh-CN'),true);view.dispose();const next=owner.mount();await next.ready;assert.equal(next.state().selected,'zh-CN');assert.equal(next.state().source,'saved');owner.dispose();assert.equal(await createSessionSlot().read(),null);});

test('ordinary bootstrap uses the native bridge and never consults browser preferences',async()=>{
  let reads=0;
  const old=Object.getOwnPropertyDescriptor(globalThis,'navigator');
  const previousWindow=Object.getOwnPropertyDescriptor(globalThis,'window');
  let saved=null;
  const calls=[];
  Object.defineProperty(globalThis,'window',{configurable:true,value:{__TAURI_INTERNALS__:{
    async invoke(command,args) {
      calls.push(command);
      if(command==='system_ui_language') return null;
      if(command==='read_ui_language') return saved===null ? {kind:'missing'} : {kind:'present',locale:saved};
      assert.equal(command,'set_ui_language');
      assert.equal(args.expected,saved);
      saved=args.replacement;
      return true;
    },
  }}});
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
      assert.deepEqual(calls,['read_ui_language','system_ui_language']);
      assert.equal(reads,0);
      assert.equal(await view.select('zh-CN'),true);
      view.dispose();
      const next=desktopRuntime.mount();
      try {
        await next.ready;
        assert.equal(next.state().selected,'zh-CN');
        assert.equal(next.state().source,'saved');
        assert.equal(saved,'zh-CN');
        assert.equal(calls.filter(name=>name==='system_ui_language').length,1);
        assert.equal(reads,0);
      } finally { next.dispose(); }
    } finally { view.dispose(); }
  } finally {
    if(old) Object.defineProperty(globalThis,'navigator',old);
    else Reflect.deleteProperty(globalThis,'navigator');
    if(previousWindow) Object.defineProperty(globalThis,'window',previousWindow);
    else Reflect.deleteProperty(globalThis,'window');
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
