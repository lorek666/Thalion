import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import en from '../src/i18n/locales/en.json' with {type: 'json'};
import zh from '../src/i18n/locales/zh-CN.json' with {type: 'json'};
import {
  createJobsController,
  initialJobsView,
  parseBackgroundJobsView,
} from '../src/jobs-controller.ts';

const ids = [
  '01ARZ3NDEKTSV4RRFFQ69G5FAV',
  '01ARZ3NDEKTSV4RRFFQ69G5FAW',
  '01ARZ3NDEKTSV4RRFFQ69G5FAX',
];

function view(jobs = []) {
  return {
    jobs,
    runningCount: jobs.filter(job => job.status === 'running').length,
    queuedCount: jobs.filter(job => job.status === 'queued').length,
    pausedCount: jobs.filter(job => job.status === 'paused').length,
  };
}

function job(overrides = {}) {
  return {
    id: ids[0],
    kind: 'compact',
    status: 'running',
    progress: 0.25,
    ...overrides,
  };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return {promise, resolve, reject};
}

test('background job payload parser accepts only the safe exact snapshot projection', () => {
  const input = view([
    job(),
    job({id: ids[1], kind: 'memory_extract', status: 'queued', progress: 0}),
    job({id: ids[2], kind: 'checkpoint_gc', status: 'paused', progress: 0.6}),
  ]);
  assert.deepEqual(parseBackgroundJobsView(input), input);
  assert.throws(() => parseBackgroundJobsView({...input, target: 'private-target'}));
  assert.throws(() => parseBackgroundJobsView({...input, queuedCount: 0}));
  assert.throws(() => parseBackgroundJobsView({...input, runningCount: 1.5}));
  assert.throws(() => parseBackgroundJobsView({...input, extra: 'unexpected'}));
  for (const invalid of [
    job({id: 'not-a-ulid'}),
    job({kind: 'unknown'}),
    job({status: 'working'}),
    job({target: 'private-target'}),
    job({progress: -0.01}),
    job({progress: 1.01}),
    job({progress: Number.NaN}),
    job({progress: Number.POSITIVE_INFINITY}),
  ]) assert.throws(() => parseBackgroundJobsView(view([invalid])));
  assert.throws(() => parseBackgroundJobsView(view([job(), job()])));
});

test('background job controller loads a strict view and serializes concurrent operations', async () => {
  const gate = deferred();
  const calls = [];
  const controller = createJobsController(async (command, args) => {
    calls.push([command, args]);
    return gate.promise;
  }, () => {});

  const loading = controller.load();
  assert.equal(controller.state().busy, true);
  assert.equal(await controller.resume(ids[0]), false);
  assert.equal(await controller.cancel(ids[0]), false);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], ['read_background_jobs', {}]);
  gate.resolve(view([job()]));
  await loading;
  assert.equal(controller.state().busy, false);
  assert.deepEqual(controller.state().jobs, [job()]);
  controller.dispose();
});

test('initial loading is distinct from a successfully loaded empty list', async () => {
  const gate = deferred();
  const controller = createJobsController(async () => gate.promise, () => {});
  assert.equal(controller.state().loaded, false);
  const loading = controller.load();
  assert.equal(controller.state().loaded, false);
  gate.resolve(view());
  await loading;
  assert.equal(controller.state().loaded, true);
  assert.deepEqual(controller.state().jobs, []);
  controller.dispose();
});

test('resume, cancel, and emergency stop refresh the list and report localized success', async () => {
  const cases = [
    ['resume', 'resume_background_job', {id: ids[0]}, true, 'settings.jobs.feedback.resumed'],
    ['cancel', 'cancel_background_job', {id: ids[0]}, true, 'settings.jobs.feedback.cancelled'],
    ['emergencyStop', 'emergency_stop_jobs', {}, {foregroundStopped: true}, 'settings.jobs.feedback.stopped'],
  ];
  for (const [method, command, args, receipt, feedback] of cases) {
    const calls = [];
    const controller = createJobsController(async (name, input) => {
      calls.push([name, input]);
      if (name === 'read_background_jobs') return view([job({status: 'paused', progress: 0.2})]);
      return receipt;
    }, () => {});

    assert.equal(await controller[method](...(method === 'emergencyStop' ? [] : [ids[0]])), true);
    assert.deepEqual(calls, [[command, args], ['read_background_jobs', {}]]);
    assert.deepEqual(controller.state().jobs, [job({status: 'paused', progress: 0.2})]);
    assert.equal(controller.state().notice, feedback);
    assert.equal(controller.state().busy, false);
    controller.dispose();
  }
});

