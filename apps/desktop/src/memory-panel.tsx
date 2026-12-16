import {useLayoutEffect, useReducer, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {createMemoryPanel, initialMemory, validMemory, type MemoryRow, type MemoryScope,
  type MemoryInboxChange, initialMemoryPanelInteraction,
  memoryPanelInteractionReducer} from './memory-controller.ts';

type MemoryProps = {locale: UiLocale; session: number; folderId: number};
type DialogProps = MemoryProps & {close: () => void; opener: HTMLButtonElement | null};

function MemoryDialog({locale, session, folderId, close, opener}: DialogProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const inboxInput = useRef<HTMLTextAreaElement>(null);
  const autoExtract = useRef<HTMLInputElement>(null);
  const keep = useRef<HTMLButtonElement>(null);
  const panel = useRef<ReturnType<typeof createMemoryPanel> | null>(null);
  const [view, setView] = useState(initialMemory);
  const [scope, setScope] = useState<MemoryScope>('workspace');
  const [content, setContent] = useState('');
  const [editing, setEditing] = useState<MemoryRow | null>(null);
  const [archivePrevious, setArchivePrevious] = useState(false);
  const canSave = validMemory(content) && (!archivePrevious || (editing !== null && content.trim() !== editing.content));
  const [interaction, dispatchInteraction] = useReducer(memoryPanelInteractionReducer, initialMemoryPanelInteraction);
  const {inboxEditing, inboxContent, removing} = interaction;
  const text = (key: MessageKey) => display.text(locale, key);
  useLayoutEffect(() => {
    const element = dialog.current;
    element?.showModal();
    heading.current?.focus();
    const controller = createMemoryPanel({session, folderId}, invoke, setView, true);
    panel.current = controller;
    queueMicrotask(() => void controller.load());
    return () => {
      controller.dispose();
      panel.current = null;
      element?.close();
      if (opener?.isConnected) opener.focus();
    };
  }, [session, folderId, opener]);
  useLayoutEffect(() => { if (editing) input.current?.focus(); }, [editing]);
  useLayoutEffect(() => { if (inboxEditing) inboxInput.current?.focus(); }, [inboxEditing]);
  useLayoutEffect(() => { if (removing) keep.current?.focus(); }, [removing]);
  useLayoutEffect(() => {
    if (view.busy || interaction.focusTarget === null) return;
    if (interaction.focusTarget === 'auto-extract') autoExtract.current?.focus();
    else if (interaction.focusTarget === 'inbox-input') inboxInput.current?.focus();
    else heading.current?.focus();
    dispatchInteraction({type: 'focus-complete', request: interaction.focusRequest});
  }, [interaction.focusRequest, interaction.focusTarget, view.busy]);

  function resetForm() {
    setEditing(null);
    setArchivePrevious(false);
    setContent('');
    setScope('workspace');
  }
  function changeInbox(change: MemoryInboxChange) {
    void panel.current?.changeInbox(change).then(changed => {
      if (!changed) return;
      dispatchInteraction({type: 'inbox-change-succeeded', change});
    });
  }

  return <dialog ref={dialog} className="task-dialog memory-dialog" aria-labelledby="memory-title"
    onCancel={event => {event.preventDefault(); if (!view.busy) close();}}>
    <header className="usage-heading">
      <h2 id="memory-title" tabIndex={-1} ref={heading}>{text('settings.memory.title')}</h2>
      <button id="memory-close" type="button" className="secondary" disabled={view.busy} onClick={close}>
        {text('settings.memory.close')}
      </button>
    </header>
    <p>{text('settings.memory.intro')}</p>
    {view.error && <p role="alert">{text(view.error)}</p>}
    <div role="status">{view.busy ? text('settings.memory.working') : view.updated ? text('settings.memory.updated') : null}</div>
    {view.rows === null && !view.busy && view.error && <button type="button" className="secondary"
      onClick={() => void panel.current?.load()}>{text('settings.memory.refresh')}</button>}
    {view.rows && <>
      <section aria-labelledby="memory-inbox-title">
        <h3 id="memory-inbox-title">{text('settings.memory.inbox.title')}</h3>
        <p>{text('settings.memory.inbox.intro')}</p>
        <label htmlFor="memory-auto-extract">
          <input id="memory-auto-extract" ref={autoExtract} type="checkbox" checked={view.autoExtractEnabled === true}
            disabled={view.busy || removing !== null} aria-describedby="memory-auto-hint memory-auto-scope"
            onChange={event => changeInbox({action: 'set_auto_extract', enabled: event.currentTarget.checked})}/>
          {text('settings.memory.inbox.toggle')}
        </label>
        <p id="memory-auto-hint">{text('settings.memory.inbox.toggleHint')}</p>
        <p id="memory-auto-scope">{text('settings.memory.inbox.scopeHint')}</p>
        {view.candidates?.length === 0 && <p id="memory-inbox-empty">{text('settings.memory.inbox.empty')}</p>}
        <ul className="memory-inbox-list">{view.candidates?.map(row => <li key={row.id} className="memory-inbox-row">
          <small>{text(row.scope === 'global' ? 'settings.memory.global' : 'settings.memory.workspace')}</small>
          {inboxEditing?.id === row.id ? <form onSubmit={event => {
            event.preventDefault();
            if (!view.busy && !removing && validMemory(inboxContent)) {
              changeInbox({action: 'confirm', id: row.id, expected: row.content, edited: inboxContent});
            }
          }}><fieldset disabled={view.busy || removing !== null}>
            <label htmlFor="memory-inbox-content">{text('settings.memory.content')}</label>
            <textarea id="memory-inbox-content" ref={inboxInput} rows={3} dir="auto" value={inboxContent}
              onChange={event => dispatchInteraction({type: 'edit-inbox-content', content: event.currentTarget.value})}/>
            <div className="actions">
              <button type="button" className="secondary" onClick={() => {
                dispatchInteraction({type: 'cancel-inbox-edit'}); heading.current?.focus();
              }}>{text('settings.memory.cancel')}</button>
              <button type="submit" data-inbox-save disabled={!validMemory(inboxContent)}>{text('settings.memory.inbox.confirm')}</button>
            </div>
          </fieldset></form> : <>
            <p className="chat-text" dir="auto">{row.content}</p>
            <div className="actions">
              <button type="button" data-inbox-confirm disabled={view.busy || removing !== null}
                onClick={() => changeInbox({action: 'confirm', id: row.id, expected: row.content, edited: null})}>{text('settings.memory.inbox.confirm')}</button>
              <button type="button" data-inbox-edit className="secondary" disabled={view.busy || removing !== null}
                onClick={() => {resetForm(); dispatchInteraction({type: 'edit-inbox', row});}}>{text('settings.memory.inbox.edit')}</button>
              <button type="button" data-inbox-dismiss className="secondary" disabled={view.busy || removing !== null}
                onClick={() => changeInbox({action: 'dismiss', id: row.id, expected: row.content})}>{text('settings.memory.inbox.dismiss')}</button>
            </div>
          </>}
        </li>)}</ul>
      </section>
      <h3>{text('settings.memory.inbox.saved')}</h3>
      <form onSubmit={event => {
        event.preventDefault();
        if (view.busy || removing || !canSave) return;
        void panel.current?.change(!editing ? {action: 'add', scope, content}
          : archivePrevious ? {action: 'replace', id: editing.id, expected: editing.content, content}
          : {action: 'edit', id: editing.id, content})
          .then(changed => { if (changed) {resetForm(); heading.current?.focus();} });
      }}>
        <fieldset disabled={view.busy || removing !== null}>
          <legend>{text(editing ? 'settings.memory.edit' : 'settings.memory.add')}</legend>
          <label htmlFor="memory-scope">{text('settings.memory.scope')}</label>
          <select id="memory-scope" value={editing?.scope ?? scope} disabled={editing !== null}
            onChange={event => setScope(event.currentTarget.value === 'global' ? 'global' : 'workspace')}>
            <option value="workspace">{text('settings.memory.workspace')}</option>
            <option value="global">{text('settings.memory.global')}</option>
          </select>
          <label htmlFor="memory-content">{text('settings.memory.content')}</label>
          <textarea id="memory-content" ref={input} rows={3} dir="auto" value={content}
            onChange={event => setContent(event.currentTarget.value)}/>
          {editing && <label htmlFor="archive-previous">
            <input id="archive-previous" type="checkbox" checked={archivePrevious}
              onChange={event => setArchivePrevious(event.currentTarget.checked)}/>
            {text('settings.memory.archivePrevious')}
          </label>}
          <div className="actions">
            {editing && <button type="button" className="secondary" onClick={resetForm}>{text('settings.memory.cancel')}</button>}
            <button id="memory-save" type="submit" disabled={!canSave}>
              {text(archivePrevious ? 'settings.memory.replace' : 'settings.memory.save')}
            </button>
          </div>
        </fieldset>
      </form>
      {view.rows.length === 0 && <p id="memory-empty">{text('settings.memory.empty')}</p>}
      <ul className="memory-list">{view.rows.map(row => <li key={row.id} className="memory-row">
        <small>{text(row.scope === 'global' ? 'settings.memory.global' : 'settings.memory.workspace')}</small>
        <p className="chat-text" dir="auto">{row.content}</p>
        {removing?.id === row.id ? <div>
          <p>{text('settings.memory.confirmDelete')}</p>
          <div className="actions">
            <button type="button" className="secondary" ref={keep} disabled={view.busy} onClick={() => {
              dispatchInteraction({type: 'cancel-remove'});
              heading.current?.focus();
            }}>{text('settings.memory.keep')}</button>
            <button type="button" data-memory-confirm disabled={view.busy} onClick={() => {
              void panel.current?.change({action: 'delete', id: row.id}).then(changed => {
                if (changed) {dispatchInteraction({type: 'cancel-remove'}); heading.current?.focus();}
              });
            }}>{text('settings.memory.delete')}</button>
          </div>
        </div> : <div className="actions">
          <button type="button" data-memory-edit className="secondary" disabled={view.busy || removing !== null}
            onClick={() => {dispatchInteraction({type: 'cancel-inbox-edit'}); setEditing(row); setArchivePrevious(false); setContent(row.content);}}>{text('settings.memory.edit')}</button>
          <button type="button" data-memory-delete className="secondary" disabled={view.busy || removing !== null}
            onClick={() => {resetForm(); dispatchInteraction({type: 'begin-remove', row});}}>{text('settings.memory.delete')}</button>
        </div>}
      </li>)}</ul>
    </>}
  </dialog>;
}

export function MemoryButton({disabled, ...props}: MemoryProps & {disabled: boolean}) {
  const opener = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  return <>
    <button id="memory-open" type="button" className="secondary" ref={opener} disabled={disabled}
      aria-haspopup="dialog" onClick={() => setOpen(true)}>{display.text(props.locale, 'settings.memory.open')}</button>
    {open && <MemoryDialog {...props} opener={opener.current} close={() => setOpen(false)}/>}
  </>;
}
