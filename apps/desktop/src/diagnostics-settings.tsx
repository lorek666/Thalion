import {useLayoutEffect, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {createDiagnosticsExport, initialDiagnostics} from './diagnostics-export.ts';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';

let pageNumber = 0;

function claimSettingsPage(): (() => void) | null {
  const page = new URL(window.location.href);
  page.hash = `diagnostics-settings-${++pageNumber}`;
  try {
    window.history.replaceState(window.history.state, '', page);
  } catch {
    return null;
  }
  return () => {
    if (window.location.hash !== page.hash) return;
    page.hash = '';
    window.history.replaceState(window.history.state, '', page);
  };
}

export function DiagnosticsSettings({locale, supported, back}: {locale: UiLocale; supported: boolean; back: () => void}) {
  const [view, setView] = useState(initialDiagnostics);
  const [available, setAvailable] = useState(false);
  const title = useRef<HTMLHeadingElement>(null);
  const save = useRef<HTMLButtonElement>(null);
  const control = useRef<ReturnType<typeof createDiagnosticsExport> | null>(null);
  const release = useRef<(() => void) | null>(null);
  const text = (key: MessageKey) => display.text(locale, key);

  useLayoutEffect(() => {
    title.current?.focus();
    if (!supported) return;
    const clear = claimSettingsPage();
    if (!clear) {
      setView({pending: false, notice: 'settings.diagnostics.unavailable'});
      return;
    }
    const controller = createDiagnosticsExport(invoke, setView);
    control.current = controller;
    setAvailable(true);
    release.current = () => {
      control.current = null;
      controller.dispose();
      clear();
      release.current = null;
    };
    return () => release.current?.();
  }, [supported]);
  useLayoutEffect(() => {
    if (!view.pending && view.notice && document.activeElement === document.body) save.current?.focus();
  }, [view]);

  return <section className="panel diagnostics-settings" aria-labelledby="diagnostics-title">
    <div className="content">
      <h1 id="diagnostics-title" tabIndex={-1} ref={title}>{text('settings.diagnostics.title')}</h1>
      <p>{text('settings.diagnostics.description')}</p>
      {supported && <p>{text('settings.diagnostics.destination')}</p>}
      <p id="diagnostics-status" role="status" className="notice">
        {!supported ? text('settings.diagnostics.unsupported') : view.notice ? text(view.notice) : ''}
      </p>
    </div>
    <footer className="actions">
      <button id="diagnostics-back" type="button" className="secondary" onClick={() => { release.current?.(); back(); }}>
        {text('common.actions.back')}
      </button>
      <button id="diagnostics-export" type="button" ref={save} aria-describedby="diagnostics-status"
        disabled={!supported || !available || view.pending} onClick={() => void control.current?.save()}>
        {text('settings.diagnostics.export')}
      </button>
    </footer>
  </section>;
}
