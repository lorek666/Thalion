import {record} from './conversation-wire.ts';
import type {MessageKey} from './locale-display.ts';
import type {ModelInvoke} from './model-wire.ts';

export type McpService = {id:string;name:string;nameKey:string|null;categoryKey:string;builtin:boolean;enabled:boolean;
  hasAuthorization:boolean;oauthConfigured:boolean;transportKey:string;authMode:'oauth'|'public';connectionStatus:'disabled'|'needs_authorization'|'allowed';requiresPerCallApproval:true};
export type CustomMcpService = {id:string;name:string;endpointUrl:string;requiresAuth:boolean;authorizationEndpoint?:string;tokenEndpoint?:string;clientId?:string;scope?:string};
type McpView = {busy:boolean;oauthLoginId:string|null;rows:McpService[]|null;error:MessageKey|null;updated:boolean};
export const initialMcpStore:McpView = {busy:false,oauthLoginId:null,rows:null,error:null,updated:false};
const errors = new Map<unknown,MessageKey>([
  ['invalid_id','errors.mcp.invalidId'],['invalid_name','errors.mcp.invalidName'],['invalid_url','errors.mcp.invalidUrl'],
  ['duplicate','errors.mcp.duplicate'],['limit_reached','errors.mcp.limit'],['not_found','errors.mcp.notFound'],
  ['busy','errors.mcp.busy'],
  ['invalid_oauth_config','errors.mcp.oauthConfig'],
  ['oauth_not_configured','errors.mcp.oauthNotConfigured'],['oauth_denied','errors.mcp.oauthDenied'],
  ['oauth_timeout','errors.mcp.oauthTimeout'],['oauth_failed','errors.mcp.oauthFailed'],['cancelled','errors.mcp.oauthCancelled'],
]);
export function mcpProblem(reason:unknown):MessageKey { return errors.get(reason) ?? 'errors.mcp.unavailable'; }

const keys = ['id','name','nameKey','categoryKey','transportKey','builtin','enabled','hasAuthorization','oauthConfigured','authMode','connectionStatus','requiresPerCallApproval'];
export function parseMcpStore(value:unknown):McpService[] {
  if (!Array.isArray(value)||value.length>18) throw Error('invalid MCP service list');
  const rows = value.map((item:unknown):McpService => {
    if (!record(item)||Object.keys(item).length!==keys.length||!keys.every(key=>Object.hasOwn(item,key))
      ||typeof item.id!=='string'||item.id.length>48||!/^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/u.test(item.id)
      ||typeof item.name!=='string'||item.name.length>64||/[\u0000-\u001f\u007f]/u.test(item.name)
      ||!(item.nameKey===null||typeof item.nameKey==='string'&&/^settings\.mcp\.[a-zA-Z]+$/u.test(item.nameKey))
      ||typeof item.categoryKey!=='string'||!/^settings\.mcp\.[a-zA-Z]+$/u.test(item.categoryKey)
      ||item.transportKey!=='settings.mcp.transportHttp'
      ||typeof item.builtin!=='boolean'||typeof item.enabled!=='boolean'||typeof item.hasAuthorization!=='boolean'||typeof item.oauthConfigured!=='boolean'
      ||(item.authMode!=='oauth'&&item.authMode!=='public')
      ||!(['disabled','needs_authorization','allowed'] as unknown[]).includes(item.connectionStatus)
      ||item.requiresPerCallApproval!==true
      ||item.authMode==='public'&&item.hasAuthorization
      ||item.connectionStatus==='needs_authorization'&&item.hasAuthorization
      ||item.connectionStatus==='allowed'&&item.authMode==='oauth'&&!item.hasAuthorization
      ||item.builtin&&(!['mail','calendar'].includes(item.id)||item.authMode!=='oauth'||item.nameKey!==`settings.mcp.${item.id}`||item.name!=='')
      ||!item.builtin&&(!item.name.trim()||item.nameKey!==null||['mail','calendar'].includes(item.id))
      ||!item.enabled&&item.connectionStatus!=='disabled'||item.enabled&&item.connectionStatus==='disabled') {
      throw Error('invalid MCP service');
    }
    return item as McpService;
  });
  if(new Set(rows.map(row=>row.id)).size!==rows.length) throw Error('duplicate MCP service');
  return rows;
}

