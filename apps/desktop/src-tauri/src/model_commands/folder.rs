use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FilePath};
use thalion_tools::SelectedWorkspace;
use tokio::sync::oneshot;

use super::ModelHost;
use crate::folder_task::{FolderConversation, TaskError};

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FolderError {
    Busy,
    Changed,
    Restricted,
    Unavailable,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum FolderReply {
    Cancelled,
    Selected {
        id: u32,
        display_path: String,
        tools_available: bool,
        diagnostics_available: bool,
    },
}

#[derive(Default)]
pub(super) struct FolderGate {
    model: Option<u32>,
    tools_available: bool,
    pending: Option<u32>,
    generation: u32,
    selected: Option<(u32, Arc<FolderConversation>)>,
}

impl FolderGate {
    pub(super) fn confirm(&mut self, session: u32, tools_available: bool) {
        self.activate(Some(session));
        self.tools_available = tools_available;
    }

    pub(super) fn activate(&mut self, model: Option<u32>) {
        self.model = model;
        self.tools_available = false;
        if let Some((_, chat)) = self.selected.take() {
            chat.close();
        }
    }

    pub(super) fn leave(&mut self, session: u32) -> bool {
        if self.model != Some(session) {
            return false;
        }
        self.activate(None);
        true
    }

    fn release_choice(&mut self, session: u32, folder: u32) -> bool {
        if self.model != Some(session) || self.pending.is_some() {
            return false;
        }
        if let Some((_, chat)) = self.selected.take_if(|(id, _)| *id == folder) {
            chat.close();
            return true;
        }
        false
    }

    fn begin(&mut self, session: u32) -> Result<(), FolderError> {
        if self.model != Some(session) {
            return Err(FolderError::Changed);
        }
        if self.pending.is_some()
            || self
                .selected
                .as_ref()
                .is_some_and(|(_, chat)| !chat.pause_for_picker())
        {
            return Err(FolderError::Busy);
        }
        self.pending = Some(session);
        Ok(())
    }

    fn finish(
        &mut self,
        session: u32,
        result: Result<Option<SelectedWorkspace>, FolderError>,
    ) -> Result<FolderReply, FolderError> {
        if self.pending != Some(session) {
            return Err(FolderError::Changed);
        }
        self.pending = None;
        if self.model != Some(session) {
            return Err(FolderError::Changed);
        }
        let choice = result.and_then(|folder| {
            folder
                .map(|folder| {
                    self.generation
                        .checked_add(1)
                        .map(|id| (id, folder))
                        .ok_or(FolderError::Unavailable)
                })
                .transpose()
        });
        let (id, folder) = match choice {
            Ok(Some(choice)) => choice,
            other => {
                if let Some((_, chat)) = &self.selected {
                    chat.resume_after_picker();
                }
                return other.map(|_| FolderReply::Cancelled);
            }
        };
        let display_path = folder.path().display().to_string();
        if let Some((_, old)) = self
            .selected
            .replace((id, Arc::new(FolderConversation::new(folder))))
        {
            old.close();
        }
        self.generation = id;
        Ok(FolderReply::Selected {
            id,
            display_path,
            tools_available: self.tools_available,
            diagnostics_available: super::diagnostics::supported(std::env::consts::OS),
        })
    }

    pub(super) fn conversation(
        &self,
        session: u32,
        id: u32,
    ) -> Result<Arc<FolderConversation>, TaskError> {
        if self.model != Some(session) {
            return Err(TaskError::Changed);
        }
        if self.pending.is_some() {
            return Err(TaskError::Busy);
        }
        self.selected
            .as_ref()
            .filter(|(current, _)| *current == id)
            .map(|(_, chat)| chat.clone())
            .ok_or(TaskError::Changed)
    }

    pub(super) fn diagnostic_conversation(&self) -> Option<&Arc<FolderConversation>> {
        if self.pending.is_some() || self.model.is_none() {
            return None;
        }
        self.selected.as_ref().map(|(_, chat)| chat)
    }
}

async fn directory_from_dialog(window: WebviewWindow) -> Result<Option<PathBuf>, FolderError> {
    let (send, receive) = oneshot::channel();
    let parent = window.clone();
    window
        .run_on_main_thread(move || {
            parent
                .dialog()
                .file()
                .set_parent(&parent)
                .pick_folder(move |selection| {
                    let _ = send.send(selection);
                });
        })
        .map_err(|_| FolderError::Unavailable)?;
    match receive.await.map_err(|_| FolderError::Unavailable)? {
        None => Ok(None),
        Some(FilePath::Path(path)) => Ok(Some(path)),
        Some(FilePath::Url(_)) => Err(FolderError::Unavailable),
    }
}

pub(crate) enum DirectorySource {
    System,
    #[cfg(feature = "native-smoke")]
    Fixture(SelectedWorkspace),
}

impl DirectorySource {
    async fn choose(&self, window: WebviewWindow) -> Result<Option<PathBuf>, FolderError> {
        match self {
            Self::System => directory_from_dialog(window).await,
            #[cfg(feature = "native-smoke")]
            Self::Fixture(folder) => Ok(Some(folder.path().to_owned())),
        }
    }
}

#[tauri::command]
pub(crate) async fn choose_work_folder(
    window: WebviewWindow,
    host: State<'_, ModelHost>,
    source: State<'_, DirectorySource>,
    session: u32,
) -> Result<FolderReply, FolderError> {
    {
        let mut state = host.state.lock().await;
        if state.document.is_cancelled() {
            return Err(FolderError::Changed);
        }
        state.folder.begin(session)?;
    }
    let home = host.home.clone();
    let result = async {
        let Some(path) = source.choose(window).await? else {
            return Ok(None);
        };
        tauri::async_runtime::spawn_blocking(move || SelectedWorkspace::select(&home, &path))
            .await
            .map_err(|_| FolderError::Unavailable)?
            .map(Some)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::PermissionDenied => FolderError::Restricted,
                _ => FolderError::Unavailable,
            })
    }
    .await;
    let mut state = host.state.lock().await;
    if state.document.is_cancelled() {
        state.folder.leave(session);
    }
    let reply = state.folder.finish(session, result)?;
    if let FolderReply::Selected { id, .. } = &reply {
        let chat = state
            .folder
            .conversation(session, *id)
            .map_err(|_| FolderError::Changed)?;
        if !host.document.bind(&state.document, &chat) {
            state.folder.leave(session);
            return Err(FolderError::Changed);
        }
    }
    Ok(reply)
}

#[tauri::command]
pub(crate) async fn leave_work_folder(
    host: State<'_, ModelHost>,
    session: u32,
    folder_id: Option<u32>,
) -> Result<bool, FolderError> {
    let mut state = host.state.lock().await;
    Ok(match folder_id {
        Some(id) => state.folder.release_choice(session, id),
        None => state.folder.leave(session),
    })
}

impl Drop for FolderGate {
    fn drop(&mut self) {
        self.activate(None);
    }
}

#[cfg(test)]
mod tests;
