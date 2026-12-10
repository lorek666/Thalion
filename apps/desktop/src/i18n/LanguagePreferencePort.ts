export type UiLocale = 'en' | 'zh-CN';

export interface LanguagePreferencePort {
  getSystemLocale(): Promise<string | null>;
  readPreferredLocale(): Promise<UiLocale | null>;
  writePreferredLocale(locale: UiLocale): Promise<void>;
}

/** For an existing approved settings backend. The replacement must be atomic. */
export interface VersionedLocaleSlot {
  read(): Promise<string | null>;
  compareAndSwap(expected: string | null, replacement: string): Promise<boolean>;
}

type ErrorCode = 'preserve-record' | 'invalid-locale' | 'contention';
class PreferenceError extends Error {
  readonly code: ErrorCode;
  constructor(code: ErrorCode) { super(code); this.name = 'PreferenceError'; this.code = code; }
}
export const isLocale = (value: unknown): value is UiLocale => value === 'en' || value === 'zh-CN';

// The frontend slot represents only a language, not general app settings.
// Unknown versions, extended v1 documents, or unreadable bytes are read-only.
function decode(raw: string | null): UiLocale | null | 'preserve' {
  if (raw === null) return null;
  if (typeof raw !== 'string' || raw.length > 1024) return 'preserve';
  try {
    const o: unknown = JSON.parse(raw);
    // Each property in this tiny schema may occur exactly once, including
    // escaped JSON keys. JSON.parse alone would silently discard duplicates.
    // The values in an accepted record are only a positive integer and a
    // canonical enum string, so every colon outside strings introduces a key.
    const markers = raw.match(/"(?:[^"\\]|\\.)*"\s*:/gu);
    if (markers?.length !== 2 || o === null || typeof o !== 'object' || Array.isArray(o)
        || Object.keys(o).length !== 2 || !Object.hasOwn(o, 'version') || !Object.hasOwn(o, 'locale')) return 'preserve';
    const record = o as Record<string, unknown>;
    return record.version === 1 && isLocale(record.locale) ? record.locale : 'preserve';
  } catch { return 'preserve'; }
}

export function createLanguagePreferencePort(slot: VersionedLocaleSlot,
    systemLocale: () => Promise<string | null>): LanguagePreferencePort {
  return {
    getSystemLocale: systemLocale,
    async readPreferredLocale() {
      const value = decode(await slot.read());
      if (value === 'preserve') throw new PreferenceError('preserve-record');
      return value;
    },
    async writePreferredLocale(locale: UiLocale) {
      if (!isLocale(locale)) throw new PreferenceError('invalid-locale');
      const previous = await slot.read();
      const value = decode(previous);
      if (value === 'preserve') throw new PreferenceError('preserve-record');
      if (value === locale) return;
      const encoded = JSON.stringify({version:1, locale});
      if (await slot.compareAndSwap(previous, encoded)) return;
      if (decode(await slot.read()) === locale) return;
      throw new PreferenceError('contention');
    },
  };
}

type Origin = 'fallback' | 'system' | 'saved' | 'explicit';
type Persistence = 'idle' | 'saving' | 'saved' | 'failed' | 'session';
export type SelectionState = Readonly<{source: Origin; selected: UiLocale; persistence: Persistence; readFailed?: true}>;
export interface LanguageSelection {
  readonly ready: Promise<void>;
  state(): SelectionState;
  select(locale: UiLocale): Promise<boolean>;
  useForThisSession(): boolean;
  dispose(): void;
}
const detected = (value: unknown): UiLocale | null => {
  if (typeof value !== 'string' || value.length > 128) return null;
  const tag = value.trim().split(/[.@]/u, 1)[0]?.replaceAll('_','-');
  if (!tag) return null;
  try { return new Intl.Locale(tag).language === 'zh' ? 'zh-CN' : 'en'; }
  catch { return null; }
};

type SessionWrite = { locale: UiLocale; completed: Promise<boolean>; persistence: Exclude<Persistence, 'idle'> };
// The stable injected port is the session owner; views can be disposed and
// remounted while its accepted operations are still in flight.
const sessionWrites = new WeakMap<LanguagePreferencePort, SessionWrite>();

/** Tracks preference/selection, not the language of a partially loaded view.
 * Keep one port per settings session across sequential views. All interactive
 * writes for that session go through this controller, not the raw port.
 * No cross-port, multi-window or multi-process serialization is promised.
 * Existing catalog settlement still controls the visible strings and lang.
 */
export function openLanguageSelection(port: LanguagePreferencePort,
    onChange?: (state: SelectionState) => void): LanguageSelection {
  const latest = sessionWrites.get(port);
  const carried = latest?.persistence === 'saved' ? undefined : latest;
  let state: SelectionState = carried
    ? Object.freeze({source:'explicit', selected:carried.locale, persistence:carried.persistence})
    : Object.freeze({source:'fallback', selected:'en', persistence:'idle'});
  let revision = 0, disposed = false;
  const set = (next: SelectionState) => {
    if (disposed) return;
    state = Object.freeze(next);
    onChange?.(state);
  };
  const showSettlement = (intent: SessionWrite, localRevision: number, saved: boolean) => {
    if (revision === localRevision && sessionWrites.get(port) === intent) {
      set({source:'explicit', selected:intent.locale, persistence:saved ? 'saved' : 'failed'});
    }
  };
  const ready = (async () => {
    if (carried) {
      // Do not show an older stored choice or make the remount wait for I/O.
      await Promise.resolve();
      if (!disposed && revision === 0) {
        onChange?.(state);
        if (state.persistence === 'saving') {
          void carried.completed.then(saved => showSettlement(carried, 0, saved));
        }
      }
      return;
    }
    let saved: unknown, readFailed = false;
    try { saved = await port.readPreferredLocale(); } catch { readFailed = true; }
    if (disposed || revision !== 0) return;
    if (isLocale(saved)) { set({source:'saved', selected:saved, persistence:'idle'}); return; }
    let system: UiLocale | null = null;
    try { system = detected(await port.getSystemLocale()); } catch { /* leave as fallback */ }
    if (!disposed && revision === 0) set({source:system ? 'system' : 'fallback', selected:system ?? 'en',
      persistence:'idle', ...(readFailed ? {readFailed:true} : {})});
  })();
  return {
    ready,
    state: () => state,
    select(locale: UiLocale) {
      if (disposed || !isLocale(locale)) return Promise.resolve(false);
      const current = ++revision;
      const preceding = sessionWrites.get(port)?.completed ?? Promise.resolve();
      const completed = preceding.then(() => port.writePreferredLocale(locale))
        .then(() => true, () => false);
      const intent: SessionWrite = {locale, completed, persistence:'saving'};
      sessionWrites.set(port, intent);
      const outcome = completed.then(saved => {
        intent.persistence = saved ? 'saved' : 'failed';
        showSettlement(intent, current, saved);
        return saved;
      });
      set({source:'explicit', selected:locale, persistence:'saving'});
      return outcome;
    },
    useForThisSession() {
      const intent = sessionWrites.get(port);
      if (disposed || state.persistence !== 'failed' || intent?.persistence !== 'failed'
          || intent.locale !== state.selected) return false;
      intent.persistence = 'session';
      set({...state, persistence:'session'});
      return true;
    },
    dispose() { disposed = true; },
  };
}
