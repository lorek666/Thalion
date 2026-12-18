import {useLayoutEffect,useRef,useState} from 'react';
import {Channel,invoke} from '@tauri-apps/api/core';
import {createConversation,initialConversation,undoable} from './conversation.ts';
import {display} from './desktop-runtime.ts';
import {DiagnosticsSettings} from './diagnostics-settings.tsx';
import type {FolderView} from './folder-picker.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {MemoryButton} from './memory-panel.tsx';
import {McpStoreButton} from './mcp-store-panel.tsx';
import {JobsButton} from './jobs-panel.tsx';
import {Decision,Moves,TaskReport,UsageReport} from './task-report.tsx';
import {UsageButton} from './usage-panel.tsx';

const toolsExamples = [
  ['onboarding.chat.sort','onboarding.chat.sortPrompt'],['onboarding.chat.overview','onboarding.chat.overviewPrompt'],
  ['onboarding.chat.plan','onboarding.chat.planPrompt'],
] as const;
const chatExamples = ['onboarding.chat.manualSort','onboarding.chat.manualNames','onboarding.chat.manualCheck'] as const;

type Props = {locale:UiLocale;session:number;folder:NonNullable<FolderView['folder']>;leaving:boolean;
  leaveError:MessageKey | null;back:()=>void;settings:()=>void};

