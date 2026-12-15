import {useLayoutEffect,useRef,useState} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {display} from './desktop-runtime.ts';
import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import {createMcpStore,initialMcpStore,validCustomMcpService,type CustomMcpService,type McpService} from './mcp-store.ts';

function McpDialog({locale,close,opener}:{locale:UiLocale;close:()=>void;opener:HTMLButtonElement|null}) {
  const dialog=useRef<HTMLDialogElement>(null),heading=useRef<HTMLHeadingElement>(null);
  const controller=useRef<ReturnType<typeof createMcpStore>|null>(null);
  const [view,setView]=useState(initialMcpStore),[form,setForm]=useState<CustomMcpService>({id:'',name:'',endpointUrl:'',requiresAuth:false});
  const text=(key:MessageKey,values:Record<string,string|number>={})=>display.text(locale,key,values);
  const canAdd=validCustomMcpService(form);
  useLayoutEffect(()=>{
    const element=dialog.current;element?.showModal();heading.current?.focus();
    const store=createMcpStore(invoke,setView);controller.current=store;queueMicrotask(()=>void store.load());
    return ()=>{store.dispose();controller.current=null;element?.close();if(opener?.isConnected)opener.focus();};
  },[opener]);
  function name(row:McpService){return row.nameKey?text(row.nameKey as MessageKey):row.name;}
  return <dialog ref={dialog} className="task-dialog mcp-store-dialog" aria-labelledby="mcp-store-title"
    onCancel={event=>{event.preventDefault();if(!view.busy)close();}}>
    <header className="usage-heading"><h2 id="mcp-store-title" tabIndex={-1} ref={heading}>{text('settings.mcp.title')}</h2>
      <button type="button" className="secondary" disabled={view.busy} onClick={close}>{text('settings.mcp.close')}</button></header>
    <p>{text('settings.mcp.intro')}</p><p className="disclosure">{text('settings.mcp.permissionBoundary')}</p>
    <p>{text('settings.mcp.keyring')}</p>
    <div role="status">{view.busy?text('settings.mcp.loading'):view.updated?text('settings.mcp.updated'):null}</div>
    {view.error&&<p role="alert">{text(view.error)}</p>}
    {view.rows===null&&!view.busy&&view.error&&<button type="button" className="secondary" onClick={()=>void controller.current?.load()}>{text('settings.mcp.refresh')}</button>}
    {view.rows&&<ul className="mcp-service-list">{view.rows.map(row=><li key={row.id} className="mcp-service-row">
      <header><h3>{name(row)}</h3><small>{text(row.categoryKey as MessageKey)}</small></header>
      <p>{text(row.transportKey as MessageKey)}</p>
      <p>{text(row.connectionStatus==='disabled'?'settings.mcp.disabled':row.connectionStatus==='needs_authorization'
        ?'settings.mcp.needs_authorization':'settings.mcp.allowed')}</p>
      <p>{text(row.authMode==='oauth'?'settings.mcp.oauth':'settings.mcp.public')}</p>
      <label><input type="checkbox" role="switch" aria-label={text('settings.mcp.enable',{name:name(row)})}
        checked={row.enabled} disabled={view.busy} onChange={event=>void controller.current?.toggle(row.id,event.currentTarget.checked)}/>
        {text('settings.mcp.enabled')}</label>
      <div className="actions">
        {row.hasAuthorization&&<button type="button" className="secondary" disabled={view.busy}
          onClick={()=>void controller.current?.revoke(row.id)}>{text('settings.mcp.revoke')}</button>}
        {!row.builtin&&<button type="button" className="secondary" disabled={view.busy}
          onClick={()=>void controller.current?.remove(row.id)}>{text('settings.mcp.remove')}</button>}</div>
    </li>)}</ul>}
    {view.rows?.length===0&&<p>{text('settings.mcp.empty')}</p>}
    <details><summary>{text('settings.mcp.advanced')}</summary>
      <form onSubmit={event=>{event.preventDefault();if(view.busy||!canAdd)return;void controller.current?.add(form).then(added=>{
        if(added){setForm({id:'',name:'',endpointUrl:'',requiresAuth:false});heading.current?.focus();}
      });}}>
        <fieldset disabled={view.busy}><label htmlFor="mcp-service-id">{text('settings.mcp.id')}</label>
          <input id="mcp-service-id" autoComplete="off" value={form.id} onChange={event=>setForm({...form,id:event.currentTarget.value})}/>
          <label htmlFor="mcp-service-name">{text('settings.mcp.name')}</label>
          <input id="mcp-service-name" maxLength={64} aria-describedby="mcp-service-name-hint" value={form.name}
            onChange={event=>setForm({...form,name:event.currentTarget.value})}/>
          <small id="mcp-service-name-hint">{text('settings.mcp.nameHint')}</small>
          <label htmlFor="mcp-service-endpoint">{text('settings.mcp.endpoint')}</label>
          <input id="mcp-service-endpoint" type="url" value={form.endpointUrl} onChange={event=>setForm({...form,endpointUrl:event.currentTarget.value})}/>
          <label htmlFor="mcp-requires-auth"><input id="mcp-requires-auth" type="checkbox" checked={form.requiresAuth}
            onChange={event=>setForm({...form,requiresAuth:event.currentTarget.checked})}/>{text('settings.mcp.requiresAuth')}</label>
          <button type="submit" disabled={!canAdd}>{text('settings.mcp.add')}</button>
        </fieldset>
      </form>
    </details>
  </dialog>;
}

export function McpStoreButton({locale,disabled}:{locale:UiLocale;disabled:boolean}) {
  const opener=useRef<HTMLButtonElement>(null);const [open,setOpen]=useState(false);
  return <><button id="mcp-store-open" type="button" className="secondary" ref={opener} disabled={disabled}
    aria-haspopup="dialog" onClick={()=>setOpen(true)}>{display.text(locale,'settings.mcp.open')}</button>
    {open&&<McpDialog locale={locale} opener={opener.current} close={()=>setOpen(false)}/>}</>;
}
