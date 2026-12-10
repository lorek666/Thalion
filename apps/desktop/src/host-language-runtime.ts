import {
  createLanguagePreferencePort, openLanguageSelection,
  type LanguageSelection, type SelectionState, type VersionedLocaleSlot,
} from './i18n/LanguagePreferencePort.ts';

export interface DesktopLanguageDependencies {
  readonly settings: VersionedLocaleSlot;
  getSystemLocale(): Promise<string | null>;
}
export interface DesktopLanguageRuntime {
  mount(onChange?: (state: SelectionState) => void): LanguageSelection;
  dispose(): void;
}

/** Create at application bootstrap, outside any route or component.
 * This instance owns one settings session and at most one active UI.
 */
export function createDesktopLanguageRuntime(deps: DesktopLanguageDependencies): DesktopLanguageRuntime {
  const port = createLanguagePreferencePort(deps.settings, () => deps.getSystemLocale());
  let current: LanguageSelection | null = null;
  let closed = false;
  return {
    mount(onChange) {
      if (closed) throw new Error('Desktop language runtime is closed');
      current?.dispose();
      const controller = openLanguageSelection(port, onChange);
      const mounted = {
        ...controller,
        dispose() {
          controller.dispose();
          if (current === mounted) current = null;
        },
      };
      current = mounted;
      return mounted;
    },
    dispose() {
      closed = true;
      current?.dispose();
    },
  };
}
