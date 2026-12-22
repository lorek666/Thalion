import {record} from './conversation-wire.ts';
import type {MessageKey} from './locale-display.ts';
import type {ModelInvoke} from './model-wire.ts';

const jobKinds = ['compact', 'memory_extract', 'mcp_refresh', 'checkpoint_gc', 'scheduled'] as const;
export type ScheduledJobKind = typeof jobKinds[number];
export type ScheduledJobView = {
  id: string;
  name: string;
  cronExpr: string;
  kind: ScheduledJobKind;
  enabled: boolean;
  hasSideEffects: boolean;
  nextRunAt: string | null;
  missedCount: number;
};
export type ScheduledJobsViewState = {
  jobs: ScheduledJobView[];
  loaded: boolean;
  busy: boolean;
  error: MessageKey | null;
  notice: MessageKey | null;
};
export const initialScheduledJobsView: ScheduledJobsViewState = {
  jobs: [], loaded: false, busy: false, error: null, notice: null,
};

const ulid = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/u;
const exact = (value: Record<string, unknown>, keys: string[]) =>
  Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
const count = (value: unknown): value is number => Number.isSafeInteger(value) && typeof value === 'number' && value >= 0;

export function parseScheduledJobsView(value: unknown): {jobs: ScheduledJobView[]} {
  if (!record(value) || !exact(value, ['jobs']) || !Array.isArray(value.jobs) || value.jobs.length > 100) {
    throw Error('invalid view');
  }
  const jobs = value.jobs.map((row: unknown): ScheduledJobView => {
    if (!record(row) || !exact(row, [
      'id', 'name', 'cronExpr', 'kind', 'enabled', 'hasSideEffects', 'nextRunAt', 'missedCount',
    ]) || typeof row.id !== 'string' || !ulid.test(row.id)
      || typeof row.name !== 'string' || !row.name.trim() || row.name.length > 120
      || typeof row.cronExpr !== 'string' || !row.cronExpr || row.cronExpr.length > 128
      || typeof row.kind !== 'string' || !jobKinds.includes(row.kind as ScheduledJobKind)
      || typeof row.enabled !== 'boolean'
      || typeof row.hasSideEffects !== 'boolean' || !count(row.missedCount)
      || !(row.nextRunAt === null || typeof row.nextRunAt === 'string'
        && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/u.test(row.nextRunAt))) {
      throw Error('invalid job');
    }
    return {
      id: row.id, name: row.name, cronExpr: row.cronExpr, kind: row.kind as ScheduledJobKind,
      enabled: row.enabled, hasSideEffects: row.hasSideEffects,
      nextRunAt: row.nextRunAt, missedCount: row.missedCount,
    };
  });
  if (new Set(jobs.map(job => job.id)).size !== jobs.length) throw Error('duplicate job');
  return {jobs};
}

function localClock() {
  const now = new Date();
  const two = (value: number) => String(value).padStart(2, '0');
  return {
    localNow: `${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}T${two(now.getHours())}:${two(now.getMinutes())}`,
    utcNowMs: now.getTime(),
  };
}

export async function reconcileScheduledJobsOnStartup(
  invoke: ModelInvoke,
  clock: () => {localNow: string; utcNowMs: number} = localClock,
): Promise<void> {
  try {
    parseScheduledJobsView(await invoke('read_scheduled_jobs', clock()));
  } catch {
    // The schedule panel shows the fixed unavailable state if this startup read fails.
  }
}

function scheduleProblem(reason: unknown): MessageKey {
  const code = typeof reason === 'string' ? reason : record(reason) && 'request' in reason ? reason.request : null;
  if (code === 'invalid_name') return 'errors.schedules.invalidName';
  if (code === 'invalid_cron') return 'errors.schedules.invalidCron';
  if (code === 'limit_reached') return 'errors.schedules.limit';
  if (code === 'invalid_id') return 'errors.schedules.invalidId';
  if (code === 'invalid_time') return 'errors.schedules.invalidTime';
  if (code === 'not_found') return 'errors.schedules.missing';
  return 'errors.jobs.unavailable';
}

export function createScheduledJobsController(
  invoke: ModelInvoke,
  clock: () => {localNow: string; utcNowMs: number} = localClock,
  notify: (view: ScheduledJobsViewState) => void,
) {
  let live = true;
  let state = initialScheduledJobsView;
  const update = (next: Partial<ScheduledJobsViewState>) => {
    if (live) {
      state = {...state, ...next};
      notify(state);
    }
  };

  async function read(): Promise<boolean> {
    try {
      const raw = await invoke('read_scheduled_jobs', clock());
      if (!live) return false;
      update({...parseScheduledJobsView(raw), loaded: true, error: null});
      return true;
    } catch (error) {
      if (live) update({error: scheduleProblem(error)});
      return false;
    }
  }

  async function load(): Promise<boolean> {
    if (!live || state.busy) return false;
    update({busy: true, error: null, notice: null});
    try { return await read(); } finally { update({busy: false}); }
  }

  async function operate(
    command: string,
    args: Record<string, unknown>,
    success: MessageKey,
    valid: (result: unknown) => boolean,
  ): Promise<boolean> {
    if (!live || state.busy) return false;
    update({busy: true, error: null, notice: null});
    try {
      const result = await invoke(command, args);
      if (!live) return false;
      if (result === false) {
        const refreshed = await read();
        if (live && refreshed) update({error: 'errors.schedules.missing', notice: null});
        return false;
      }
      if (!valid(result)) throw Error('invalid response');
      if (!await read() || !live) return false;
      update({notice: success});
      return true;
    } catch (error) {
      if (live) update({error: scheduleProblem(error)});
      return false;
    } finally { update({busy: false}); }
  }

  return {
    state: () => state,
    load,
    refresh: load,
    create: (name: string, cronExpr: string) => operate(
      'create_scheduled_job', {name, cronExpr, ...clock()}, 'settings.schedules.feedback.created',
      result => record(result) && ulid.test(String(result.id)),
    ),
    setEnabled: (id: string, enabled: boolean) => operate(
      'set_scheduled_job_enabled', {id, enabled, ...clock()}, 'settings.schedules.feedback.updated',
      result => result === true,
    ),
    delete: (id: string) => operate(
      'delete_scheduled_job', {id}, 'settings.schedules.feedback.deleted', result => result === true,
    ),
    acknowledgeMissed: (id: string) => operate(
      'acknowledge_scheduled_job_missed', {id, utcNowMs: clock().utcNowMs}, 'settings.schedules.feedback.acknowledged',
      result => result === true,
    ),
    dispose: () => { live = false; },
  };
}
