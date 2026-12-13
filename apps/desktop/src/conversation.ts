import type {UiLocale} from './i18n/LanguagePreferencePort.ts';
import type {MessageKey} from './locale-display.ts';
import type {ModelInvoke} from './model-wire.ts';
import {memoryProblem} from './memory-controller.ts';
import {isMeter,isReply,isReview,isUndo,record,sameKey,type Meter,type Review,type ReviewKey,type TaskReply,type UndoReply} from './conversation-wire.ts';

type Pending = {message:string; task:string | null; text:string; meter:Meter[]; review:Review | null; stopping:boolean};
export type Turn = {message:string; reply:TaskReply | null; error:MessageKey | null; undo:UndoReply | null};
export type ConversationView = {pending:Pending | null; turns:Turn[]; undoing:string | null; error:MessageKey | null; notice:MessageKey | null};
export const initialConversation = ():ConversationView => ({pending:null,turns:[],undoing:null,error:null,notice:null});
export const undoable = (turn:Turn) => turn.reply?.can_undo === true && (!turn.undo || turn.undo.conflicts.length > 0);

function problem(reason:unknown):MessageKey {
  switch (reason) {
    case 'busy': return 'errors.chat.busy';
    case 'changed': return 'errors.folder.changed';
    case 'invalid_message': return 'errors.chat.message';
    default: return 'errors.chat.unavailable';
  }
}

export function createConversation(binding:{session:number;folderId:number;locale:UiLocale}, invoke:ModelInvoke,
  channel:(receive:(notice:unknown) => void) => unknown, notify:(view:ConversationView) => void) {
  const {session,folderId,locale} = binding;
  let live = true, generation = 0;
  let view = initialConversation();
  function update(patch:Partial<ConversationView>) {
    if (live) { view = {...view,...patch}; notify(view); }
  }
  function pending(patch:Partial<Pending>) {
    if (view.pending) update({pending:{...view.pending,...patch}});
  }
  const currentTask = () => view.pending?.task;
  async function stopTask(task:string) {
    try { await invoke('stop_folder_task',{session,folderId,task}); }
    catch (error) {
      if (live && view.pending?.task === task) {
        pending({stopping:false});
        update({error:problem(error)});
      }
    }
  }
  async function stop() {
    if (!live || !view.pending || view.pending.stopping) return;
    const {task} = view.pending;
    pending({stopping:true,review:null});
    if (task) await stopTask(task);
  }
  return {
    async send(message:string) {
      if (!live || view.pending || view.undoing) return;
      if (!message.trim() || new TextEncoder().encode(message).length > 65536) {
        update({error:'errors.chat.message'}); return;
      }
      const mine = ++generation;
      update({error:null,notice:null,pending:{message,task:null,text:'',meter:[],review:null,stopping:false}});
      let reply:TaskReply | null = null, error:MessageKey | null = null;
      try {
        const notices = channel(notice => {
          if (!record(notice) || mine !== generation || !view.pending) return;
          const current = view.pending;
          if (notice.kind === 'started' && !current.task && typeof notice.task === 'string' && notice.task) {
            if (!live) { void stopTask(notice.task); return; }
            pending({task:notice.task});
            if (current.stopping) void stopTask(notice.task);
          } else if (live && current.task && !current.stopping) {
            if (notice.kind === 'text' && typeof notice.text === 'string') pending({text:current.text + notice.text});
            if (notice.kind === 'usage' && isMeter(notice.reading)) pending({meter:[...current.meter,notice.reading]});
            if (notice.kind === 'review') {
              if (!isReview(notice.preview)) { update({error:'errors.chat.review'}); void stop(); }
              else if (notice.preview.key.task === current.task) pending({review:notice.preview});
            }
          }
        });
        const result = await invoke('send_folder_message',{session,folderId,locale,message,notices});
        const expected = currentTask();
        if (!expected && record(result) && 'memory' in result) {
          if (!live || mine !== generation) return false;
          ++generation;
          const saved = result.memory === 'saved';
          const error = result.memory === 'clarify' ? 'errors.memory.separate' : memoryProblem(result.reason);
          update({pending:null,notice:saved ? 'settings.memory.savedHere' : null,error:saved ? null : error});
          return saved;
        }
        if (isReply(result) && (!expected || result.task === expected)) reply = result;
        else error = problem('changed');
      } catch (reason) { error = problem(reason); }
      if (mine === generation) {
        ++generation;
        update({pending:null,turns:[...view.turns,{message,reply,error,undo:null}]});
      }
      return live && reply !== null;
    },
    stop,
    async answer(key:ReviewKey, approve:boolean) {
      const review = view.pending?.review;
      if (!live || !review || !sameKey(review.key,key)) return;
      const mine = generation;
      pending({review:null});
      try {
        if (await invoke('answer_move_review',{session,folderId,key:review.key,approve}) !== true) throw Error();
      } catch {
        if (live && mine === generation && view.pending) { update({error:'errors.chat.review'}); await stop(); }
      }
    },
    async undo(task:string) {
      if (!live || view.pending || view.undoing || !view.turns.some(turn => turn.reply?.task === task && undoable(turn))) return;
      update({undoing:task,error:null});
      try {
        const result = await invoke('undo_folder_task',{session,folderId,task});
        if (!isUndo(result)) throw Error();
        update({turns:view.turns.map(turn => turn.reply?.task === task ? {...turn,undo:result} : turn)});
      } catch (error) { update({error:problem(error)}); }
      finally { update({undoing:null}); }
    },
    dispose() {
      if (!live) return;
      live = false;
      if (view.pending?.task && !view.pending.stopping) void stopTask(view.pending.task);
    },
  };
}
