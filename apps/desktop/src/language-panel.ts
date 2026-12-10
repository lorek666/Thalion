import type { SelectionState, UiLocale } from './i18n/LanguagePreferencePort.ts';
import type { MessageKey } from './locale-display.ts';

export type LanguagePanel = Readonly<{
  selected: UiLocale;
  visible: UiLocale;
  status: 'ready' | 'loading' | 'fallback';
  persistence: SelectionState['persistence'];
  source: SelectionState['source'] | 'pending';
  readFailed?: true;
}>;
export const initialLanguagePanel: LanguagePanel = Object.freeze({
  selected: 'en', visible: 'en', status: 'ready', persistence: 'idle', source: 'pending',
});

export function canContinueLanguagePanel(panel: LanguagePanel): boolean {
  return panel.source !== 'pending' && panel.status !== 'loading'
    && (panel.source !== 'explicit' || panel.persistence === 'saved' || panel.persistence === 'session');
}

export function canRetryLanguagePanel(panel: LanguagePanel): boolean {
  return panel.source === 'explicit' && panel.persistence === 'failed';
}

export function languagePanelNotice(panel: LanguagePanel): MessageKey | null {
  if (panel.persistence === 'failed') return 'errors.language.storage';
  if (panel.status === 'loading') return 'onboarding.language.loading';
  if (panel.persistence === 'saving') return 'onboarding.language.saving';
  if (panel.status === 'fallback') return 'onboarding.language.fallback';
  if (panel.persistence === 'session') return 'onboarding.language.sessionOnly';
  if (panel.readFailed) return 'errors.language.read';
  return null;
}

export function createLanguagePanelPresenter(
  loadChinese: () => Promise<boolean>,
  onUpdate: (value: LanguagePanel) => void,
) {
  let panel = initialLanguagePanel;
  let revision = 0;
  let disposed = false;
  function update(next: LanguagePanel) {
    panel = Object.freeze(next);
    onUpdate(panel);
  }
  return {
    apply(pick: SelectionState) {
      if (disposed) return;
      const known = { persistence: pick.persistence, source: pick.source,
        ...(pick.readFailed ? {readFailed: true as const} : {}) };
      const turn = ++revision;
      if (pick.selected === 'en') {
        update({ ...known, selected: 'en', visible: 'en', status: 'ready' });
        return;
      }
      update({ ...known, selected: 'zh-CN', visible: panel.visible,
        status: panel.visible === 'zh-CN' ? 'ready' : 'loading' });
      const settle = (loaded: boolean) => {
        if (disposed || turn !== revision) return;
        update({ ...known, selected: 'zh-CN', visible: loaded ? 'zh-CN' : 'en',
          status: loaded ? 'ready' : 'fallback' });
      };
      void Promise.resolve().then(loadChinese).then(settle, () => settle(false));
    },
    state: () => panel,
    dispose() { disposed = true; },
  };
}
