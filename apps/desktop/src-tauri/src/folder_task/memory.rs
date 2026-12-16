use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use thalion_core::store::{
    ExplicitMemory, MemoryEntry, MemoryError, MemoryIntent, MemoryScope, memory_intent,
};

use super::{FolderConversation, TaskError};

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum MemoryChange {
    Add {
        scope: MemoryScope,
        content: String,
    },
    Edit {
        id: String,
        content: String,
    },
    Replace {
        id: String,
        expected: String,
        content: String,
    },
    Delete {
        id: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum MemoryInboxChange {
    Confirm {
        id: String,
        expected: String,
        edited: Option<String>,
    },
    Dismiss {
        id: String,
        expected: String,
    },
    SetAutoExtract {
        enabled: bool,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryInboxView {
    pub(crate) auto_extract_enabled: bool,
    pub(crate) candidates: Vec<MemoryEntry>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryCommandError {
    Changed,
    Busy,
    InvalidContent,
    Sensitive,
    ScopeFull,
    Missing,
    Unavailable,
}

impl From<TaskError> for MemoryCommandError {
    fn from(error: TaskError) -> Self {
        match error {
            TaskError::Changed => Self::Changed,
            TaskError::Busy => Self::Busy,
            TaskError::InvalidMessage | TaskError::Unavailable => Self::Unavailable,
        }
    }
}

impl From<MemoryError> for MemoryCommandError {
    fn from(error: MemoryError) -> Self {
        match error {
            MemoryError::InvalidContent => Self::InvalidContent,
            MemoryError::InvalidWorkspace => Self::Changed,
            MemoryError::Sensitive => Self::Sensitive,
            MemoryError::ScopeFull => Self::ScopeFull,
            MemoryError::Unavailable => Self::Unavailable,
        }
    }
}

impl FolderConversation {
    pub(crate) fn memory_intent<'a>(&self, message: &'a str) -> Option<MemoryIntent<'a>> {
        memory_intent(message, self.workspace.path())
    }

    pub(crate) async fn read_memories(
        self: &Arc<Self>,
    ) -> Result<Vec<MemoryEntry>, MemoryCommandError> {
        self.with_memory(|store| Ok(store.list_active()?)).await
    }

    pub(crate) async fn read_memory_inbox(
        self: &Arc<Self>,
        enabled: impl Fn() -> bool + Send + 'static,
    ) -> Result<MemoryInboxView, MemoryCommandError> {
        self.with_memory(move |store| {
            Ok(MemoryInboxView {
                auto_extract_enabled: enabled(),
                candidates: store.list_inbox()?,
            })
        })
        .await
    }

    pub(crate) async fn change_memory_inbox(
        self: &Arc<Self>,
        change: MemoryInboxChange,
        set_enabled: impl Fn(bool) + Send + 'static,
    ) -> Result<(), MemoryCommandError> {
        match change {
            MemoryInboxChange::SetAutoExtract { enabled } => {
                self.with_memory_access(
                    |_| Ok(()),
                    move |()| {
                        set_enabled(enabled);
                        Ok(())
                    },
                )
                .await
            }
            MemoryInboxChange::Confirm {
                id,
                expected,
                edited,
            } => {
                self.with_memory(move |store| {
                    let changed = store.confirm_inbox(
                        id.parse().map_err(|_| MemoryCommandError::Missing)?,
                        &expected,
                        edited.as_deref(),
                        SystemTime::now().into(),
                    )?;
                    changed.then_some(()).ok_or(MemoryCommandError::Missing)
                })
                .await
            }
            MemoryInboxChange::Dismiss { id, expected } => {
                self.with_memory(move |store| {
                    let changed = store.dismiss_inbox(
                        id.parse().map_err(|_| MemoryCommandError::Missing)?,
                        &expected,
                    )?;
                    changed.then_some(()).ok_or(MemoryCommandError::Missing)
                })
                .await
            }
        }
    }

    pub(crate) async fn change_memory(
        self: &Arc<Self>,
        change: MemoryChange,
    ) -> Result<(), MemoryCommandError> {
        let session = self.session.clone();
        self.with_memory(move |store| {
            let changed = match change {
                MemoryChange::Add { scope, content } => {
                    store.remember(scope, &content, SystemTime::now().into())?;
                    true
                }
                MemoryChange::Edit { id, content } => store.edit(
                    id.parse().map_err(|_| MemoryCommandError::Missing)?,
                    &content,
                    SystemTime::now().into(),
                )?,
                MemoryChange::Replace {
                    id,
                    expected,
                    content,
                } => store.supersede(
                    &session,
                    id.parse().map_err(|_| MemoryCommandError::Missing)?,
                    &expected,
                    &content,
                    SystemTime::now().into(),
                )?,
                MemoryChange::Delete { id } => {
                    store.delete(id.parse().map_err(|_| MemoryCommandError::Missing)?)?
                }
            };
            changed.then_some(()).ok_or(MemoryCommandError::Missing)
        })
        .await
    }

    async fn with_memory<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&mut ExplicitMemory) -> Result<T, MemoryCommandError> + Send + 'static,
    ) -> Result<T, MemoryCommandError> {
        self.with_memory_access(
            |chat| {
                ExplicitMemory::open_at(chat.workspace.application_home(), chat.workspace.path())
                    .map_err(Into::into)
            },
            move |mut store| operation(&mut store),
        )
        .await
    }

    async fn with_memory_access<R: Send + 'static, T: Send + 'static>(
        self: &Arc<Self>,
        prepare: impl FnOnce(&Self) -> Result<R, MemoryCommandError> + Send + 'static,
        operation: impl FnOnce(R) -> Result<T, MemoryCommandError> + Send + 'static,
    ) -> Result<T, MemoryCommandError> {
        let exclusive = self
            .history
            .clone()
            .try_lock_owned()
            .map_err(|_| MemoryCommandError::Busy)?;
        let chat = self.clone();
        tokio::task::spawn_blocking(move || {
            let _exclusive = exclusive;
            if chat
                .state
                .lock()
                .map_err(|_| MemoryCommandError::Unavailable)?
                .closed
            {
                return Err(MemoryCommandError::Changed);
            }
            chat.workspace
                .verify_location()
                .map_err(|_| MemoryCommandError::Changed)?;
            let prepared = prepare(&chat)?;
            chat.workspace
                .verify_location()
                .map_err(|_| MemoryCommandError::Changed)?;
            let state = chat
                .state
                .lock()
                .map_err(|_| MemoryCommandError::Unavailable)?;
            if state.closed {
                return Err(MemoryCommandError::Changed);
            }
            if state.picking || state.live.is_some() {
                return Err(MemoryCommandError::Busy);
            }
            operation(prepared)
        })
        .await
        .map_err(|_| MemoryCommandError::Unavailable)?
    }
}
