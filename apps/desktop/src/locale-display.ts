import { createInstance } from 'i18next';
import english from './i18n/locales/en.json' with { type: 'json' };
import type { UiLocale } from './i18n/LanguagePreferencePort.ts';

export type MessageKey = keyof typeof english;
export type Catalog = Record<MessageKey, string>;
const keys = Object.keys(english) as MessageKey[];

export function isMessageKey(value: string): value is MessageKey {
  return Object.hasOwn(english, value);
}

function interpolations(text: string): string[] | null {
  const expressions: string[] = [];
  let start: number | undefined;
  for (const delimiter of text.matchAll(/\{\{|\}\}/gu)) {
    if (delimiter[0] === '{{') {
      if (start !== undefined) return null;
      start = delimiter.index + 2;
    } else {
      if (start === undefined) return null;
      const expression = text.slice(start, delimiter.index).trim();
      if (!expression) return null;
      expressions.push(expression);
      start = undefined;
    }
  }
  return start === undefined ? expressions.sort() : null;
}

export function sameInterpolations(source: string, translation: string): boolean {
  const expected = interpolations(source);
  const actual = interpolations(translation);
  return expected !== null && actual !== null && expected.length === actual.length
    && expected.every((expression, index) => expression === actual[index]);
}

export function isCompleteCatalog(candidate: unknown): candidate is Catalog {
  if (typeof candidate !== 'object' || candidate === null || Array.isArray(candidate)) return false;
  if (Object.keys(candidate).length !== keys.length) return false;
  const record = candidate as Record<string, unknown>;
  return keys.every(key => {
    const value = record[key];
    return Object.hasOwn(record, key) && typeof value === 'string' && value.trim() !== ''
      && sameInterpolations(english[key], value);
  });
}

export function buildLocaleDisplay(loadChinese: () => Promise<unknown>) {
  const i18n = createInstance();
  const ready = i18n.init({
    lng: 'en', fallbackLng: 'en', initAsync: false, keySeparator: false,
    resources: { en: { translation: english } },
    interpolation: { escapeValue: false },
  });
  let pending: Promise<boolean> | undefined;
  return {
    ready,
    text(locale: UiLocale, key: MessageKey, values: Record<string,string | number> = {}): string {
      return String(i18n.getFixedT(locale)(key,values));
    },
    loadChinese(): Promise<boolean> {
      if (pending) return pending;
      pending = ready.then(loadChinese).then(catalog => {
        if (!isCompleteCatalog(catalog)) return false;
        i18n.addResourceBundle('zh-CN', 'translation', catalog);
        return true;
      }).catch(() => false);
      void pending.then(loaded => { if (!loaded) pending = undefined; });
      return pending;
    },
  };
}
