import type {MessageKey} from './locale-display.ts';

export type ModelInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;
export type Preset = {id: string; custom_endpoint: boolean};
export type Choice = {preset: string; address: string | null; model: string};
export const checkKinds = ['tools', 'streaming', 'long_context', 'prompt_cache'] as const;

function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw Error('invalid reply');
  return value as Record<string, unknown>;
}

function label(value: unknown, limit: number): string {
  if (typeof value !== 'string' || !value || value.length > limit || /[\u0000-\u001f\u007f]/u.test(value)) throw Error('invalid label');
  return value;
}

export function choice(value: unknown): Choice {
  const item = record(value);
  return {preset:label(item.preset, 80), address:item.address === null ? null : label(item.address, 2048), model:label(item.model,512)};
}

export function opening(value: unknown) {
  const reply = record(value);
  if (typeof reply.session !== 'number' || !Number.isSafeInteger(reply.session) || reply.session <= 0 ||
      !Array.isArray(reply.presets) || !reply.presets.length) throw Error('invalid setup');
  const presets = reply.presets.map((raw: unknown): Preset => {
    const item = record(raw);
    if (typeof item.custom_endpoint !== 'boolean') throw Error('invalid preset');
    return {id:label(item.id,80), custom_endpoint:item.custom_endpoint};
  });
  const saved = record(reply.saved);
  if (saved.kind !== 'missing' && saved.kind !== 'unavailable' && saved.kind !== 'present') throw Error('invalid settings');
  const previous = saved.kind === 'present' ? choice(saved.choice) : null;
  const initial = presets.find(item => item.id === (previous?.preset ?? 'relay'));
  if (!initial || (previous && initial.custom_endpoint !== (previous.address !== null))) throw Error('unexpected preset');
  return {session:reply.session, presets, previous, initial, lost:saved.kind === 'unavailable'};
}

export function suggestions(value: unknown): string[] {
  if (!Array.isArray(value) || value.length > 8) throw Error('invalid suggestions');
  return value.map((item: unknown) => label(record(item).id,512));
}

export function catalogPage(value: unknown, id: number) {
  const item = record(value);
  if (item.catalog !== id || typeof item.partial !== 'boolean') throw Error('invalid catalog');
  return {partial:item.partial, suggestions:suggestions(item.models)};
}

export function flags(value: unknown): boolean[] {
  const items = record(value).items;
  if (!Array.isArray(items) || items.length !== checkKinds.length) throw Error('invalid check');
  return items.map((item: unknown, index: number) => {
    const entry = record(item);
    if (entry.kind !== checkKinds[index] || typeof entry.passed !== 'boolean') throw Error('invalid feature');
    return entry.passed;
  });
}

export function confirmation(value: unknown, preset: string, address: string | null, model: string) {
  const item = record(value);
  const saved = choice(item.choice);
  const expectedAddress = address === null ? null : new URL(address).href;
  if (saved.preset !== preset || saved.address !== expectedAddress || saved.model !== model ||
      typeof item.previous_retired !== 'boolean') throw Error('invalid confirmation');
  return {saved, retained:!item.previous_retired};
}

export function modelError(error: unknown): MessageKey {
  const code = typeof error === 'string' ? error : error && typeof error === 'object' && 'request' in error ? error.request : null;
  switch (code) {
    case 'bad_url': return 'errors.model.address';
    case 'missing_key': return 'errors.model.missingKey';
    case 'invalid_key': return 'errors.model.invalidKey';
    case 'insufficient_balance': return 'errors.model.balance';
    case 'rate_limited': return 'errors.model.rateLimit';
    case 'timeout': return 'errors.model.timeout';
    case 'keyring': return 'errors.model.keyring';
    case 'storage': return 'errors.model.storage';
    case 'changed': return 'errors.model.changed';
    case 'unsupported_selection': return 'errors.model.upgrade';
    case 'context_overflow': case 'unsupported': case 'model': case 'http': return 'errors.model.model';
    case 'inconclusive': return 'errors.model.check';
    case 'network': return 'errors.model.network';
    default: return 'errors.model.host';
  }
}
