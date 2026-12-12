use std::sync::{Arc, Mutex, PoisonError, Weak};

use tauri::{State, ipc::Channel};
use thalion_core::store::{MemoryEntry, UiLanguage};
use thalion_core::tool::CancelToken;

use super::ModelHost;
use crate::folder_task::memory::{MemoryChange, MemoryCommandError};
use crate::folder_task::{
    FolderConversation, ReviewKey, TaskError, TaskNotice, TaskReply, UndoReply,
};

#[derive(Default)]
pub(super) struct Document(Mutex<(CancelToken, Weak<FolderConversation>)>);

impl Document {
    pub(super) fn current(&self) -> CancelToken {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .clone()
    }

    pub(super) fn bind(&self, document: &CancelToken, chat: &Arc<FolderConversation>) -> bool {
        let mut page = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if document.is_cancelled() {
            return false;
        }
        page.1 = Arc::downgrade(chat);
        true
    }

    pub(super) fn reset(&self) {
        let mut page = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        page.0.cancel();
        if let Some(chat) = page.1.upgrade() {
            chat.close();
        }
        *page = Default::default();
    }
}

async fn folder(
    host: &ModelHost,
    session: u32,
    folder: u32,
) -> Result<Arc<FolderConversation>, TaskError> {
    let state = host.state.lock().await;
    if state.document.is_cancelled() {
        return Err(TaskError::Changed);
    }
    state.folder.conversation(session, folder)
}

#[tauri::command]
pub(crate) async fn send_folder_message(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
    message: String,
    locale: UiLanguage,
    notices: Channel<TaskNotice>,
) -> Result<TaskReply, TaskError> {
    let (model, chat) = {
        let state = host.state.lock().await;
        if state.document.is_cancelled() {
            return Err(TaskError::Changed);
        }
        (
            state.active.clone().ok_or(TaskError::Changed)?,
            state.folder.conversation(session, folder_id)?,
        )
    };
    chat.send(&model, message, locale, move |notice| {
        notices.send(notice).is_ok()
    })
    .await
}

#[tauri::command]
pub(crate) async fn stop_folder_task(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
    task: String,
) -> Result<bool, TaskError> {
    Ok(folder(&host, session, folder_id).await?.stop(&task))
}

#[tauri::command]
pub(crate) async fn answer_move_review(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
    key: ReviewKey,
    approve: bool,
) -> Result<bool, TaskError> {
    Ok(folder(&host, session, folder_id)
        .await?
        .answer(&key, approve))
}

#[tauri::command]
pub(crate) async fn undo_folder_task(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
    task: String,
) -> Result<UndoReply, TaskError> {
    folder(&host, session, folder_id).await?.undo(&task).await
}

#[tauri::command]
pub(crate) async fn read_confirmed_memories(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
) -> Result<Vec<MemoryEntry>, MemoryCommandError> {
    folder(&host, session, folder_id)
        .await?
        .read_memories()
        .await
}

#[tauri::command]
pub(crate) async fn change_confirmed_memory(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
    change: MemoryChange,
) -> Result<(), MemoryCommandError> {
    folder(&host, session, folder_id)
        .await?
        .change_memory(change)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use thalion_tools::SelectedWorkspace;

    #[test]
    fn navigation_closes_the_current_folder_and_late_binds_cannot_revive_it() {
        let profile = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let chat = Arc::new(FolderConversation::new(
            SelectedWorkspace::select(profile.path(), folder.path()).unwrap(),
        ));
        let document = Document::default();
        let old_page = document.current();
        assert!(document.bind(&old_page, &chat));
        document.reset();
        assert!(old_page.is_cancelled());
        assert!(!document.current().is_cancelled());
        assert!(!document.bind(&old_page, &chat));
        assert!(!chat.pause_for_picker());
    }
}
