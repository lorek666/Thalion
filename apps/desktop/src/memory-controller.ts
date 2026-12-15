import {record} from './conversation-wire.ts';
import type {MessageKey} from './locale-display.ts';
import type {ModelInvoke} from './model-wire.ts';

export type MemoryScope = 'workspace' | 'global';
export type MemoryRow = {id: string; scope: MemoryScope; content: string};
export type MemoryChange = {action: 'add'; scope: MemoryScope; content: string}
  | {action: 'replace'; id: string; expected: string; content: string}
  | {action: 'edit'; id: string; content: string} | {action: 'delete'; id: string};
export type MemoryInboxChange = {action: 'confirm'; id: string; expected: string; edited: string | null}
  | {action: 'dismiss'; id: string; expected: string} | {action: 'set_auto_extract'; enabled: boolean};
type Selection = {session: number; folderId: number};
type MemoryView = {busy: boolean; rows: MemoryRow[] | null; error: MessageKey | null; updated: boolean;
  autoExtractEnabled: boolean | null; candidates: MemoryRow[] | null};

export const initialMemory: MemoryView = {busy: false, rows: null, error: null, updated: false,
  autoExtractEnabled: null, candidates: null};
const errors = new Map<unknown, MessageKey>([
  ['changed', 'errors.memory.changed'], ['busy', 'errors.memory.busy'],
  ['invalid_content', 'errors.memory.content'], ['sensitive', 'errors.memory.sensitive'],
  ['scope_full', 'errors.memory.full'], ['missing', 'errors.memory.missing'],
]);

export function memoryProblem(reason: unknown): MessageKey {
  return errors.get(reason) ?? 'errors.memory.unavailable';
}

export function validMemory(content: string): boolean {
  const trimmed = content.trim();
  return trimmed.length > 0 && Array.from(trimmed).length <= 500;
}

export function parseMemories(value: unknown): MemoryRow[] {
  if (!Array.isArray(value) || value.length > 1000) throw Error('invalid memory list');
  const rows = value.map((item: unknown): MemoryRow => {
    if (!record(item) || typeof item.id !== 'string' || !/^[0-7][0-9A-HJKMNP-TV-Z]{25}$/u.test(item.id)
      || (item.scope !== 'workspace' && item.scope !== 'global')
      || typeof item.content !== 'string' || !validMemory(item.content)) throw Error('invalid memory');
    return {id: item.id, scope: item.scope, content: item.content};
  });
  if (new Set(rows.map(row => row.id)).size !== rows.length) throw Error('duplicate memory');
  return rows;
}

export function parseMemoryInbox(value: unknown): {autoExtractEnabled: boolean; candidates: MemoryRow[]} {
  if (!record(value) || Object.keys(value).length !== 2 || typeof value.autoExtractEnabled !== 'boolean'
    || !Array.isArray(value.candidates) || value.candidates.some(item => !record(item)
      || Object.keys(item).length !== 3 || typeof item.content !== 'string'
      || Array.from(item.content).length > 500)) throw Error('invalid memory inbox');
  return {autoExtractEnabled: value.autoExtractEnabled, candidates: parseMemories(value.candidates)};
}

export function createMemoryPanel(selection: Selection, invoke: ModelInvoke, notify: (view: MemoryView) => void,
  withInbox = false) {
  let live = true;
  let view = initialMemory;
  function update(next: Partial<MemoryView>) {
    if (!live) return;
    view = {...view, ...next};
    notify(view);
  }
  async function read(updated: boolean) {
    try {
      const rows = parseMemories(await invoke('read_confirmed_memories', selection));
      if (!live) return;
      const inbox = withInbox ? await invoke('read_memory_inbox', selection) : null;
      update({rows, updated, ...(withInbox ? parseMemoryInbox(inbox) : {})});
    } catch (error) {
      update({rows: null, candidates: null, autoExtractEnabled: null, updated, error: memoryProblem(error)});
    } finally {
      update({busy: false});
    }
  }
  async function change(command: string, change: MemoryChange | MemoryInboxChange): Promise<boolean> {
    if (!live || view.busy) return false;
    update({busy: true, error: null, updated: false});
    try {
      if (await invoke(command, {...selection, change}) !== null) {
        throw Error('invalid memory receipt');
      }
    } catch (error) {
      update({busy: false, error: memoryProblem(error)});
      return false;
    }
    if (live) await read(true);
    return live;
  }
  return {
    async load() {
      if (!live || view.busy) return;
      update({busy: true, error: null, updated: false});
      await read(false);
    },
    change: (value: MemoryChange) => change('change_confirmed_memory', value),
    changeInbox: (value: MemoryInboxChange) => withInbox ? change('change_memory_inbox', value) : Promise.resolve(false),
    dispose() { live = false; },
  };
}