function ipv4Octets(value:string):number[]|null {
  if(!/^\d{1,3}(?:\.\d{1,3}){3}$/u.test(value)) return null;
  const octets=value.split('.').map(Number);
  return octets.every(octet=>octet<=255)?octets:null;
}

function publicIpv4(octets:number[]|null):boolean {
  if(!octets||octets.length!==4) return false;
  const [a=256,b=256,c=256]=octets;
  return a!==0&&a!==10&&a!==127&&a<224&&!(a===169&&b===254)&&!(a===172&&b>=16&&b<=31)
    &&!(a===192&&(b===0||b===88&&c===99||b===168))&&!(a===198&&(b===18||b===19||b===51&&c===100))
    &&!(a===203&&b===0&&c===113)&&!(a===100&&b>=64&&b<=127);
}

function ipv6Segments(value:string):number[]|null {
  let address=value.toLowerCase();
  if(address.includes('%')) return null;
  if(address.includes('.')) {
    const separator=address.lastIndexOf(':');
    if(separator<0) return null;
    const octets=ipv4Octets(address.slice(separator+1));
    if(!octets) return null;
    const [a=0,b=0,c=0,d=0]=octets;
    address=`${address.slice(0,separator+1)}${((a<<8)|b).toString(16)}:${((c<<8)|d).toString(16)}`;
  }
  const halves=address.split('::');
  if(halves.length>2) return null;
  const parseHalf=(half:string):number[]|null=>{
    if(!half) return [];
    const groups=half.split(':');
    if(groups.some(group=>!/^[0-9a-f]{1,4}$/u.test(group))) return null;
    return groups.map(group=>Number.parseInt(group,16));
  };
  const left=parseHalf(halves[0]??''),right=parseHalf(halves[1]??'');
  if(!left||!right) return null;
  if(halves.length===1) return left.length===8?left:null;
  const zeroCount=8-left.length-right.length;
  return zeroCount>0?[...left,...Array<number>(zeroCount).fill(0),...right]:null;
}

function publicIpv6(value:string):boolean {
  const segments=ipv6Segments(value);
  if(!segments) return false;
  if(segments.slice(0,5).every(segment=>segment===0)&&segments[5]===0xffff) {
    const high=segments[6]??0,low=segments[7]??0;
    return publicIpv4([high>>8,high&255,low>>8,low&255]);
  }
  const first=segments[0]??0,second=segments[1]??0;
  return (first&0xe000)===0x2000&&first!==0x2002
    &&!(first===0x2001&&second<=0x01ff)&&!(first===0x2001&&second===0x0db8);
}

function publicHost(host:string):boolean {
  const value=host.toLowerCase().replace(/^\[|\]$/gu,'');
  const normalized=value.replace(/\.$/u,'');
  if(normalized==='localhost'||normalized.endsWith('.localhost')||normalized.endsWith('.local')||normalized.endsWith('.internal')) return false;
  if(normalized.includes(':')) return publicIpv6(normalized);
  if(/^\d+(?:\.\d+){3}$/u.test(normalized)) return publicIpv4(ipv4Octets(normalized));
  const labels=normalized.split('.');
  return labels.length>1&&labels.every(label=>label.length>0&&label.length<=63
    &&/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/u.test(label));
}

