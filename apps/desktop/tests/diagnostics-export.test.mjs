import assert from 'node:assert/strict';
import test from 'node:test';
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
  assert.deepEqual(capabilities.filter(item => item.permissions.includes('export-observed-diagnostics')).map(
    ({local, webviews, remote, windows, permissions}) => ({local, webviews, remote, windows, permissions}),
  ), [{local: true, webviews: ['main'], remote: undefined, windows: undefined, permissions: ['export-observed-diagnostics']}]);
  assert.ok(!capabilities.flatMap(item => item.permissions).some(name => /^(?:dialog|fs|shell|http):/u.test(name)));
  const commands = native('permissions/diagnostics.toml').match(/commands\.allow\s*=\s*(\[[^\]]*\])/s);
  assert.deepEqual(JSON.parse(commands[1]), ['export_diagnostics']);
});
