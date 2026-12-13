import assert from 'node:assert/strict';
import test from 'node:test';
import {runInNewContext} from 'node:vm';
import {readFileSync} from 'node:fs';
import {createDiagnosticsExport} from '../src/diagnostics-export.ts';

test('only a deliberate export uses native IPC, with no destination or credentials in its arguments', async () => {
  const calls = [], updates = [];
  let resolve;
  const page = createDiagnosticsExport((...args) => {
    calls.push(args);
    return new Promise(done => { resolve = done; });
  }, view => updates.push(view));

  assert.deepEqual(calls, []);
  const result = page.save();
  await page.save();
  assert.deepEqual(calls, [['export_diagnostics']]);
  assert.deepEqual(updates, [{pending: true, notice: 'settings.diagnostics.waiting'}]);
  resolve({kind: 'cancelled'});
  await result;
  assert.deepEqual(updates.at(-1), {pending: false, notice: 'settings.diagnostics.cancelled'});
});

for (const [locale, hint, waiting, unsupported] of [
  ['en', /^If a Save dialog opens, .*directly in the current work folder/u,
    'Processing your export request…', 'This version doesn’t support diagnostic exports on this platform. No ZIP was saved.'],
  ['zh-CN', /^如果出现系统保存窗口，.*直接保存到.*当前工作文件夹/u,
    '正在处理导出请求…', '此版本不支持在当前平台导出诊断。未保存 ZIP。'],
]) {
  test(`an unsupported export never promises a dialog, a write or a different drive (${locale})`, async () => {
    const catalog = JSON.parse(readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), 'utf8'));
    const messages = [];
    const page = createDiagnosticsExport(async () => ({kind: 'not_saved', reason: 'unsupported'}),
      view => messages.push(catalog[view.notice]));
    await page.save();
    assert.deepEqual(messages, [waiting, unsupported]);
    assert.match(catalog['settings.diagnostics.destination'], hint);
    assert.match(catalog['settings.diagnostics.destination'], /\.zip/u);
    assert.doesNotMatch(catalog['settings.diagnostics.invalidDestination'], /supported local drive|受支持的本机磁盘/u);
  });
}

test('leaving the page drops a delayed receipt, even when settings are reopened', async () => {
  const updates = [], nextUpdates = [];
  let resolve;
  const first = createDiagnosticsExport(() => new Promise(done => { resolve = done; }), view => updates.push(view));
  const result = first.save();
  first.dispose();
  const next = createDiagnosticsExport(async () => ({kind: 'busy'}), view => nextUpdates.push(view));
  await next.save();
  resolve({kind: 'saved'});
  await result;
  await first.save();
  assert.equal(updates.length, 1);
  assert.deepEqual(nextUpdates.at(-1), {pending: false, notice: 'settings.diagnostics.busy'});
});

test('all fixed receipts are translated and lost or malformed replies use unknown status', async () => {
  const responses = [
    {kind: 'saved'}, {kind: 'unknown'}, ...['changed', 'unavailable', 'unsupported', 'invalid_destination', 'destination_exists']
      .map(reason => ({kind: 'not_saved', reason})),
    {kind: 'saved', path: '/private/report.zip'}, {kind: 'not_saved', reason: 'unexpected'}, null, new Error(),
  ];
  const expected = ['saved', 'unknown', 'changed', 'unavailable', 'unsupported', 'invalidDestination',
    'destinationExists', 'unknown', 'unknown', 'unknown', 'unknown'];
  let last;
  const page = createDiagnosticsExport(async () => {
    const response = responses.shift();
    if (response instanceof Error) throw response;
    return response;
  }, view => { last = view; });
  for (const outcome of expected) {
    await page.save();
    assert.deepEqual(last, {pending: false, notice: `settings.diagnostics.${outcome}`});
    for (const locale of ['en', 'zh-CN']) {
      const catalog = JSON.parse(readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), 'utf8'));
      assert.equal(typeof catalog[last.notice], 'string');
    }
  }
});

test('diagnostic export has one local main WebView grant and adds no file or dialog permissions', () => {
  const native = name => readFileSync(new URL(`../src-tauri/${name}`, import.meta.url), 'utf8');
  const {capabilities} = JSON.parse(native('tauri.conf.json')).app.security;
  assert.deepEqual(capabilities.find(item => item.identifier === 'main-diagnostics').platforms, ['macOS']);
  assert.deepEqual(capabilities.filter(item => item.permissions.includes('export-observed-diagnostics')).map(
    ({local, webviews, remote, windows, permissions}) => ({local, webviews, remote, windows, permissions}),
  ), [{local: true, webviews: ['main'], remote: undefined, windows: undefined, permissions: ['export-observed-diagnostics']}]);
  assert.ok(!capabilities.flatMap(item => item.permissions).some(name => /^(?:dialog|fs|shell|http):/u.test(name)));
  const commands = native('permissions/diagnostics.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.deepEqual(JSON.parse(commands[1]), ['export_diagnostics']);
});

for (const locale of ['en', 'zh-CN']) {
  test(`native diagnostic probe distinguishes known refusals from an unknown save (${locale})`, () => {
    const probe = readFileSync(new URL('./native_organizer.js', import.meta.url), 'utf8');
    const classify = runInNewContext(probe + '\ndiagnosticFailureReason');
    const catalog = JSON.parse(readFileSync(new URL(`../src/i18n/locales/${locale}.json`, import.meta.url), 'utf8'));
    for (const [key, expected] of Object.entries({
      changed: 'changed', unsupported: 'platform', unknown: 'unknown', invalidDestination: 'other',
      unavailable: 'other', destinationExists: 'other', busy: 'other', saved: 'other', cancelled: 'other',
    })) {
      const message = catalog[`settings.diagnostics.${key}`];
      assert.equal(typeof message, 'string', key);
      assert.equal(classify(message), expected, key);
    }
    assert.equal(classify(locale === 'en' ? 'We couldn’t confirm the folder.' : '无法确认路径。'), 'other');
  });
}
