import type {MessageKey} from './locale-display.ts';

export type DiagnosticsView = {pending: boolean; notice: MessageKey | null};

export const initialDiagnostics: DiagnosticsView = {pending: false, notice: null};

const unknown = 'settings.diagnostics.unknown';

function receiptNotice(value: unknown): MessageKey {
  if (!value || typeof value !== 'object' || !('kind' in value)) return unknown;
  const count = Object.keys(value).length;
  if (count === 1) {
    switch (value.kind) {
      case 'saved': return 'settings.diagnostics.saved';
      case 'cancelled': return 'settings.diagnostics.cancelled';
      case 'busy': return 'settings.diagnostics.busy';
      default: return unknown;
    }
  }
  if (count !== 2 || value.kind !== 'not_saved' || !('reason' in value)) return unknown;
  switch (value.reason) {
    case 'changed': return 'settings.diagnostics.changed';
    case 'unavailable': return 'settings.diagnostics.unavailable';
    case 'unsupported': return 'settings.diagnostics.unsupported';
    case 'invalid_destination': return 'settings.diagnostics.invalidDestination';
    case 'destination_exists': return 'settings.diagnostics.destinationExists';
    default: return unknown;
  }
}

export function createDiagnosticsExport(
  invoke: (command: 'export_diagnostics') => Promise<unknown>,
  notify: (view: DiagnosticsView) => void,
) {
  let active = true;
  let pending = false;

  return {
    async save() {
      if (!active || pending) return;
      pending = true;
      notify({pending, notice: 'settings.diagnostics.waiting'});
      let notice: MessageKey;
      try {
        notice = receiptNotice(await invoke('export_diagnostics'));
      } catch {
        notice = unknown;
      }
      pending = false;
      if (active) notify({pending, notice});
    },
    dispose() { active = false; },
  };
}
