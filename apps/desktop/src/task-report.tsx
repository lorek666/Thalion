import {useLayoutEffect,useRef,type ReactNode} from 'react';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {display} from './desktop-runtime.ts';
import {usageFields,type Meter,type Move,type TaskReply} from './conversation-wire.ts';
import {undoable,type Turn} from './conversation.ts';

export function Moves({locale,items}:{locale:UiLocale;items:Move[]}) {
  return <ol className="move-list">{items.map((move,index) => <li key={index}>
    <span className="sr-only">{display.text(locale,'onboarding.chat.from')}</span><bdi>{move.from}</bdi>
    <span className="move-arrow" aria-hidden="true">→</span>
    <span className="sr-only">{display.text(locale,'onboarding.chat.to')}</span><bdi>{move.to}</bdi>
  </li>)}</ol>;
}

export function Decision({title,children,cancel}:{title:string;children:ReactNode;cancel:()=>void}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const element = dialog.current;
    const previous = document.activeElement;
    element?.showModal();
    element?.querySelector<HTMLButtonElement>('[data-default]')?.focus();
    return () => {
      element?.close();
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  },[]);
  return <dialog ref={dialog} className="task-dialog" aria-labelledby="decision-title"
    onCancel={event => {event.preventDefault();cancel();}}>
    <h2 id="decision-title">{title}</h2>{children}
  </dialog>;
}

export function UsageReport({locale,rows}:{locale:UiLocale;rows:Meter[]}) {
  const number = new Intl.NumberFormat(locale);
  const text = (key:MessageKey) => display.text(locale,key);
  return <details className="usage-report"><summary>{text('onboarding.chat.usage')}</summary>
    {!rows.length && <p>{text('onboarding.chat.noUsage')}</p>}
    {rows.map((row,index) => <div key={index}>
      <h4>{display.text(locale,'onboarding.chat.step',{step:number.format(row.step)})}</h4>
      {!usageFields.some(field => row.usage[field] !== undefined) && <p>{text('onboarding.chat.noUsage')}</p>}
      <dl>{usageFields.flatMap(field => {
        const amount = row.usage[field];
        return amount === undefined ? [] : [<div key={field}><dt>{text(`onboarding.chat.${field}`)}</dt><dd>{number.format(BigInt(amount))}</dd></div>];
      })}
      {row.estimated_input !== null && <div><dt>{text('onboarding.chat.estimated')}</dt><dd>{number.format(BigInt(row.estimated_input))}</dd></div>}</dl>
    </div>)}
  </details>;
}

const outcome:Record<TaskReply['outcome'],MessageKey> = {completed:'onboarding.chat.completed',limit_reached:'onboarding.chat.limit',
  cancelled:'onboarding.chat.cancelled',truncated:'onboarding.chat.truncated',error:'onboarding.chat.failed'};
const providerHints:Partial<Record<string,MessageKey>> = {bad_url:'errors.model.address',invalid_key:'errors.model.invalidKey',
  insufficient_balance:'errors.model.balance',rate_limited:'errors.model.rateLimit',timeout:'errors.model.timeout',
  network:'errors.model.network',context_overflow:'onboarding.chat.limit',unsupported:'errors.model.model'};

export function TaskReport({turn,locale,busy,undo}:{turn:Turn;locale:UiLocale;busy:boolean;undo:(task:string)=>void}) {
  const {reply} = turn;
  const text = (key:MessageKey) => display.text(locale,key);
  const hint = reply?.outcome === 'error' && reply.detail ? providerHints[reply.detail] : null;
  return <article className="task-report">
    <h3>{text('onboarding.chat.you')}</h3><p className="chat-text" dir="auto">{turn.message}</p>
    {turn.error && <p role="alert" tabIndex={-1}>{text(turn.error)}</p>}
    {reply && <>
      {reply.answers.length > 0 && <><h3>{text('onboarding.chat.assistant')}</h3>
        {reply.answers.map((answer,index) => <p key={index} className="chat-text" dir="auto">{answer}</p>)}</>}
      <h3 className="task-outcome" tabIndex={-1}>{text(outcome[reply.outcome])}</h3>
      {hint && <p>{text(hint)}</p>}
      {reply.moves_not_approved && <p>{text('onboarding.chat.denied')}</p>}
      {reply.needs_inspection && <p role="alert">{text('onboarding.chat.inspect')}</p>}
      {reply.project_truncated && <p role="status">{text('onboarding.chat.projectTruncated')}</p>}
      {reply.moves.length > 0 && <><h4>{text('onboarding.chat.changes')}</h4><Moves locale={locale} items={reply.moves}/></>}
      {turn.undo && <div role="status"><p>{display.text(locale,'onboarding.chat.restored',{amount:new Intl.NumberFormat(locale).format(turn.undo.files_restored)})}</p>
        {turn.undo.conflicts.length > 0 && <><p>{text('onboarding.chat.conflicts')}</p><ul>{turn.undo.conflicts.map((path,index) =>
          <li key={index}><bdi>{path ?? text('onboarding.chat.unknownPath')}</bdi></li>)}</ul></>}</div>}
      {undoable(turn) && <button type="button" className="secondary undo-moves" disabled={busy}
        onClick={() => undo(reply.task)}>{text(turn.undo ? 'onboarding.chat.retryUndo' : 'onboarding.chat.undo')}</button>}
      <UsageReport locale={locale} rows={reply.meter}/>
      {!reply.telemetry_saved && <p>{text('onboarding.chat.storage')}</p>}
    </>}
  </article>;
}
