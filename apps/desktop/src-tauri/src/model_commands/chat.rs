use std::sync::{Arc, Mutex, PoisonError, Weak};

use tauri::{State, ipc::Channel};
use thalion_core::store::{MemoryEntry, MemoryIntent, MemoryScope, UiLanguage};
use thalion_core::tool::CancelToken;

use super::ModelHost;
use crate::folder_task::memory::{
    MemoryChange, MemoryCommandError, MemoryInboxChange, MemoryInboxView,
};
use crate::folder_task::{
    FolderConversation, ReviewKey, TaskError, TaskNotice, TaskReply, UndoReply,
};

#[derive(Default)]
pub(crate) struct Document(Mutex<(CancelToken, Weak<FolderConversation>)>);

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

    pub(crate) fn stop_active(&self) -> bool {
        let page = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if page.0.is_cancelled() {
            return false;
        }
        page.1.upgrade().is_some_and(|chat| chat.stop_active())
    }

    pub(crate) fn checkpoint_gc_source(
        &self,
    ) -> Option<(
        Arc<thalion_tools::FileCheckpointStore>,
        Arc<FolderConversation>,
    )> {
        let chat = {
            let page = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if page.0.is_cancelled() {
                return None;
            }
            page.1.upgrade()
        }?;
        let store = chat.checkpoint_gc_store()?;
        Some((store, chat))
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

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(crate) enum ChatReceipt {
    Task(Box<TaskReply>),
    Memory(MemoryReceipt),
}

#[derive(serde::Serialize)]
#[serde(tag = "memory", rename_all = "snake_case")]
pub(crate) enum MemoryReceipt {
    Saved,
    Rejected { reason: MemoryCommandError },
    Clarify,
}

async fn remember(chat: &Arc<FolderConversation>, message: &str) -> Option<MemoryReceipt> {
    let content = match chat.memory_intent(message)? {
        MemoryIntent::Save(content) => content,
        MemoryIntent::Clarify => return Some(MemoryReceipt::Clarify),
        MemoryIntent::Sensitive => {
            return Some(MemoryReceipt::Rejected {
                reason: MemoryCommandError::Sensitive,
            });
        }
    };
    let result = chat
        .change_memory(MemoryChange::Add {
            scope: MemoryScope::Workspace,
            content: content.to_owned(),
        })
        .await;
    Some(match result {
        Ok(()) => MemoryReceipt::Saved,
        Err(reason) => MemoryReceipt::Rejected { reason },
    })
}

#[tauri::command]
pub(crate) async fn send_folder_message(
    host: State<'_, ModelHost>,
    jobs: State<'_, crate::jobs_host::JobsHost>,
    session: u32,
    folder_id: u32,
    message: String,
    locale: UiLanguage,
    notices: Channel<TaskNotice>,
) -> Result<ChatReceipt, TaskError> {
    if message.len() > 64 * 1024 {
        return Err(TaskError::InvalidMessage);
    }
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
    if let Some(receipt) = remember(&chat, &message).await {
        return Ok(ChatReceipt::Memory(receipt));
    }
    chat.send(
        &model,
        message,
        locale,
        move |notice| notices.send(notice).is_ok(),
        jobs.inner(),
        host.auto_extract_flag(),
    )
    .await
    .map(|reply| ChatReceipt::Task(Box::new(reply)))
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

#[tauri::command]
pub(crate) async fn read_memory_inbox(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
) -> Result<MemoryInboxView, MemoryCommandError> {
    folder(&host, session, folder_id)
        .await?
        .read_memory_inbox(host.auto_extract_flag())
        .await
}

#[tauri::command]
pub(crate) async fn change_memory_inbox(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: u32,
    change: MemoryInboxChange,
) -> Result<(), MemoryCommandError> {
    folder(&host, session, folder_id)
        .await?
        .change_memory_inbox(change, host.auto_extract_setter())
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use thalion_tools::SelectedWorkspace;

    #[test]
    fn emergency_foreground_stop_follows_the_live_document_without_closing_it() {
        let profile = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let host = ModelHost::new(profile.path().to_owned());
        let chat = Arc::new(FolderConversation::new(
            SelectedWorkspace::select(profile.path(), folder.path()).unwrap(),
        ));
        let cancel = chat.install_test_activity();
        let document = host.job_document();
        let current = document.current();
        assert!(document.bind(&current, &chat));

        assert!(host.stop_active_task());
        assert!(cancel.is_cancelled());
        assert!(!host.stop_active_task());
    }

    #[test]
    fn checkpoint_gc_source_remains_bound_to_the_conversation_that_owns_its_store() {
        let profile = tempfile::tempdir().unwrap();
        let first_folder = tempfile::tempdir().unwrap();
        let second_folder = tempfile::tempdir().unwrap();
        let first = Arc::new(FolderConversation::new(
            SelectedWorkspace::select(profile.path(), first_folder.path()).unwrap(),
        ));
        let second = Arc::new(FolderConversation::new(
            SelectedWorkspace::select(profile.path(), second_folder.path()).unwrap(),
        ));
        let document = Document::default();
        let first_page = CancelToken::new();
        assert!(document.bind(&first_page, &first));
        let (store, protected_source) = document.checkpoint_gc_source().unwrap();
        drop(store);

        let first_task = "protected-from-first-conversation".to_owned();
        let second_task = "protected-from-second-conversation".to_owned();
        first.add_test_undoable_task(first_task.clone());
        second.add_test_undoable_task(second_task.clone());
        assert!(
            protected_source
                .checkpoint_gc_protected_tasks()
                .contains(&first_task)
        );
        assert!(
            !protected_source
                .checkpoint_gc_protected_tasks()
                .contains(&second_task)
        );
        let second_page = CancelToken::new();
        assert!(document.bind(&second_page, &second));

        let (_, second_source) = document.checkpoint_gc_source().unwrap();
        assert!(
            protected_source
                .checkpoint_gc_protected_tasks()
                .contains(&first_task)
        );
        assert!(
            second_source
                .checkpoint_gc_protected_tasks()
                .contains(&second_task)
        );
    }

    #[tokio::test]
    async fn automatic_extraction_flag_survives_document_reset() {
        let profile = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let host = ModelHost::new(profile.path().to_owned());
        assert!((host.auto_extract_flag())());
        let open = |path: &std::path::Path| {
            Arc::new(FolderConversation::new(
                SelectedWorkspace::select(profile.path(), path).unwrap(),
            ))
        };
        let first_chat = open(first.path());
        let document = host.document.current();
        assert!(host.document.bind(&document, &first_chat));
        (host.auto_extract_setter())(false);
        host.reset_document();
        assert!(!(host.auto_extract_flag())());
        assert_eq!(
            first_chat
                .read_memory_inbox(host.auto_extract_flag())
                .await
                .unwrap_err(),
            MemoryCommandError::Changed
        );
        assert_eq!(
            first_chat
                .change_memory_inbox(
                    MemoryInboxChange::SetAutoExtract { enabled: true },
                    host.auto_extract_setter()
                )
                .await,
            Err(MemoryCommandError::Changed)
        );
        let second_chat = open(second.path());
        assert!(
            !second_chat
                .read_memory_inbox(host.auto_extract_flag())
                .await
                .unwrap()
                .auto_extract_enabled
        );
        assert!(matches!(folder(&host, 1, 1).await, Err(TaskError::Changed)));
    }

    #[tokio::test]
    async fn local_save_is_scoped_and_a_closed_page_cannot_save_again() {
        let profile = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let open = |path: &std::path::Path| {
            Arc::new(FolderConversation::new(
                SelectedWorkspace::select(profile.path(), path).unwrap(),
            ))
        };
        let chat = open(folder.path());
        assert!(remember(&chat, "不要记住这句话").await.is_none());
        assert!(matches!(
            remember(&chat, "记住：password: synthetic-example").await,
            Some(MemoryReceipt::Rejected {
                reason: MemoryCommandError::Sensitive
            })
        ));
        assert!(matches!(
            remember(&chat, "记住：报告用蓝色").await,
            Some(MemoryReceipt::Saved)
        ));
        chat.close();
        assert!(matches!(
            remember(&chat, "记住：报告用黄色").await,
            Some(MemoryReceipt::Rejected {
                reason: MemoryCommandError::Changed
            })
        ));
        assert!(open(other.path()).read_memories().await.unwrap().is_empty());
        let rows = open(folder.path()).read_memories().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].content, "报告用蓝色");
    }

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
