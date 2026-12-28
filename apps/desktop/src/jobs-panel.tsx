import {useLayoutEffect, useReducer, useRef, useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {createJobsController, initialJobsView} from './jobs-controller.ts';
import {createScheduledJobsController, initialScheduledJobsView} from './scheduled-jobs-controller.ts';

type Text = (key: MessageKey, values?: Record<string, string | number>) => string;
type Props = {locale: UiLocale; close: () => void; opener: HTMLButtonElement | null};

function JobsDialog({locale, close, opener}: Props) {
  const dialog = useRef<HTMLDialogElement>(null), heading = useRef<HTMLHeadingElement>(null);
  const controller = useRef<ReturnType<typeof createJobsController> | null>(null);
  const operationFocusPending = useRef(false);
  const [focusRequest, requestFocus] = useReducer((current: number) => current + 1, 0);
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
      requestFocus,
      requestFocus,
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
    <ScheduledJobsPanel locale={locale}/>
    <p className="jobs-future">{text('settings.jobs.future')}</p>
  </dialog>;
}

const schedulePresets = [
  ['hourly', '0 * * * *'],
  ['daily', '0 9 * * *'],
  ['weekdays', '0 9 * * 1-5'],
  ['weekly', '0 9 * * 0'],
] as const;

function ScheduledJobsPanel({locale}: {locale: UiLocale}) {
  const heading = useRef<HTMLHeadingElement>(null);
  const controller = useRef<ReturnType<typeof createScheduledJobsController> | null>(null);
  const operationFocusPending = useRef(false);
  const [focusRequest, requestFocus] = useReducer((current: number) => current + 1, 0);
  const [view, setView] = useState(initialScheduledJobsView);
  const [name, setName] = useState('');
  const [cronExpr, setCronExpr] = useState<string>(schedulePresets[1][1]);
  const [preset, setPreset] = useState<string>(schedulePresets[1][0]);
  const text: Text = (key, values) => display.text(locale, key, values);
  useLayoutEffect(() => {
    const schedules = createScheduledJobsController(invoke, undefined, setView);
    controller.current = schedules;
    void schedules.load();
    return () => { schedules.dispose(); controller.current = null; };
  }, []);
  useLayoutEffect(() => {
    if (view.busy || !operationFocusPending.current) return;
    operationFocusPending.current = false;
    heading.current?.focus();
  }, [focusRequest, view.busy]);
  function operate(action: () => Promise<boolean>) {
    operationFocusPending.current = true;
    void action().then(requestFocus, requestFocus);
  }
  function formatNext(value: string | null): string {
    if (value === null) return text('settings.schedules.noNext');
    const parsed = new Date(`${value}:00`);
    if (Number.isNaN(parsed.getTime())) return text('settings.schedules.noNext');
    return new Intl.DateTimeFormat(locale, {dateStyle: 'medium', timeStyle: 'short'}).format(parsed);
  }
  return <section className="scheduled-jobs" aria-labelledby="scheduled-jobs-title">
    <h3 id="scheduled-jobs-title" tabIndex={-1} ref={heading}>{text('settings.schedules.title')}</h3>
    <p>{text('settings.schedules.intro')}</p>
    <p>{text('settings.schedules.sideEffectNotice')}</p>
    <div role="status">{view.busy || !view.loaded ? text('settings.schedules.loading')
      : view.notice ? text(view.notice) : null}</div>
    {view.error && <p role="alert">{text(view.error)}</p>}
    <form className="scheduled-job-form" onSubmit={event => {
      event.preventDefault();
      const schedules = controller.current;
      if (schedules) operate(() => schedules.create(name, cronExpr));
    }}>
      <label>{text('settings.schedules.name')}
        <input value={name} maxLength={120} autoComplete="off" required
          onChange={event => setName(event.currentTarget.value)}/>
      </label>
      <label>{text('settings.schedules.frequency')}
        <select value={preset} onChange={event => {
          const selected = event.currentTarget.value;
          setPreset(selected);
          const matching = schedulePresets.find(([key]) => key === selected);
          if (matching) setCronExpr(matching[1]);
        }}>
          {schedulePresets.map(([key]) => <option key={key} value={key}>
            {text(`settings.schedules.preset.${key}`)}
          </option>)}
          <option value="custom">{text('settings.schedules.preset.custom')}</option>
        </select>
      </label>
      <label>{text('settings.schedules.expression')}
        <input value={cronExpr} maxLength={128} required onChange={event => {
          setPreset('custom'); setCronExpr(event.currentTarget.value);
        }}/>
      </label>
      <button type="submit" disabled={view.busy || view.jobs.length >= 100}>{text('settings.schedules.create')}</button>
    </form>
    {view.loaded && !view.busy && !view.error && view.jobs.length === 0
      && <p>{text('settings.schedules.empty')}</p>}
    {view.jobs.length >= 100 && <p role="status">{text('settings.schedules.limitReached')}</p>}
    <ul className="jobs-list">{view.jobs.map(job => <li className="jobs-row" key={job.id}>
      <div className="jobs-row-heading"><strong>{job.name}</strong><code>{job.cronExpr}</code></div>
      <p>{text('settings.schedules.next', {time: formatNext(job.nextRunAt)})}</p>
      <label><input type="checkbox" checked={job.enabled} disabled={view.busy}
        onChange={event => {
          const schedules = controller.current;
          if (schedules) operate(() => schedules.setEnabled(job.id, event.currentTarget.checked));
        }}/>{text(job.enabled ? 'settings.schedules.enabled' : 'settings.schedules.disabled')}</label>
      {job.missedCount > 0 && <div role="status" className="jobs-recovery">
        <p>{text('settings.schedules.missed', {count: job.missedCount})}</p>
        <button type="button" className="secondary" disabled={view.busy} onClick={() => {
          const schedules = controller.current;
          if (schedules) operate(() => schedules.acknowledgeMissed(job.id));
        }}>{text('settings.schedules.acknowledge')}</button>
      </div>}
      <button type="button" className="secondary" disabled={view.busy} onClick={() => {
        if (!window.confirm(text('settings.schedules.deleteConfirm', {name: job.name}))) return;
        const schedules = controller.current;
        if (schedules) operate(() => schedules.delete(job.id));
      }}>{text('settings.schedules.delete')}</button>
    </li>)}</ul>
  </section>;
}

export function JobsButton({locale, disabled = false}: {locale: UiLocale; disabled?: boolean}) {
  const opener = useRef<HTMLButtonElement>(null); const [open, setOpen] = useState(false);
  return <><button id="jobs-open" type="button" className="secondary" ref={opener} disabled={disabled}
    aria-haspopup="dialog" onClick={() => setOpen(true)}>{display.text(locale, 'settings.jobs.open')}</button>
    {open && <JobsDialog locale={locale} opener={opener.current} close={() => setOpen(false)}/>}</>;
}
