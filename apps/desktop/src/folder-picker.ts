import type {MessageKey} from './locale-display.ts';
import type {ModelInvoke} from './model-wire.ts';

export type FolderView = {
  pending: boolean;
  folder: {id: number; displayPath: string; toolsAvailable: boolean; diagnosticsAvailable: boolean} | null;
  message: MessageKey | null;
  error: MessageKey | null;
};

export function initialFolder(): FolderView {
  return {pending:false, folder:null, message:null, error:null};
}

function readChoice(value: unknown): FolderView['folder'] {
  if (!value || typeof value !== 'object' || !('kind' in value)) throw Error();
  if (value.kind === 'cancelled') return null;
  if (value.kind === 'selected' && 'id' in value && typeof value.id === 'number' &&
      Number.isSafeInteger(value.id) && value.id > 0 && 'display_path' in value &&
      typeof value.display_path === 'string' && value.display_path &&
      'tools_available' in value && typeof value.tools_available === 'boolean') {
    return {
      id:value.id, displayPath:value.display_path, toolsAvailable:value.tools_available,
      diagnosticsAvailable:'diagnostics_available' in value && value.diagnostics_available === true,
    };
  }
  throw Error();
}

export function createFolderPicker(session: number, invoke: ModelInvoke, notify: (next: FolderView) => void) {
  let live = true;
  let view = initialFolder();
  const update = (patch: Partial<FolderView>) => {
    if (live) { view = {...view,...patch}; notify(view); }
  };
  return {
    async choose() {
      if (!live || view.pending) return;
      update({pending:true, message:null, error:null});
      try {
        const folder = readChoice(await invoke('choose_work_folder',{session}));
        update({pending:false, folder:folder ?? view.folder, message:folder ? 'onboarding.folder.selected' : 'onboarding.folder.cancelled'});
      } catch (error) {
        const reason = error === 'changed' ? 'errors.folder.changed' : error === 'restricted' ? 'errors.folder.restricted' :
          error === 'busy' ? 'errors.folder.busy' : 'errors.folder.unavailable';
        update({pending:false,error:reason});
      }
    },
    async release() {
      const folder = view.folder;
      if (!live || !folder || view.pending) return false;
      update({pending:true,error:null});
      try {
        if (await invoke('leave_work_folder',{session,folderId:folder.id}) !== true) throw Error();
        update({pending:false,folder:null,message:null});
        return live;
      } catch {
        update({pending:false,error:'errors.folder.changed'});
        return false;
      }
    },
    leave() {
      if (!live) return;
      live = false;
      void invoke('leave_work_folder',{session}).catch(() => {});
    },
    dispose() { live = false; },
  };
}