export function ConversationPanel({locale,session,folder,leaving,leaveError,back,settings}:Props) {
  const [view,setView] = useState(initialConversation);
  const [draft,setDraft] = useState('');
  const [confirmLeave,setConfirmLeave] = useState(false);
  const [showDiagnostics, setShowDiagnostics] = useState(false);
  const controller = useRef<ReturnType<typeof createConversation> | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const log = useRef<HTMLDivElement>(null);
  const diagnosticsButton = useRef<HTMLButtonElement>(null);
  const returnFromDiagnostics = useRef(false);
  useLayoutEffect(() => {
    heading.current?.focus();
    const chat = createConversation({locale,session,folderId:folder.id},invoke,receive => new Channel<unknown>(receive),setView);
    controller.current = chat;
    return () => {chat.dispose();controller.current = null;};
  },[locale,session,folder.id]);
  useLayoutEffect(() => {
    if (view.turns.length) log.current?.lastElementChild?.querySelector<HTMLElement>('.task-outcome,[role="alert"]')?.focus();
  },[view.turns.length]);
  useLayoutEffect(() => {
    if (!showDiagnostics && returnFromDiagnostics.current) {
      returnFromDiagnostics.current = false;
      diagnosticsButton.current?.focus();
    }
  }, [showDiagnostics]);
  const text = (key:MessageKey) => display.text(locale,key);
  const busy = leaving || view.pending !== null || view.undoing !== null;
  const review = view.pending?.review;
  const issue = leaveError ?? view.error;
  const examples = folder.toolsAvailable ? toolsExamples : chatExamples.map(key => [key,key] as const);
  const answer = (approve:boolean) => {if (review) void controller.current?.answer(review.key,approve);};
  return <><section className="panel conversation-panel" aria-labelledby="chat-title" hidden={showDiagnostics}>
    <header><h1 id="chat-title" ref={heading} tabIndex={-1}>{text('onboarding.chat.title')}</h1>
      <p className="folder-choice"><bdi>{folder.displayPath}</bdi></p>
      <p className="boundary">{text(folder.toolsAvailable ? 'onboarding.chat.scope' : 'onboarding.chat.textOnly')}</p></header>
    {!view.pending && !view.turns.length && <fieldset className="chat-examples" disabled={busy}>
      <legend>{text('onboarding.chat.examples')}</legend>
      {examples.map(([label,prompt]) => <button type="button" className="secondary" key={label}
        onClick={() => void controller.current?.send(text(prompt))}>{text(label)}</button>)}
    </fieldset>}
    <div ref={log} className="chat-history">{view.turns.map((turn,index) =>
      <TaskReport key={index} turn={turn} locale={locale} busy={busy} undo={task => void controller.current?.undo(task)}/>)}</div>
    {view.pending && <article className="pending-task">
      <h3>{text('onboarding.chat.you')}</h3><p className="chat-text" dir="auto">{view.pending.message}</p>
      <p role="status">{text(view.pending.stopping ? 'onboarding.chat.stopping' : 'onboarding.chat.running')}</p>
      {view.pending.text && <p className="chat-text" dir="auto">{view.pending.text}</p>}
      {view.pending.meter.length > 0 && <UsageReport locale={locale} rows={view.pending.meter}/>}
      <button id="stop-task" type="button" className="secondary" disabled={view.pending.stopping}
        onClick={() => void controller.current?.stop()}>{text('onboarding.chat.stop')}</button>
    </article>}
    {issue && <p role="alert">{text(issue)}</p>}
    {view.notice && !issue && <p id="memory-receipt" role="status">{text(view.notice)}</p>}
    <form onSubmit={event => {event.preventDefault(); if (!busy) void controller.current?.send(draft).then(ok => {if (ok) setDraft('');});}}>
      <label htmlFor="chat-message">{text('onboarding.chat.message')}</label>
      <textarea id="chat-message" rows={3} disabled={busy} value={draft} onChange={event => setDraft(event.currentTarget.value)}/>
      <div className="actions"><button id="chat-send" type="submit" disabled={busy || !draft.trim()}>{text('onboarding.chat.send')}</button></div>
    </form>
    <footer className="actions"><button id="chat-back" type="button" className="secondary" disabled={busy}
      onClick={() => {if (view.turns.some(undoable)) setConfirmLeave(true); else back();}}>{text('onboarding.chat.back')}</button>
      <UsageButton locale={locale} disabled={busy || confirmLeave}/>
      <MemoryButton locale={locale} session={session} folderId={folder.id} disabled={busy || confirmLeave}/>
      <McpStoreButton locale={locale} disabled={busy || confirmLeave}/>
      <JobsButton locale={locale} disabled={leaving || confirmLeave}/>
      <button id="chat-diagnostics" type="button" className="secondary" disabled={busy || confirmLeave} ref={diagnosticsButton}
        onClick={() => setShowDiagnostics(true)}>{text('settings.diagnostics.title')}</button>
      {leaveError && <button type="button" className="secondary" disabled={busy} onClick={settings}>{text('onboarding.chat.reconfigure')}</button>}
    </footer>
    {review && <Decision key={review.key.ticket} title={text('onboarding.chat.review')} cancel={() => answer(false)}>
      <p>{text('onboarding.chat.reviewScope')}</p><Moves items={review.moves} locale={locale}/>
      <div className="actions"><button id="refuse-moves" type="button" data-default className="secondary" onClick={() => answer(false)}>{text('onboarding.chat.refuse')}</button>
        <button id="approve-moves" type="button" onClick={() => answer(true)}>{text('onboarding.chat.approve')}</button></div>
      <button type="button" className="secondary" onClick={() => void controller.current?.stop()}>{text('onboarding.chat.stop')}</button>
    </Decision>}
    {confirmLeave && <Decision title={text('onboarding.chat.leaveTitle')} cancel={() => setConfirmLeave(false)}>
      <p>{text('onboarding.chat.leaveHint')}</p><div className="actions">
        <button type="button" data-default className="secondary" onClick={() => setConfirmLeave(false)}>{text('onboarding.chat.stay')}</button>
        <button type="button" onClick={() => {setConfirmLeave(false);back();}}>{text('onboarding.chat.leave')}</button></div>
    </Decision>}
  </section>{showDiagnostics && <DiagnosticsSettings locale={locale} supported={folder.diagnosticsAvailable} back={() => {
    returnFromDiagnostics.current = true;
    setShowDiagnostics(false);
  }}/>}</>;
}
