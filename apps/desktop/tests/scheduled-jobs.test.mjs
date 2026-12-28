import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import en from '../src/i18n/locales/en.json' with {type: 'json'};
import zh from '../src/i18n/locales/zh-CN.json' with {type: 'json'};
import {
  createScheduledJobsController,
  parseScheduledJobsView,
  reconcileScheduledJobsOnStartup,
} from '../src/scheduled-jobs-controller.ts';

const id = '01ARZ3NDEKTSV4RRFFQ69G5FAV';
const item = {
  id,
  name: 'Morning review',
  cronExpr: '0 9 * * 1-5',
  kind: 'scheduled',
  enabled: true,
  hasSideEffects: true,
  nextRunAt: '2026-12-23T09:00',
  missedCount: 2,
};
const view = jobs => ({jobs});
const times = {localNow: '2026-12-22T10:15', utcNowMs: Date.now()};

test('scheduled job parser accepts the exact safe view and rejects unsafe projections', () => {
  assert.deepEqual(parseScheduledJobsView(view([item])), view([item]));
  assert.equal(parseScheduledJobsView(view([{...item, kind: 'checkpoint_gc'}])).jobs[0].kind, 'checkpoint_gc');
  for (const invalid of [
    {...item, id: 'bad'},
    {...item, kind: 'unknown'},
    {...item, missedCount: -1},
    {...item, enabled: 'yes'},
    {...item, secret: 'fixture-private'},
  ]) assert.throws(() => parseScheduledJobsView(view([invalid])));
  assert.throws(() => parseScheduledJobsView(view([item, item])));
  assert.throws(() => parseScheduledJobsView({...view([item]), path: '/private/profile'}));
});

test('controller supplies fresh local and UTC times and refreshes after mutations', async () => {
  const calls = [];
  let reads = 0;
  const controller = createScheduledJobsController(async (command, args) => {
    calls.push([command, args]);
    if (command === 'read_scheduled_jobs') return view(reads++ === 0 ? [] : [item]);
    if (command === 'create_scheduled_job') return item;
    if (command === 'set_scheduled_job_enabled') return true;
    if (command === 'delete_scheduled_job') return true;
    if (command === 'acknowledge_scheduled_job_missed') return true;
    throw Error('unexpected command');
  }, () => times, () => {});

  assert.equal(await controller.load(), true);
  assert.deepEqual(calls[0], ['read_scheduled_jobs', times]);
  assert.equal(await controller.create('Morning review', '0 9 * * 1-5'), true);
  assert.deepEqual(calls[1], ['create_scheduled_job', {
    name: 'Morning review', cronExpr: '0 9 * * 1-5', ...times,
  }]);
  assert.deepEqual(controller.state().jobs, [item]);
  assert.equal(await controller.setEnabled(id, false), true);
  assert.deepEqual(calls[3], ['set_scheduled_job_enabled', {id, enabled: false, ...times}]);
  assert.equal(await controller.acknowledgeMissed(id), true);
  assert.deepEqual(calls[5], ['acknowledge_scheduled_job_missed', {id, utcNowMs: times.utcNowMs}]);
  assert.equal(await controller.delete(id), true);
  assert.deepEqual(calls[7], ['delete_scheduled_job', {id}]);
  controller.dispose();
});

test('controller maps storage errors to fixed message keys without echoing details', async () => {
  const controller = createScheduledJobsController(async () => {
    throw Error('/private/profile fixture-private');
  }, () => times, () => {});
  assert.equal(await controller.load(), false);
  assert.equal(controller.state().error, 'errors.jobs.unavailable');
  assert.doesNotMatch(JSON.stringify(controller.state()), /private|fixture/u);
  controller.dispose();
});

test('missing schedule mutations refresh the list and show a fixed missing state', async () => {
  const calls = [];
  let reads = 0;
  const controller = createScheduledJobsController(async command => {
    calls.push(command);
    if (command === 'read_scheduled_jobs') return view(reads++ === 0 ? [item] : []);
    return false;
  }, () => times, () => {});
  await controller.load();
  assert.equal(await controller.delete(id), false);
  assert.deepEqual(calls, [
    'read_scheduled_jobs', 'delete_scheduled_job', 'read_scheduled_jobs',
  ]);
  assert.deepEqual(controller.state().jobs, []);
  assert.equal(controller.state().error, 'errors.schedules.missing');
  controller.dispose();
});

test('application startup records missed schedules with a fresh local wall clock', async () => {
  const calls = [];
  await reconcileScheduledJobsOnStartup(async (command, args) => {
    calls.push([command, args]);
    return view([item]);
  }, () => times);
  assert.deepEqual(calls, [['read_scheduled_jobs', times]]);
});

test('scheduled job strings and deletion confirmation are complete in both locales', () => {
  const keys = Object.keys(en).filter(key => key.startsWith('settings.schedules.') || key.startsWith('errors.schedules.')).sort();
  const zhKeys = Object.keys(zh).filter(key => key.startsWith('settings.schedules.') || key.startsWith('errors.schedules.')).sort();
  assert.ok(keys.length >= 12);
  assert.deepEqual(zhKeys, keys);
  for (const key of keys) {
    assert.ok(en[key].trim());
    assert.ok(zh[key].trim());
    const tokens = value => [...value.matchAll(/\{\{([^{}]+)\}\}/gu)].map(match => match[1]).sort();
    assert.deepEqual(tokens(zh[key]), tokens(en[key]), `interpolation mismatch for ${key}`);
  }
  assert.ok(en['settings.schedules.missed'].includes('{{count}}'));
});

test('scheduled panel restores focus synchronously and keeps deletion confirmation localized', () => {
  const panel = readFileSync(new URL('../src/jobs-panel.tsx', import.meta.url), 'utf8');
  const main = readFileSync(new URL('../src/main.tsx', import.meta.url), 'utf8');
  assert.match(panel, /ScheduledJobsPanel/u);
  assert.match(panel, /useLayoutEffect/u);
  assert.doesNotMatch(panel, /requestAnimationFrame/u);
  assert.match(panel, /settings\.schedules\.deleteConfirm/u);
  assert.match(panel, /settings\.schedules\.missed/u);
  assert.match(main, /reconcileScheduledJobsOnStartup\(invoke\)/u);
});
