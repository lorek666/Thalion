import { createDesktopLanguageRuntime } from './host-language-runtime.ts';
import { buildLocaleDisplay } from './locale-display.ts';
import type { VersionedLocaleSlot } from './i18n/LanguagePreferencePort.ts';

// Explicit candidate restriction: in-process settings only. Neither browser
// storage nor an implicit real-user profile is an authority for this scaffold.
export function createSessionSlot(): VersionedLocaleSlot {
  let raw: string | null = null;
  return {
    async read() { return raw; },
    async compareAndSwap(before, replacement) {
      if (raw !== before) return false;
      raw = replacement;
      return true;
    },
  };
}

// One owner per app process, never per React route or component render.
export const desktopRuntime = createDesktopLanguageRuntime({
  settings: createSessionSlot(),
  // An authoritative OS locale is not available to the ordinary host.
  async getSystemLocale() { return null; },
});
export const display = buildLocaleDisplay(async () => (await import('./i18n/locales/zh-CN.json')).default);
