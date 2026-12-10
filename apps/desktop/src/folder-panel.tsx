import {useLayoutEffect, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import {createFolderPicker, initialFolder} from './folder-picker.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';

export function FolderStep({locale,session,back}: {locale: UiLocale; session: number; back: () => void}) {
  const [view,setView] = useState(initialFolder);
  const picker = useRef<ReturnType<typeof createFolderPicker> | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    heading.current?.focus();
    const controller = createFolderPicker(session,invoke,setView);
    picker.current = controller;
    return () => { controller.dispose(); picker.current = null; };
  }, [session]);
  const text = (key: MessageKey) => display.text(locale,key);
  return <section className="panel folder-panel" aria-labelledby="folder-title">
    <div className="content">
      <h1 id="folder-title" tabIndex={-1} ref={heading}>{text('onboarding.folder.title')}</h1>
      <p>{text('onboarding.folder.scope')}</p>
      {view.folder && <p className="folder-choice"><bdi>{view.folder.displayPath}</bdi></p>}
      <p role="status" className="notice">{view.pending ? text('onboarding.folder.waiting') : view.message ? text(view.message) : ''}</p>
      {view.error && <p role="alert">{text(view.error)}</p>}
    </div>
    <footer className="actions">
      <button id="folder-back" type="button" className="secondary" onClick={() => { picker.current?.leave(); back(); }}>
        {text('common.actions.back')}
      </button>
      <button id="folder-pick" type="button" disabled={view.pending} onClick={() => void picker.current?.choose()}>
        {text(view.folder ? 'onboarding.folder.replace' : 'onboarding.folder.pick')}
      </button>
    </footer>
  </section>;
}
