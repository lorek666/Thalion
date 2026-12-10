import type { DesktopLanguageDependencies } from './host-language-runtime.ts';
import { isLocale, type UiLocale } from './i18n/LanguagePreferencePort.ts';

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

const encode = (locale: UiLocale) => JSON.stringify({version: 1, locale});
function canonicalLocale(raw: string): UiLocale {
  if (raw === encode('en')) return 'en';
  if (raw === encode('zh-CN')) return 'zh-CN';
  throw new Error('unsupported-language-record');
}

export function nativeLanguageDependencies(invoke: Invoke): DesktopLanguageDependencies {
  return {
    async getSystemLocale() {
      const locale = await invoke('system_ui_language');
      return isLocale(locale) ? locale : null;
    },
    settings: {
      async read() {
        const data = await invoke('read_ui_language');
        if (data !== null && typeof data === 'object' && 'kind' in data) {
          const count = Object.keys(data).length;
          if (count === 1 && data.kind === 'missing') return null;
          if (count === 2 && data.kind === 'present' && 'locale' in data && isLocale(data.locale)) {
            return encode(data.locale);
          }
        }
        throw new Error('unsupported-language-record');
      },
      async compareAndSwap(before, replacement) {
        const stored = await invoke('set_ui_language', {
          expected: before === null ? null : canonicalLocale(before),
          replacement: canonicalLocale(replacement),
        });
        if (typeof stored !== 'boolean') throw new Error('invalid-language-receipt');
        return stored;
      },
    },
  };
}
