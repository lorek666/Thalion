import type {MessageKey} from './locale-display.ts';
import {catalogPage, confirmation, flags, modelError, opening, suggestions, type Choice, type ModelInvoke, type Preset} from './model-wire.ts';

type Stage = 'opening' | 'unavailable' | 'entry' | 'discovering' | 'models' | 'checking' | 'review' | 'saving' | 'saved';
export type ModelView = {
  stage: Stage; presets: Preset[]; preset: string; address: string; reuse: boolean; lost: boolean;
  query: string; model: string; suggestions: string[]; partial: boolean; checks: boolean[] | null;
  retained: boolean; error: MessageKey | null;
};
export function initialModelView(): ModelView {
  return {stage:'opening',presets:[],preset:'relay',address:'',reuse:false,lost:false,
    query:'',model:'',suggestions:[],partial:false,checks:null,retained:false,error:null};
}

function matchesSavedRelayRoot(saved: string | null, entered: string | null): boolean {
  if (entered === null || entered.length > 2048) return false;
  const host = /^https:\/\/([A-Za-z0-9.-]+)(?::443)?\/?$/.exec(entered)?.[1];
  return host !== undefined && saved === `https://${host.toLowerCase()}/`;
}

export function createModelSetup(invoke: ModelInvoke, notify: (view: ModelView) => void) {
  let state = initialModelView();
  let session: number | null = null, revision = 0, mount = 0, searchRequest = 0;
  let catalog: number | null = null, proof: number | null = null, saved: Choice | null = null;
  let disposed = false;
  const update = (patch: Partial<ModelView>) => { if (!disposed) { state = {...state,...patch}; notify(state); } };
  const editable = () => !disposed && session !== null && !['opening','unavailable','saving','saved'].includes(state.stage);
  const target = () => state.presets.find(item => item.id === state.preset);
  const address = () => target()?.custom_endpoint ? state.address : null;
  const reuse = (preset: string, endpoint: string | null) => saved?.preset === preset &&
    (saved.address === endpoint || (preset === 'relay' && matchesSavedRelayRoot(saved.address,endpoint)));
  const ticket = () => ({session, revision:++revision});
  const current = (stamp: ReturnType<typeof ticket>) => !disposed && stamp.session === session && stamp.revision === revision;
  const failed = (stamp: ReturnType<typeof ticket>, fallback: Stage, error: unknown) => {
    if (!current(stamp)) return;
    const reason = modelError(error);
    const reopen = reason === 'errors.model.changed' || reason === 'errors.model.host' || reason === 'errors.model.upgrade';
    update({stage:reopen ? 'unavailable' : fallback, error:reason});
  };
  const close = (id: number) => { void invoke('close_model_setup',{session:id}).catch(() => {}); };
  const revoke = (retainCatalog: boolean) => {
    const stamp = ticket();
    proof = null;
    if (!retainCatalog) { catalog = null; ++searchRequest; }
    void invoke('invalidate_model_work',{ticket:stamp,retainCatalog}).catch(error => {
      if (current(stamp)) update({error:modelError(error)});
    });
  };
  const clearTarget = (preset: string, endpoint: string) => {
    revoke(false);
    const custom = state.presets.find(item => item.id === preset)?.custom_endpoint;
    update({stage:'entry',preset,address:endpoint,reuse:reuse(preset, custom ? endpoint : null),query:'',model:'',
      suggestions:[],partial:false,checks:null,error:null});
  };
  return {
    confirmedSession() { return !disposed && state.stage === 'saved' ? session : null; },
    async open() {
      if (disposed || state.stage === 'saving') return;
      const init = ++mount;
      if (session !== null) close(session);
      session = catalog = proof = null;
      saved = null; ++revision; ++searchRequest;
      update(initialModelView());
      try {
        const result = opening(await invoke('open_model_setup'));
        if (disposed || init !== mount) { close(result.session); return; }
        session = result.session; revision = 0; saved = result.previous;
        update({stage:'entry',presets:result.presets,preset:result.initial.id,address:saved?.address ?? '',
          model:saved?.model ?? '',reuse:saved !== null,lost:result.lost});
      } catch (error) { if (init === mount) update({stage:'unavailable',error:modelError(error)}); }
    },
    service(preset: string) {
      if (editable() && state.presets.some(item => item.id === preset))
        clearTarget(preset, saved?.preset === preset ? saved.address ?? '' : '');
    },
    address(value: string) { if (editable()) clearTarget(state.preset,value); },
    keyChanged() { if (editable()) clearTarget(state.preset,state.address); },
    async discover(key: string) {
      if (!editable() || !target()) return false;
      if (target()?.custom_endpoint && !state.address) { update({error:'errors.model.address'}); return false; }
      if (!key && !state.reuse) { update({error:'errors.model.missingKey'}); return false; }
      const stamp = ticket();
      catalog = proof = null; ++searchRequest;
      update({stage:'discovering',suggestions:[],checks:null,query:'',model:'',partial:false,error:null});
      try {
        const result = catalogPage(await invoke('discover_model_choices',{
          ticket:stamp,preset:state.preset,address:address(),apiKey:key || null,
        }),stamp.revision);
        if (!current(stamp)) return false;
        catalog = stamp.revision;
        update({...result,stage:'models',model:(state.reuse ? saved?.model : null) ?? result.suggestions[0] ?? ''});
        return true;
      } catch (error) { failed(stamp,'entry',error); return false; }
    },
    async search(query: string) {
      if (!editable() || catalog === null) return;
      const id = ++searchRequest, snapshot = catalog;
      update({query,suggestions:[]});
      try {
        const result = suggestions(await invoke('search_model_choices',{session,catalog:snapshot,query}));
        if (!disposed && id === searchRequest && catalog === snapshot) update({suggestions:result});
      } catch (error) { if (id === searchRequest && catalog === snapshot) update({error:modelError(error)}); }
    },
    pick(model: string) {
      if (!editable() || catalog === null) return;
      revoke(true); update({model,stage:'models',checks:null,error:null});
    },
    async check(retest: boolean) {
      if (!editable() || catalog === null || !['models','review'].includes(state.stage)) return;
      if (!state.model.trim() || state.model.trim() !== state.model) { update({error:'errors.model.model'}); return; }
      const stamp = ticket(); proof = null;
      update({stage:'checking',checks:null,error:null});
      try {
        const result = flags(await invoke('check_model_choice',{ticket:stamp,catalog,model:state.model,retest}));
        if (!current(stamp)) return;
        proof = stamp.revision; update({stage:'review',checks:result});
      } catch (error) { failed(stamp,'models',error); }
    },
    async save() {
      if (!editable() || state.stage !== 'review' || proof === null) return;
      const stamp = ticket();
      update({stage:'saving',error:null});
      try {
        const result = confirmation(await invoke('save_model_choice',{ticket:stamp,proof}),state.preset,address(),state.model);
        if (!current(stamp)) return;
        saved = result.saved; proof = catalog = null; ++searchRequest;
        update({stage:'saved',retained:result.retained,reuse:true,address:saved.address ?? '',suggestions:[]});
      } catch (error) { failed(stamp,'review',error); }
    },
    dispose() {
      disposed = true; ++mount; ++revision; ++searchRequest;
      if (session !== null) close(session);
      session = catalog = proof = null; saved = null;
    },
  };
}