export function validCustomMcpService(value:CustomMcpService):boolean {
  if(!/^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/u.test(value.id)||value.id.length>48||value.id.includes('__')
    ||!value.name.trim()||value.name.trim()!==value.name||Array.from(value.name).length>64||/[\u0000-\u001f\u007f]/u.test(value.name)
    ||typeof value.requiresAuth!=='boolean'||value.endpointUrl.length>2048||/[\\\s\u0000-\u001f]/u.test(value.endpointUrl)) return false;
  if(value.requiresAuth&&(!value.authorizationEndpoint||!value.tokenEndpoint||!value.clientId
    ||value.clientId.length>1024||/[\u0000-\u001f\u007f]/u.test(value.clientId)
    ||(value.scope!==undefined&&(value.scope.length>2048||/[\u0000-\u001f\u007f]/u.test(value.scope))))) return false;
  try {
    const url=new URL(value.endpointUrl);
    const oauthEndpoint=(raw:string|undefined)=>{
      if(!raw||raw.length>2048||/[\\\s\u0000-\u001f]/u.test(raw))return false;
      try {const endpoint=new URL(raw);return endpoint.protocol==='https:'&&!endpoint.username&&!endpoint.password&&!endpoint.search&&!endpoint.hash&&publicHost(endpoint.hostname);}
      catch{return false;}
    };
    return url.protocol==='https:'&&!url.username&&!url.password&&!url.search&&!url.hash&&publicHost(url.hostname)
      &&(!value.requiresAuth||oauthEndpoint(value.authorizationEndpoint)&&oauthEndpoint(value.tokenEndpoint));
  } catch { return false; }
}

export function createMcpStore(invoke:ModelInvoke,notify:(view:McpView)=>void) {
  let live=true,view=initialMcpStore;
  function update(next:Partial<McpView>) { if(live){view={...view,...next};notify(view);} }
  async function read(updated:boolean) {
    try { update({rows:parseMcpStore(await invoke('list_mcp_store',{})),error:null,updated}); }
    catch(error) { update({rows:null,error:mcpProblem(error),updated}); }
    finally { update({busy:false,oauthLoginId:null}); }
  }
  async function command(name:string,args:Record<string,unknown>):Promise<boolean> {
    if(!live||view.busy)return false;
    update({busy:true,error:null,updated:false});
    try { const receipt=await invoke(name,args); if(receipt!==null)throw Error('invalid MCP receipt'); }
    catch(error) { update({busy:false,error:mcpProblem(error)});return false; }
    await read(true);return live&&view.error===null;
  }
  return {
    state:()=>view,
    async load(){if(live&&!view.busy){update({busy:true,error:null,updated:false});await read(false);}},
    toggle(id:string,enabled:boolean){return command('toggle_mcp_service',{id,enabled});},
    revoke(id:string){return command('revoke_mcp_service',{id});},
    async login(id:string,successTitle:string,successMessage:string){
      if(!live||view.busy)return false;
      update({busy:true,oauthLoginId:id,error:null,updated:false});
      try {
        const receipt=await invoke('start_mcp_oauth_login',{id,successTitle,successMessage});
        if(receipt!==null)throw Error('invalid OAuth receipt');
      }
      catch(error) { update({busy:false,oauthLoginId:null,error:mcpProblem(error)});return false; }
      await read(true);return live&&view.error===null;
    },
    async cancelLogin(id:string){
      try {
        const receipt=await invoke('cancel_mcp_oauth_login',{id});
        if(receipt!==null)throw Error('invalid OAuth cancellation receipt');
      }
      catch(error) { update({error:mcpProblem(error)}); }
    },
    add(value:CustomMcpService){return validCustomMcpService(value)
      ?command('add_custom_mcp_service',{id:value.id,name:value.name,endpointUrl:value.endpointUrl,requiresAuth:value.requiresAuth,
        oauth:value.requiresAuth?{authorizationEndpoint:value.authorizationEndpoint,tokenEndpoint:value.tokenEndpoint,
          clientId:value.clientId,scope:value.scope??null}:null})
      :Promise.resolve(false);},
    remove(id:string){return command('remove_custom_mcp_service',{id});},
    dispose(){live=false;},
  };
}
