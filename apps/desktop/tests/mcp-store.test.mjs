import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import en from '../src/i18n/locales/en.json' with {type:'json'};
import zh from '../src/i18n/locales/zh-CN.json' with {type:'json'};
import {createMcpStore, mcpProblem, parseMcpStore, validCustomMcpService} from '../src/mcp-store.ts';

const mail = {id:'mail',name:'',nameKey:'settings.mcp.mail',categoryKey:'settings.mcp.productivity',transportKey:'settings.mcp.transportHttp',
  builtin:true,enabled:false,hasAuthorization:false,oauthConfigured:false,authMode:'oauth',connectionStatus:'disabled',requiresPerCallApproval:true};

test('MCP store controller loads a strictly projected catalog and sends typed host commands', async () => {
  let rows = [mail];
  const calls = [];
  const views = [];
  const invoke = async (command,args) => {
    calls.push([command,args]);
    if (command === 'list_mcp_store') return rows;
    if (command === 'toggle_mcp_service') rows = [{...mail,enabled:args.enabled,
      connectionStatus:args.enabled?'needs_authorization':'disabled'}];
    if (command === 'revoke_mcp_service') return null;
    if (command === 'add_custom_mcp_service') return null;
    if (command === 'remove_custom_mcp_service') return null;
    return null;
  };
  const store = createMcpStore(invoke,view => views.push(view));
  await store.load();
  assert.deepEqual(store.state().rows, [mail]);
  assert.equal(await store.toggle('mail',true),true);
  assert.deepEqual(calls[1],['toggle_mcp_service',{id:'mail',enabled:true}]);
  assert.equal(await store.revoke('mail'),true);
  assert.deepEqual(calls[3],['revoke_mcp_service',{id:'mail'}]);
  assert.ok(views.some(view => view.busy));
  store.dispose();
});

test('MCP store controller submits only valid custom service fields and removes by ID',async()=>{
  const calls=[];
  const invoke=async(command,args)=>{calls.push([command,args]);return command==='list_mcp_store'?[mail]:null;};
  const store=createMcpStore(invoke,()=>{});
  await store.load();
  const form={id:'notes',name:'Notes',endpointUrl:'https://notes.example/mcp',requiresAuth:true,
    authorizationEndpoint:'https://auth.notes.example/authorize',tokenEndpoint:'https://auth.notes.example/token',clientId:'fixture-client',scope:'mcp tools'};
  assert.equal(await store.add({...form,endpointUrl:'http://notes.example'}),false);
  assert.equal(await store.add({...form,authorizationEndpoint:'http://auth.notes.example/authorize'}),false);
  assert.equal(await store.add({...form,clientId:''}),false);
  assert.equal(calls.some(([name])=>name==='add_custom_mcp_service'),false);
  assert.equal(await store.add(form),true);
  assert.deepEqual(calls.find(([name])=>name==='add_custom_mcp_service'),[
    'add_custom_mcp_service',{id:'notes',name:'Notes',endpointUrl:'https://notes.example/mcp',requiresAuth:true,
      oauth:{authorizationEndpoint:'https://auth.notes.example/authorize',tokenEndpoint:'https://auth.notes.example/token',clientId:'fixture-client',scope:'mcp tools'}},
  ]);
  assert.equal(await store.remove('notes'),true);
  assert.deepEqual(calls.find(([name])=>name==='remove_custom_mcp_service'),['remove_custom_mcp_service',{id:'notes'}]);
  store.dispose();
});

test('OAuth login and cancellation send only service ID and localized success text',async()=>{
  let rows=[{...mail,enabled:true,oauthConfigured:true,connectionStatus:'needs_authorization'}];
  const calls=[];
  const invoke=async(command,args)=>{
    calls.push([command,args]);
    if(command==='list_mcp_store')return rows;
    if(command==='start_mcp_oauth_login'){rows=[{...rows[0],hasAuthorization:true,connectionStatus:'allowed'}];return null;}
    return null;
  };
  const store=createMcpStore(invoke,()=>{});
  await store.load();
  assert.equal(await store.login('mail','Localized title','Localized success text'),true);
  assert.deepEqual(calls[1],['start_mcp_oauth_login',{id:'mail',successTitle:'Localized title',successMessage:'Localized success text'}]);
  assert.deepEqual(store.state().rows,rows);
  await store.cancelLogin('mail');
  assert.deepEqual(calls[3],['cancel_mcp_oauth_login',{id:'mail'}]);
  assert.equal(JSON.stringify(calls).includes('token'),false);
  assert.equal(JSON.stringify(calls).includes('endpoint'),false);
  store.dispose();
});

test('controller errors are mapped to fixed messages and never echoed',async()=>{
  const invoke=async(command)=>{if(command==='list_mcp_store')return [mail];throw 'https://private.example/fixtureCredentialSecret';};
  const store=createMcpStore(invoke,()=>{});
  await store.load();
  assert.equal(await store.revoke('mail'),false);
  assert.equal(store.state().error,'errors.mcp.unavailable');
  store.dispose();
});

