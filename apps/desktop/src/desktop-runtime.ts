import { invoke } from '@tauri-apps/api/core';
import { createDesktopLanguageRuntime } from './host-language-runtime.ts';
import { buildLocaleDisplay } from './locale-display.ts';
import { nativeLanguageDependencies } from './native-preferences.ts';

export const desktopRuntime = createDesktopLanguageRuntime(nativeLanguageDependencies(invoke));
export const display = buildLocaleDisplay(async () => (await import('./i18n/locales/zh-CN.json')).default);
