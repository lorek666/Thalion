import {record} from './conversation-wire.ts';
import type {MessageKey} from './locale-display.ts';
import type {ModelInvoke} from './model-wire.ts';

export type BackgroundJobKind = 'compact' | 'memory_extract' | 'mcp_refresh' | 'checkpoint_gc' | 'scheduled';
export type BackgroundJobStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'paused';
export type BackgroundJob = {id: string; kind: BackgroundJobKind; status: BackgroundJobStatus; progress: number};
export type BackgroundJobsView = {jobs: BackgroundJob[]; runningCount: number; queuedCount: number; pausedCount: number};
export type JobsViewState = BackgroundJobsView & {loaded: boolean; busy: boolean; error: MessageKey | null; notice: MessageKey | null};
export const initialJobsView: JobsViewState = {jobs: [], runningCount: 0, queuedCount: 0, pausedCount: 0, loaded: false, busy: false, error: null, notice: null};
const kinds: BackgroundJobKind[] = ['compact', 'memory_extract', 'mcp_refresh', 'checkpoint_gc', 'scheduled'];
const statuses: BackgroundJobStatus[] = ['queued', 'running', 'succeeded', 'failed', 'cancelled', 'paused'];
const ulid = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/u;
const count = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const exact = (v: Record<string, unknown>, keys: string[]) => Object.keys(v).length === keys.length && keys.every(k => Object.hasOwn(v, k));

export function parseBackgroundJobsView(value: unknown): BackgroundJobsView {
  if (!record(value) || !exact(value, ['jobs', 'runningCount', 'queuedCount', 'pausedCount']) || !Array.isArray(value.jobs)
      || value.jobs.length > 1000 || !count(value.runningCount) || !count(value.queuedCount) || !count(value.pausedCount)) throw Error('invalid view');
  const jobs = value.jobs.map((row: unknown): BackgroundJob => {
    if (!record(row) || !exact(row, ['id', 'kind', 'status', 'progress']) || typeof row.id !== 'string' || !ulid.test(row.id)
      || typeof row.kind !== 'string' || !kinds.includes(row.kind as BackgroundJobKind)
      || typeof row.status !== 'string' || !statuses.includes(row.status as BackgroundJobStatus)
      || typeof row.progress !== 'number' || !Number.isFinite(row.progress) || row.progress < 0 || row.progress > 1) throw Error('invalid job');
    return {id: row.id, kind: row.kind as BackgroundJobKind, status: row.status as BackgroundJobStatus, progress: row.progress};
  });
  if (new Set(jobs.map(j => j.id)).size !== jobs.length || jobs.filter(j => j.status === 'running').length !== value.runningCount
      || jobs.filter(j => j.status === 'queued').length !== value.queuedCount || jobs.filter(j => j.status === 'paused').length !== value.pausedCount) throw Error('inconsistent view');
  return {jobs, runningCount: value.runningCount, queuedCount: value.queuedCount, pausedCount: value.pausedCount};
}

export function jobsProblem(reason: unknown): MessageKey {
  const code = typeof reason === 'string' ? reason : record(reason) && 'request' in reason ? reason.request : null;
  return code === 'invalid_id' ? 'errors.jobs.invalidId' : code === 'missing' || code === 'not_found'
    ? 'errors.jobs.missing' : code === 'busy' ? 'errors.jobs.busy' : 'errors.jobs.unavailable';
}

export function createJobsController(invoke: ModelInvoke, notify: (view: JobsViewState) => void) {
  let live = true, view = initialJobsView;
  const update = (next: Partial<JobsViewState>) => { if (live) { view = {...view, ...next}; notify(view); } };
  async function read(): Promise<boolean> {
    try {
      const raw = await invoke('read_background_jobs', {});
      if (!live) return false;
      update({...parseBackgroundJobsView(raw), loaded: true, error: null});
      return true;
    } catch (error) {
      if (live) update({error: jobsProblem(error)});
      return false;
    }
  }
  async function load(): Promise<boolean> {
    if (!live || view.busy) return false;
    update({busy: true, error: null, notice: null});
    try { return await read(); } finally { update({busy: false}); }
  }
  async function operate(command: string, args: Record<string, unknown>, success: MessageKey, valid: (result: unknown) => boolean): Promise<boolean> {
    if (!live || view.busy) return false;
    update({busy: true, error: null, notice: null});
    try {
      const result = await invoke(command, args);
      if (!live) return false;
      if (result === false && (command === 'resume_background_job' || command === 'cancel_background_job')) {
        const refreshed = await read();
        if (!live) return false;
        if (refreshed) update({error: 'errors.jobs.missing', notice: null});
        return false;
      }
      if (!valid(result)) throw Error('invalid response');
      if (!await read() || !live) return false;
      update({notice: success});
      return true;
    } catch (error) {
      if (live) update({error: jobsProblem(error)});
      return false;
    } finally { update({busy: false}); }
  }
  return {
    state: () => view, load, refresh: load,
    resume: (id: string) => operate('resume_background_job', {id}, 'settings.jobs.feedback.resumed', value => value === true),
    cancel: (id: string) => operate('cancel_background_job', {id}, 'settings.jobs.feedback.cancelled', value => value === true),
    emergencyStop: () => operate('emergency_stop_jobs', {}, 'settings.jobs.feedback.stopped', value => record(value)
      && exact(value, ['foregroundStopped']) && typeof value.foregroundStopped === 'boolean'),
    dispose: () => { live = false; },
  };
}
