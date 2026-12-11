import {useLayoutEffect, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {createUsageDashboard, groupId, initialDashboard, type Measured, type UsageGroup} from './usage-dashboard.ts';

function Group({row,locale}:{row:UsageGroup; locale:UiLocale}) {
  const number = new Intl.NumberFormat(locale);
  const text = (key:MessageKey) => display.text(locale,key);
  const {key,calls,actual,estimated_input:estimate,cache_hit:hit} = row;
  function metric(field:string, label:MessageKey, value:string, reports?:number) {
    return <div data-metric={field}><dt>{text(label)}</dt><dd><strong>{value}</strong>
      {reports !== undefined && <small>{display.text(locale,'settings.usage.coverage',{
        reports:number.format(reports),calls:number.format(calls),
      })}</small>}</dd></div>;
  }
  function count(field:string, label:MessageKey, measured:Measured | undefined | null) {
    return metric(field,label,measured ? number.format(BigInt(measured.tokens)) : text('settings.usage.missing'),measured?.reports);
  }
  return <article className="usage-group">
    <header><h3><bdi>{key.by === 'model' ? key.model : key.by === 'session' ? key.session :
      key.task ?? text('settings.usage.unassigned')}</bdi></h3>
      {key.by === 'model' && <p>{text('settings.usage.provider')} <bdi>{key.provider}</bdi></p>}
      {key.by === 'task' && <p>{text('settings.usage.inSession')} <bdi>{key.session}</bdi></p>}
      <p>{display.text(locale,'settings.usage.calls',{calls:number.format(calls)})}</p>
    </header>
    <dl className="usage-metrics">
      {count('input','onboarding.chat.input',actual.input)}
      {count('output','onboarding.chat.output',actual.output)}
      {metric('cache','settings.usage.cache',hit ? new Intl.NumberFormat(locale,{
        style:'percent',maximumFractionDigits:2,
      }).format(hit.fraction) : text('settings.usage.unavailable'),hit?.reports)}
    </dl>
    <details><summary>{text('settings.usage.details')}</summary><dl className="usage-metrics">
      {count('cached_input','onboarding.chat.cached_input',actual.cached_input)}
      {count('cache_write_input','onboarding.chat.cache_write_input',actual.cache_write_input)}
      {count('reasoning_output','onboarding.chat.reasoning_output',actual.reasoning_output)}
      {count('total','onboarding.chat.total',actual.total)}
      {count('estimated','onboarding.chat.estimated',estimate)}
    </dl></details>
  </article>;
}

function UsageDialog({locale,close,opener}:{locale:UiLocale; close:()=>void; opener:HTMLButtonElement | null}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const dashboard = useRef<ReturnType<typeof createUsageDashboard> | null>(null);
  const [view,setView] = useState(initialDashboard);
  const text = (key:MessageKey) => display.text(locale,key);
  useLayoutEffect(() => {
    const element = dialog.current;
    element?.showModal();
    title.current?.focus();
    const controller = createUsageDashboard(invoke,setView);
    dashboard.current = controller;
    queueMicrotask(() => void controller.load('session'));
    return () => {controller.dispose(); dashboard.current = null; element?.close(); opener?.focus();};
  },[opener]);
  const busy = view.status === 'loading';
  return <dialog ref={dialog} className="task-dialog usage-dialog" aria-labelledby="usage-title"
    onCancel={event => {event.preventDefault();close();}}>
    <header className="usage-heading"><h2 id="usage-title" tabIndex={-1} ref={title}>{text('settings.usage.title')}</h2>
      <button id="usage-close" type="button" className="secondary" onClick={close}>{text('settings.usage.close')}</button>
    </header>
    <p>{text('settings.usage.intro')}</p>
    <fieldset><legend>{text('settings.usage.by')}</legend><div className="usage-axes">
      {(['session','task','model'] as const).map(axis => <button key={axis} id={'usage-' + axis} type="button"
        className="secondary" aria-pressed={view.axis === axis} onClick={() => {
          if (view.axis !== axis) void dashboard.current?.load(axis);
        }}>{text(`settings.usage.${axis}`)}</button>)}
    </div></fieldset>
    <div role="status">{busy ? text('settings.usage.loading') : view.page?.groups.length === 0
      ? <p id="usage-empty">{text('settings.usage.empty')}</p> : null}</div>
    {view.status === 'error' && <p role="alert">{text('errors.usage.read')}</p>}
    {view.page?.groups.map(row => <Group key={groupId(row.key)} row={row} locale={locale}/>)}
    <footer className="actions">
      <button type="button" className="secondary" disabled={!view.canPrevious} onClick={() => void dashboard.current?.previous()}>{text('settings.usage.previous')}</button>
      <button type="button" className="secondary" disabled={!view.page?.next} onClick={() => void dashboard.current?.next()}>{text('settings.usage.next')}</button>
      <button type="button" id="usage-refresh" disabled={busy} onClick={() => void dashboard.current?.refresh()}>{text('settings.usage.refresh')}</button>
    </footer>
  </dialog>;
}

export function UsageButton({locale,disabled = false}:{locale:UiLocale; disabled?:boolean}) {
  const opener = useRef<HTMLButtonElement>(null);
  const [open,setOpen] = useState(false);
  return <><button id="usage-open" type="button" className="secondary" ref={opener} disabled={disabled}
    aria-haspopup="dialog" onClick={() => setOpen(true)}>{display.text(locale,'settings.usage.open')}</button>
    {open && <UsageDialog locale={locale} opener={opener.current} close={() => setOpen(false)}/>}</>;
}
