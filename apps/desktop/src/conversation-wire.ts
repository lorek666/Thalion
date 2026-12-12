export type Move = {from:string; to:string};
export type ReviewKey = {task:string; call:string; digest:string; ticket:string};
export type Review = {key:ReviewKey; moves:Move[]};
export const usageFields = ['input','cached_input','cache_write_input','output','reasoning_output','total'] as const;
type Tokens = number | string;
export type Meter = {step:number; usage:Partial<Record<typeof usageFields[number],Tokens>>; estimated_input:Tokens | null};
const outcomes = ['completed','limit_reached','cancelled','truncated','error'] as const;
export type TaskReply = {task:string; outcome:typeof outcomes[number]; detail:string | null; steps:number;
  telemetry_saved:boolean; answers:string[]; meter:Meter[]; moves:Move[]; can_undo:boolean;
  moves_not_approved:boolean; needs_inspection:boolean; project_truncated:boolean};
export type UndoReply = {files_restored:number; conflicts:(string | null)[]};

export function record(value: unknown): value is Record<string,unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
const count = (value:unknown) => typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
const tokens = (value:unknown) => count(value) || (typeof value === 'string' && /^[1-9]\d{15,19}$/u.test(value)
  && BigInt(value) > BigInt(Number.MAX_SAFE_INTEGER) && BigInt(value) <= (1n << 64n) - 1n);
const id = (value:unknown) => typeof value === 'string' && value.length > 0;
const pair = (value:unknown) => record(value) && id(value.from) && id(value.to);

export function isMeter(value:unknown): value is Meter {
  return record(value) && count(value.step) && (value.estimated_input === null || tokens(value.estimated_input)) &&
    record(value.usage) && Object.values(value.usage).every(tokens);
}
export function isReview(value:unknown): value is Review {
  if (!record(value) || !record(value.key) || !Array.isArray(value.moves) || !value.moves.length) return false;
  const key = value.key;
  return id(key.task) && id(key.call) && id(key.ticket) && typeof key.digest === 'string'
    && /^[0-9a-f]{64}$/u.test(key.digest) && value.moves.every(pair);
}
export function sameKey(left:ReviewKey, right:ReviewKey):boolean {
  return left.task === right.task && left.call === right.call && left.digest === right.digest && left.ticket === right.ticket;
}
export function isReply(value:unknown): value is TaskReply {
  return record(value) && id(value.task) && outcomes.some(kind => kind === value.outcome)
    && (value.detail === null || typeof value.detail === 'string') && count(value.steps)
    && typeof value.telemetry_saved === 'boolean' && typeof value.can_undo === 'boolean'
    && typeof value.moves_not_approved === 'boolean' && typeof value.needs_inspection === 'boolean'
    && typeof value.project_truncated === 'boolean'
    && Array.isArray(value.answers) && value.answers.every(text => typeof text === 'string')
    && Array.isArray(value.meter) && value.meter.every(isMeter) && Array.isArray(value.moves) && value.moves.every(pair);
}
export function isUndo(value:unknown): value is UndoReply {
  return record(value) && count(value.files_restored) && Array.isArray(value.conflicts)
    && value.conflicts.every(path => path === null || typeof path === 'string');
}
