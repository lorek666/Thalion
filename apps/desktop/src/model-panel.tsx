import {useLayoutEffect, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import {isMessageKey, type MessageKey} from './locale-display.ts';
import {createModelSetup, initialModelView} from './model-setup.ts';
import {checkKinds} from './model-wire.ts';
import {FolderStep} from './folder-panel.tsx';

export function ModelStep({locale, back}: {locale: UiLocale; back: () => void}) {
  const [view, setView] = useState(initialModelView);
  const [folderSession,setFolderSession] = useState<number | null>(null);
  const editor = useRef<ReturnType<typeof createModelSetup> | null>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const keyField = useRef<HTMLInputElement>(null);
  const savedTitle = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    const controller = createModelSetup(invoke, setView);
    editor.current = controller;
    void controller.open();
    return () => { controller.dispose(); editor.current = null; };
  }, []);
  useLayoutEffect(() => {
    if (view.stage === 'saved') savedTitle.current?.focus();
  }, [view.stage]);

  const text = (key: MessageKey) => display.text(locale, key);
  const presetLabel = (id: string) => {
    const key = `onboarding.preset.${id}`;
    return isMessageKey(key) ? text(key) : id;
  };
  const {stage, checks} = view;
  const entry = !['opening','unavailable','saved'].includes(stage);
  const connected = ['models','checking','review','saving'].includes(stage);
  const saving = stage === 'saving';
  const custom = view.presets.find(preset => preset.id === view.preset)?.custom_endpoint;

  useLayoutEffect(() => {
    if (folderSession === null) title.current?.focus();
  }, [folderSession]);
  if (folderSession !== null) {
    return <FolderStep locale={locale} session={folderSession} back={() => {
      setFolderSession(null);
      void editor.current?.open();
    }} />;
  }

  return <section className="panel model-panel" aria-labelledby="done-title">
    <div className="content">
      <h1 id="done-title" ref={title} tabIndex={-1}>{text('onboarding.model.title')}</h1>
      {stage === 'opening' && <p role="status">{text('onboarding.model.opening')}</p>}
      {entry && <>
        <fieldset className="connection-fields" disabled={saving}>
          <legend>{text('onboarding.model.connection')}</legend>
          <label htmlFor="model-service">{text('onboarding.model.service')}</label>
          <select id="model-service" value={view.preset}
            onChange={event => editor.current?.service(event.currentTarget.value)}>
            {view.presets.map(preset => <option key={preset.id} value={preset.id}>{presetLabel(preset.id)}</option>)}
          </select>
          {custom && <>
            <p id="relay-disclosure" className="disclosure">{text('onboarding.model.disclosure')}</p>
            <label htmlFor="model-address">{text('onboarding.model.address')}</label>
            <input id="model-address" type="url" autoComplete="off" spellCheck={false} maxLength={2048} value={view.address}
              onChange={event => editor.current?.address(event.currentTarget.value)} />
          </>}
          <label htmlFor="model-key">{text('onboarding.model.key')}</label>
          <input key={JSON.stringify([view.preset,view.address])} id="model-key" ref={keyField}
            type="password" autoComplete="off" spellCheck={false} aria-describedby="key-hint"
            onChange={() => editor.current?.keyChanged()} />
          <p id="key-hint" className="boundary">{text(view.reuse ? 'onboarding.model.reuse' : 'onboarding.model.keyHint')}</p>
          {view.lost && <p role="status">{text('onboarding.model.lost')}</p>}
          {view.reuse && stage === 'entry' && view.model &&
            <p>{text('onboarding.model.savedModel')} <bdi>{view.model}</bdi></p>}
          <button type="button" className="secondary" id="model-discover" disabled={stage === 'discovering'}
            onClick={() => void editor.current?.discover(keyField.current?.value ?? '')}>
            {text(stage === 'discovering' ? 'onboarding.model.discovering' : 'onboarding.model.discover')}
          </button>
        </fieldset>
        {connected && <>
          <p className="connected" role="status"><span aria-hidden="true">✓ </span>{text('onboarding.model.connected')}</p>
          <fieldset className="connection-fields" disabled={saving}>
            <legend>{text('onboarding.model.choose')}</legend>
            <label htmlFor="model-search">{text('onboarding.model.search')}</label>
            <input id="model-search" type="search" autoComplete="off" value={view.query} maxLength={512}
              onChange={event => void editor.current?.search(event.currentTarget.value)} />
            {view.partial && <p className="boundary">{text('onboarding.model.partial')}</p>}
            <ul className="suggestions" aria-label={text('onboarding.model.suggestions')}>
              {view.suggestions.map(model => <li key={model}><button type="button" className="secondary"
                aria-pressed={view.model === model} onClick={() => editor.current?.pick(model)}><bdi>{model}</bdi></button></li>)}
            </ul>
            {!view.suggestions.length && <p className="boundary">{text('onboarding.model.noSuggestions')}</p>}
            <label htmlFor="model-id">{text('onboarding.model.modelId')}</label>
            <input id="model-id" value={view.model} spellCheck={false} maxLength={512} autoComplete="off"
              onChange={event => editor.current?.pick(event.currentTarget.value)} />
            <p className="boundary">{text('onboarding.model.checkHint')}</p>
            <button type="button" className="secondary" id="model-check" disabled={stage === 'checking'}
              onClick={() => void editor.current?.check(stage === 'review')}>
              {text(stage === 'checking' ? 'onboarding.model.checking' : stage === 'review' ? 'onboarding.model.retest' : 'onboarding.model.check')}
            </button>
          </fieldset>
        </>}
        {checks && <section className="check-results" aria-labelledby="checks-title" aria-live="polite">
          <h2 id="checks-title">{text('onboarding.model.results')}</h2>
          <dl>{checkKinds.map((kind, index) => <div key={kind}>
            <dt>{text(`onboarding.feature.${kind}`)}</dt>
            <dd>{text(checks[index] ? 'onboarding.model.supported' : `onboarding.fallback.${kind}`)}</dd>
          </div>)}</dl>
        </section>}
      </>}
      {stage === 'saved' && <section aria-labelledby="model-saved">
        <h2 id="model-saved" tabIndex={-1} ref={savedTitle}>{text('onboarding.model.saved')}</h2>
        <p>{presetLabel(view.preset)} · <bdi>{view.model}</bdi></p>
        {view.retained && <p role="status">{text('onboarding.model.retained')}</p>}
      </section>}
      {view.error && <p id="model-error" role="alert">{text(view.error)}</p>}
    </div>
    <footer className="actions">
      <button type="button" id="back" className="secondary" disabled={saving} onClick={back}>{text('common.actions.back')}</button>
      {(stage === 'review' || saving) && <button type="button" id="model-save" disabled={saving}
        onClick={() => void editor.current?.save()}>{text(saving ? 'onboarding.model.saving' : 'onboarding.model.save')}</button>}
      {(stage === 'unavailable' || stage === 'saved') && <button type="button" id="model-reopen" className={stage === 'saved' ? 'secondary' : undefined}
        onClick={() => { title.current?.focus(); void editor.current?.open(); }}>{text('onboarding.model.reopen')}</button>}
      {stage === 'saved' && <button type="button" id="folder-next"
        onClick={() => setFolderSession(editor.current?.confirmedSession() ?? null)}>{text('onboarding.folder.next')}</button>}
    </footer>
  </section>;
}
