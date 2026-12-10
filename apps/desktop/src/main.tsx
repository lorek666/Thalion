import React, { useLayoutEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import type { LanguageSelection, UiLocale } from './i18n/LanguagePreferencePort.ts';
import type { MessageKey } from './locale-display.ts';
import { desktopRuntime, display } from './desktop-runtime.ts';
import { canContinueLanguagePanel, canRetryLanguagePanel, createLanguagePanelPresenter, initialLanguagePanel, languagePanelNotice, type LanguagePanel } from './language-panel.ts';
import './shell.css';

function useLanguageSelection() {
  const current = useRef<{
    selection: LanguageSelection;
    presenter: ReturnType<typeof createLanguagePanelPresenter>;
  } | null>(null);
  const [view, setView] = useState<LanguagePanel>(initialLanguagePanel);
  // Wire the controller before the first painted radio can be operated.
  // Reading the preference and saving explicit choices remain asynchronous.
  useLayoutEffect(() => {
    const presenter = createLanguagePanelPresenter(display.loadChinese, setView);
    const selection = desktopRuntime.mount(presenter.apply);
    current.current = { selection, presenter };
    return () => { presenter.dispose(); selection.dispose(); current.current = null; };
  }, []);
  const choose = (locale: UiLocale, reselect: boolean) => {
    const choice = current.current?.selection;
    if (choice && (reselect || choice.state().selected !== locale)) void choice.select(locale);
  };
  const continueIfReady = (complete: (panel: LanguagePanel) => void) => {
    // Read the latest synchronous presenter state, not the last React render.
    const panel = current.current?.presenter.state();
    if (panel && canContinueLanguagePanel(panel)) complete(panel);
  };
  const recover = (mode: 'retry' | 'session', focus: (locale: UiLocale) => void) => {
    const active = current.current;
    const panel = active?.presenter.state();
    if (!active || !panel || !canRetryLanguagePanel(panel)) return;
    focus(panel.selected);
    if (mode === 'session') active.selection.useForThisSession();
    else void active.selection.select(panel.selected);
  };
  return { view, choose, continueIfReady, recover };
}

function LanguageStep({ language, complete, prior }: {
  language: ReturnType<typeof useLanguageSelection>;
  complete: (pick: LanguagePanel) => void; prior: UiLocale | null;
}) {
  const { view, choose, continueIfReady, recover } = language;
  const en = useRef<HTMLInputElement>(null), zh = useRef<HTMLInputElement>(null);
  const focusChoice = (locale: UiLocale) => (locale === 'en' ? en : zh).current?.focus();
  const text = (key: MessageKey) => display.text(view.visible, key);
  useLayoutEffect(() => {
    document.documentElement.lang = view.visible;
    document.title = display.text(view.visible, 'common.app.name');
  }, [view.visible]);
  useLayoutEffect(() => { if (prior) (prior === 'en' ? en : zh).current?.focus(); }, [prior]);
  const hint = languagePanelNotice(view);

  return <section className="panel" id="language-panel" aria-labelledby="title">
    <div className="content">
      <h1 id="title">{text('onboarding.language.title')}</h1>
      <p>{text('onboarding.language.description')}</p>
      <fieldset>
        <legend>{text('settings.language.title')}</legend>
        <div className="options">
          {(['zh-CN', 'en'] as const).map(locale => {
            const other = locale === 'en';
            const id = other ? 'option-en' : 'option-zh';
            return <div key={locale} className="option">
              <input id={id} type="radio" name="language" value={locale} ref={other ? en : zh}
                checked={view.selected === locale} onChange={() => choose(locale, false)}
                onClick={() => choose(locale, true)} />
              <label htmlFor={id}><span className="dot" aria-hidden="true" />
                <span>{text(other ? 'common.language.english' : 'common.language.chinese')}</span>
              </label>
            </div>;
          })}
        </div>
      </fieldset>
      <p id="language-status" className="notice" role="status" aria-live="polite">{hint ? text(hint) : ''}</p>
      {canRetryLanguagePanel(view) && (
        <div className="recovery">
          <button type="button" id="retry-language-save" className="secondary" aria-describedby="language-status"
            onClick={() => recover('retry', focusChoice)}>{text('onboarding.language.retrySave')}</button>
          <button type="button" id="use-session-language" className="secondary" aria-describedby="language-status"
            onClick={() => recover('session', focusChoice)}>{text('onboarding.language.useSession')}</button>
        </div>
      )}
      <p className="boundary">{text('onboarding.language.systemDefault')}</p>
    </div>
    <footer className="actions"><button type="button" id="continue" disabled={!canContinueLanguagePanel(view)}
      onClick={() => continueIfReady(complete)}>{text('common.actions.continue')}</button></footer>
  </section>;
}

function App() {
  const language = useLanguageSelection();
  const [completed, setCompleted] = useState<LanguagePanel | null>(null);
  const last = useRef<UiLocale | null>(null);
  const title = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => { if (completed) title.current?.focus(); }, [completed]);
  const text = (key: MessageKey) => display.text(completed?.visible ?? 'en', key);
  return <main className="shell">
    {completed
      ? <section className="panel" id="done-panel" aria-labelledby="done-title">
          <div className="content">
            <h1 id="done-title" ref={title} tabIndex={-1}>{text('onboarding.language.completeTitle')}</h1>
            <p>{text('onboarding.language.completeDescription')}</p>
          </div>
          <footer className="actions">
            <button type="button" id="back" className="secondary" onClick={() => setCompleted(null)}>
              {text('common.actions.back')}
            </button>
          </footer>
        </section>
      : <LanguageStep language={language} prior={last.current} complete={pick => { last.current = pick.selected; setCompleted(pick); }} />}
  </main>;
}

const entry = document.getElementById('root');
if (entry) void display.ready.then(() => createRoot(entry).render(<React.StrictMode><App /></React.StrictMode>));
