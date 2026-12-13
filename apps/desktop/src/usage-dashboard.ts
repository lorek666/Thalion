import {record, usageFields} from './conversation-wire.ts';
import type {ModelInvoke} from './model-wire.ts';

type Key = {by:'session'; session:string} | {by:'task'; session:string; task:string | null}
  | {by:'model'; provider:string; model:string};
export type UsageAxis = Key['by'];
export type Measured = {tokens:string; reports:number};
export type UsageGroup = {key:Key; calls:number; actual:Partial<Record<typeof usageFields[number],Measured>>;
  estimated_input:Measured | null; cache_hit:{fraction:number; reports:number} | null};
type Page = {groups:UsageGroup[]; next:Key | null};
export type DashboardView = {axis:UsageAxis; status:'loading' | 'ready' | 'error'; page:Page | null; canPrevious:boolean};
export const initialDashboard:DashboardView = {axis:'session',status:'loading',page:null,canPrevious:false};

function isKey(value:unknown, axis:UsageAxis): value is Key {
  if (!record(value) || value.by !== axis) return false;
  return axis === 'model' ? typeof value.provider === 'string' && typeof value.model === 'string'
    : typeof value.session === 'string' && (axis === 'session' || value.task === null || typeof value.task === 'string');
}

export function groupId(key:Key):string {
  if (key.by === 'model') return JSON.stringify([key.by,key.provider,key.model]);
  return JSON.stringify(key.by === 'session' ? [key.by,key.session] : [key.by,key.session,key.task]);
}

function coverage(value:unknown, limit:number):value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 && value <= limit;
}
function measured(value:unknown, calls:number) {
  return record(value) && coverage(value.reports,calls) && typeof value.tokens === 'string'
    && /^(?:0|[1-9]\d{0,38})$/u.test(value.tokens) && BigInt(value.tokens) < 1n << 128n;
}
function isGroup(value:unknown, axis:UsageAxis):value is UsageGroup {
  if (!record(value) || !isKey(value.key,axis) || !coverage(value.calls,Number.MAX_SAFE_INTEGER)) return false;
  const {calls,cache_hit:hit} = value;
  return record(value.actual) && Object.entries(value.actual).every(([key,sum]) =>
    usageFields.some(field => field === key) && measured(sum,calls))
    && (value.estimated_input === null || measured(value.estimated_input,calls))
    && (hit === null || (record(hit) && coverage(hit.reports,calls) && typeof hit.fraction === 'number'
      && hit.fraction >= 0 && hit.fraction <= 1));
}
export function parseUsagePage(axis:UsageAxis, value:unknown):Page {
  if (!record(value) || !Array.isArray(value.groups) || value.groups.length > 20
    || !value.groups.every((row):row is UsageGroup => isGroup(row,axis))) throw Error('invalid groups');
  const {groups,next} = value;
  const ids = new Set(groups.map(row => groupId(row.key)));
  if (ids.size !== groups.length || !(next === null || (isKey(next,axis) && groups.length
    && groupId(groups[groups.length - 1]!.key) === groupId(next)))) throw Error('invalid page');
  return {groups,next};
}

export function createUsageDashboard(invoke:ModelInvoke, notify:(view:DashboardView) => void) {
  let view = initialDashboard, revision = 0, live = true;
  let cursors:(Key | null)[] = [null];
  function update(next:DashboardView) { view = next; notify(next); }
  async function read(axis:UsageAxis) {
    if (!live) return;
    const mine = ++revision, after = cursors.at(-1) ?? null;
    update({axis,status:'loading',page:null,canPrevious:cursors.length > 1});
    try {
      const reply = await invoke('read_usage_dashboard',{axis,after});
      if (!live || mine !== revision) return;
      const page = parseUsagePage(axis,reply);
      if (after && page.groups.some(row => groupId(row.key) === groupId(after))) throw Error('repeated cursor');
      update({...view,status:'ready',page});
    } catch { if (live && mine === revision) update({...view,status:'error',page:null}); }
  }
  return {
    load(axis:UsageAxis) { cursors = [null]; return read(axis); },
    refresh:() => read(view.axis),
    async next() {
      if (!live || !view.page?.next) return;
      cursors.push(view.page.next); await read(view.axis);
    },
    async previous() {
      if (!live || cursors.length <= 1) return;
      cursors.pop(); await read(view.axis);
    },
    dispose() { live = false; ++revision; },
  };
}
