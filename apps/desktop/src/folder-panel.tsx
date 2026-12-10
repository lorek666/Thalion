import {useLayoutEffect, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import {createFolderPicker, initialFolder} from './folder-picker.ts';
import {ConversationPanel} from './conversation-panel.tsx';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';

export function FolderStep({locale,session,back}: {locale: UiLocale; session: number; back: () => void}) {
  const [view,setView] = useState(initialFolder);
  const picker = useRef<ReturnType<typeof createFolderPicker> | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    const controller = createFolderPicker(session,invoke,setView);
    picker.current = controller;
    return () => { controller.dispose(); picker.current = null; };
  }, [session]);
  useLayoutEffect(() => {if (!view.folder) heading.current?.focus();},[view.folder]);
  const settings = () => { picker.current?.leave(); back(); };
  if (view.folder) return <ConversationPanel key={view.folder.id} locale={locale} session={session} folder={view.folder}
    leaving={view.pending} leaveError={view.error} back={() => void picker.current?.release()} settings={settings}/>;
  const text = (key: MessageKey) => display.text(locale,key);
  return <section className="panel folder-panel" aria-labelledby="folder-title">
    <div className="content">
      <h1 id="folder-title" tabIndex={-1} ref={heading}>{text('onboarding.folder.title')}</h1>
      <p>{text('onboarding.folder.scope')}</p>
      <p role="status" className="notice">{view.pending ? text('onboarding.folder.waiting') : view.message ? text(view.message) : ''}</p>
      {view.error && <p role="alert">{text(view.error)}</p>}
    </div>
    <footer className="actions">
      <button id="folder-back" type="button" className="secondary" onClick={settings}>
        {text('common.actions.back')}
      </button>
      <button id="folder-pick" type="button" disabled={view.pending} onClick={() => void picker.current?.choose()}>
        {text('onboarding.folder.pick')}
      </button>
    </footer>
  </section>;
}
