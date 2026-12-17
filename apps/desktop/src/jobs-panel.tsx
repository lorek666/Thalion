import {useLayoutEffect, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {createJobsController, initialJobsView} from './jobs-controller.ts';

type Text = (key: MessageKey, values?: Record<string, string | number>) => string;
type Props = {locale: UiLocale; close: () => void; opener: HTMLButtonElement | null};

function JobsDialog({locale, close, opener}: Props) {
  const dialog = useRef<HTMLDialogElement>(null), heading = useRef<HTMLHeadingElement>(null);
  const controller = useRef<ReturnType<typeof createJobsController> | null>(null);
  const operationFocusPending = useRef(false);
  const [focusRequest, setFocusRequest] = useState(0);
  const [view, setView] = useState(initialJobsView);
  const text: Text = (key, values) => display.text(locale, key, values);
  useLayoutEffect(() => {
    const element = dialog.current; element?.showModal(); heading.current?.focus();
    const jobs = createJobsController(invoke, setView); controller.current = jobs;
    queueMicrotask(() => void jobs.load());
    return () => { jobs.dispose(); controller.current = null; element?.close();
      if (opener?.isConnected)opener.focus(); };
  }, [opener]);
  useLayoutEffect(() => {
    if (view.busy || !operationFocusPending.current) return;
    operationFocusPending.current = false;
    heading.current?.focus();
  }, [focusRequest, view.busy]);
  function operate(action: () => Promise<boolean>) {
    operationFocusPending.current = true;
    void action().then(
      () => setFocusRequest(request => request + 1),
      () => setFocusRequest(request => request + 1),
    );
  }
  const progress = new Intl.NumberFormat(locale, {style: 'percent', maximumFractionDigits: 0});
  return <dialog ref={dialog} className="task-dialog jobs-dialog" aria-labelledby="jobs-title"
    onCancel={event => {event.preventDefault(); if (!view.busy) close();}}>
    <header className="usage-heading"><h2 id="jobs-title" tabIndex={-1} ref={heading}>{text('settings.jobs.title')}</h2>
      <button type="button" className="secondary" disabled={view.busy} onClick={close}>{text('settings.jobs.close')}</button></header>
    <p>{text('settings.jobs.intro')}</p>
    <div role="status">{view.busy || !view.loaded ? text('settings.jobs.loading') : view.notice ? text(view.notice) : null}</div>
    {view.error && <p role="alert">{text(view.error)}</p>}
    {view.pausedCount > 0 && <p className="jobs-recovery" role="status">{text('settings.jobs.paused', {count: view.pausedCount})}</p>}
    <div className="actions"><button type="button" className="secondary" disabled={view.busy}
      onClick={() => { const jobs = controller.current; if (jobs) operate(() => jobs.load()); }}>{text('settings.jobs.refresh')}</button>
      <button type="button" disabled={view.busy}
        onClick={() => { const jobs = controller.current; if (jobs) operate(() => jobs.emergencyStop()); }}>
        {text('settings.jobs.emergencyStop')}
      </button></div>
    {view.loaded && !view.busy && !view.error && !view.jobs.length && <p>{text('settings.jobs.empty')}</p>}
    <ul className="jobs-list">{view.jobs.map(job => {
      const label = progress.format(job.progress), active = ['paused', 'queued', 'running'].includes(job.status);
      return <li className="jobs-row" key={job.id}><div className="jobs-row-heading">
        <strong>{text(`settings.jobs.kind.${job.kind}`)}</strong>
        <span>{text(`settings.jobs.status.${job.status}`)} · {label}</span></div>
        <progress value={job.progress} max={1} aria-label={text('settings.jobs.progress', {percent: label})}/>
        {job.status === 'paused' && <button type="button" className="secondary" disabled={view.busy}
          onClick={() => { const jobs = controller.current; if (jobs) operate(() => jobs.resume(job.id)); }}>
          {text('settings.jobs.resume')}
        </button>}
        {active && <button type="button" className="secondary" disabled={view.busy}
          onClick={() => { const jobs = controller.current; if (jobs) operate(() => jobs.cancel(job.id)); }}>
          {text('settings.jobs.cancel')}
        </button>}
      </li>;
    })}</ul>
    <p className="jobs-future">{text('settings.jobs.future')}</p>
  </dialog>;
}

export function JobsButton({locale, disabled = false}: {locale: UiLocale; disabled?: boolean}) {
  const opener = useRef<HTMLButtonElement>(null); const [open, setOpen] = useState(false);
  return <><button id="jobs-open" type="button" className="secondary" ref={opener} disabled={disabled}
    aria-haspopup="dialog" onClick={() => setOpen(true)}>{display.text(locale, 'settings.jobs.open')}</button>
    {open && <JobsDialog locale={locale} opener={opener.current} close={() => setOpen(false)}/>}</>;
}