test('controller maps host errors to fixed localized keys without echoing details', async () => {
  const controller = createJobsController(async command => {
    if (command === 'read_background_jobs') return view([job({status: 'paused', progress: 0})]);
    throw new Error('private host path and diagnostic detail');
  }, () => {});
  await controller.load();
  assert.equal(await controller.resume(ids[0]), false);
  assert.equal(controller.state().error, 'errors.jobs.unavailable');
  assert.notEqual(controller.state().error, 'private host path and diagnostic detail');
  controller.dispose();
});

test('false resume and cancel responses map to missing and refresh the current list', async () => {
  for (const [method, command] of [['resume', 'resume_background_job'], ['cancel', 'cancel_background_job']]) {
    const calls = [];
    const controller = createJobsController(async name => {
      calls.push(name);
      if (name === 'read_background_jobs') return calls.filter(row => row === name).length === 1
        ? view([job({status: 'paused'})]) : view();
      if (name === command) return false;
      throw Error('unexpected command');
    }, () => {});

    await controller.load();
    assert.equal(await controller[method](ids[0]), false);
    assert.deepEqual(calls, ['read_background_jobs', command, 'read_background_jobs']);
    assert.deepEqual(controller.state().jobs, []);
    assert.equal(controller.state().error, 'errors.jobs.missing');
    controller.dispose();
  }
});

test('failed refresh after a false operation keeps the unavailable error', async () => {
  let reads = 0;
  const controller = createJobsController(async command => {
    if (command === 'read_background_jobs') {
      reads += 1;
      if (reads === 1) return view([job({status: 'paused'})]);
      throw Error('snapshot unavailable');
    }
    return false;
  }, () => {});
  await controller.load();
  assert.equal(await controller.cancel(ids[0]), false);
  assert.equal(controller.state().error, 'errors.jobs.unavailable');
  assert.deepEqual(controller.state().jobs, [job({status: 'paused'})]);
  controller.dispose();
});

test('malformed operation responses remain unavailable and do not masquerade as missing', async () => {
  const controller = createJobsController(async command => command === 'read_background_jobs'
    ? view([job({status: 'paused'})]) : {bogus: 1}, () => {});
  await controller.load();
  assert.equal(await controller.resume(ids[0]), false);
  assert.equal(controller.state().error, 'errors.jobs.unavailable');
  controller.dispose();
});

test('dispose skips parsing and notifications for a late snapshot payload', async () => {
  const gate = deferred();
  let touched = false;
  const notifications = [];
  const controller = createJobsController(() => gate.promise, next => notifications.push(next));
  const loading = controller.load();
  controller.dispose();
  gate.resolve({
    get jobs() { touched = true; throw new Error('late payload was parsed'); },
    runningCount: 0,
    queuedCount: 0,
    pausedCount: 0,
  });
  await loading;
  assert.equal(touched, false);
  assert.deepEqual(notifications, [{...initialJobsView, busy: true}]);
});

test('job center labels are complete in both locales and share interpolation placeholders', () => {
  const enKeys = Object.keys(en).filter(key => key.startsWith('settings.jobs.') || key.startsWith('errors.jobs.')).sort();
  const zhKeys = Object.keys(zh).filter(key => key.startsWith('settings.jobs.') || key.startsWith('errors.jobs.')).sort();
  assert.ok(enKeys.length > 0);
  assert.deepEqual(zhKeys, enKeys);
  for (const key of enKeys) {
    assert.equal(typeof en[key], 'string');
    assert.ok(en[key].trim().length > 0);
    assert.equal(typeof zh[key], 'string');
    assert.ok(zh[key].trim().length > 0);
    const tokens = value => [...value.matchAll(/\{\{([^{}]+)\}\}/gu)].map(match => match[1]).sort();
    assert.deepEqual(tokens(zh[key]), tokens(en[key]), `interpolation mismatch for ${key}`);
  }
  assert.ok(enKeys.some(key => en[key].includes('{{count}}')), 'recovery prompt uses a count placeholder');
  for (const key of [
    'settings.jobs.feedback.resumed',
    'settings.jobs.feedback.cancelled',
    'settings.jobs.feedback.stopped',
  ]) assert.ok(enKeys.includes(key), `${key} is localized`);
});

test('jobs dialog uses synchronous layout focus and exposes recovery and emergency stop controls', () => {
  const panel = readFileSync(new URL('../src/jobs-panel.tsx', import.meta.url), 'utf8');
  assert.match(panel, /useLayoutEffect/u);
  assert.doesNotMatch(panel, /requestAnimationFrame/u);
  assert.match(panel, /showModal/u);
  assert.match(panel, /opener\?\.isConnected\)opener\.focus\(\)/u);
  assert.match(panel, /operationFocusPending/u);
  assert.match(panel, /if \(view\.busy \|\| !operationFocusPending\.current\)[\s\S]*?heading\.current\?\.focus\(\)/u);
  assert.match(panel, /emergencyStop/u);
  assert.match(panel, /settings\.jobs\.paused/u);
});