test('catalog parsing rejects malformed rows, duplicates, and secret or endpoint fields', () => {
  assert.deepEqual(parseMcpStore([mail]),[mail]);
  assert.throws(() => parseMcpStore([{...mail,token:'fixtureCredential-a'}]));
  assert.throws(() => parseMcpStore([{...mail,endpointUrl:'https://private.example'}]));
  assert.throws(() => parseMcpStore([{...mail,requiresPerCallApproval:false}]));
  assert.throws(() => parseMcpStore([mail,mail]));
  assert.throws(() => parseMcpStore([{...mail,authMode:'unknown'}]));
  assert.throws(() => parseMcpStore([{...mail,id:'notes-',name:'Notes',nameKey:null,categoryKey:'settings.mcp.custom',builtin:false,authMode:'public'}]));
});

test('custom-service form rejects unsafe values before invoking the host', () => {
  assert.equal(validCustomMcpService({id:'notes',name:'Notes',endpointUrl:'https://notes.example/mcp',requiresAuth:false}),true);
  for (const input of [
    {id:'Bad Name',name:'Notes',endpointUrl:'https://notes.example',requiresAuth:false},
    {id:'notes',name:'',endpointUrl:'https://notes.example',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'http://notes.example',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://127.0.0.1',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://192.0.2.1',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://[fe80::1]',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://[2001:0::1]',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://[2002:7f00:1::1]',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://[::ffff:127.0.0.1]',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://single-label',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://bad..example',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://user:pass@notes.example',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://notes.example?token=x',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://0177.0.0.1',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://2130706433',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://0x7f000001',requiresAuth:false},
    {id:'notes',name:'Notes',endpointUrl:'https://256.0.0.1',requiresAuth:false},
  ]) assert.equal(validCustomMcpService(input),false);
  assert.equal(validCustomMcpService({id:'notes',name:'Notes',endpointUrl:'https://[::ffff:8.8.8.8]',requiresAuth:false}),true);
  assert.equal(validCustomMcpService({id:'notes',name:'Notes',endpointUrl:'https://134744072',requiresAuth:false}),true);
});

test('fixed host error codes map to localized messages without echoing host errors', () => {
  assert.equal(mcpProblem('invalid_url'),'errors.mcp.invalidUrl');
  assert.equal(mcpProblem('limit_reached'),'errors.mcp.limit');
  assert.equal(mcpProblem('oauth_denied'),'errors.mcp.oauthDenied');
  assert.equal(mcpProblem('oauth_timeout'),'errors.mcp.oauthTimeout');
  assert.equal(mcpProblem('https://secret.example/path'),'errors.mcp.unavailable');
});

test('store UI is bilingual, keeps advanced fields collapsed, and exposes the approval boundary', () => {
  const enKeys = Object.keys(en).filter(key => key.startsWith('settings.mcp.') || key.startsWith('errors.mcp.')).sort();
  const zhKeys = Object.keys(zh).filter(key => key.startsWith('settings.mcp.') || key.startsWith('errors.mcp.')).sort();
  assert.deepEqual(zhKeys,enKeys);
  assert.match(en['settings.mcp.permissionBoundary'],/each tool call.*approval/i);
  assert.match(zh['settings.mcp.permissionBoundary'],/每次.*调用.*确认/u);
  assert.match(en['settings.mcp.nameHint'],/leading or trailing spaces/i);
  assert.match(zh['settings.mcp.nameHint'],/首尾.*空格/u);
  const panel = readFileSync(new URL('../src/mcp-store-panel.tsx',import.meta.url),'utf8');
  assert.match(panel,/<details(?:\s|>)/u);
  assert.doesNotMatch(panel,/<details[^>]*\bopen\b/u);
  assert.doesNotMatch(panel,/<(?:textarea|pre)\b/u);
  assert.match(panel,/role="alert"/u);
  assert.match(panel,/role="status"/u);
  assert.match(panel,/onCancel/u);
  assert.match(panel,/showModal/u);
  assert.match(panel,/opener\?\.isConnected\)opener\.focus\(\)/u);
  assert.match(panel,/row\.hasAuthorization/u);
  assert.match(panel,/settings\.mcp\.switchAccount/u);
  assert.match(panel,/settings\.mcp\.confirmSwitch/u);
  assert.match(panel,/switchConfirm\.current\?\.focus\(\)/u);
  assert.match(panel,/settings\.mcp\.authorizationEndpoint/u);
  assert.match(panel,/cancelLogin/u);
  assert.match(panel,/settings\.mcp\.nameHint/u);
  const conversation = readFileSync(new URL('../src/conversation-panel.tsx',import.meta.url),'utf8');
  assert.match(conversation,/McpStoreButton/u);
  assert.match(conversation,/disabled=\{busy \|\| confirmLeave\}/u);
});

test('only the local main webview receives the five MCP store host commands', () => {
  const root = new URL('../src-tauri/',import.meta.url);
  const config = JSON.parse(readFileSync(new URL('tauri.conf.json',root),'utf8'));
  const capability = config.app.security.capabilities.find(item => item.identifier === 'main-mcp-store');
  assert.deepEqual(capability.permissions,['manage-mcp-store']);
  assert.equal(capability.local,true);
  assert.deepEqual(capability.webviews,['main']);
  const permission = readFileSync(new URL('permissions/mcp-store.toml',root),'utf8');
  assert.deepEqual(JSON.parse(permission.match(/commands\.allow\s*=\s*(\[[^\]]*\])/s)[1]),[
    'list_mcp_store','toggle_mcp_service','revoke_mcp_service','add_custom_mcp_service','remove_custom_mcp_service','start_mcp_oauth_login','cancel_mcp_oauth_login',
  ]);
});
