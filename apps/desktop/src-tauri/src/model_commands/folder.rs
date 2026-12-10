use std::path::PathBuf;

use serde::Serialize;
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FilePath};
use thalion_tools::SelectedWorkspace;
use tokio::sync::oneshot;

use super::ModelHost;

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
    Selected { id: u32, display_path: String },
}

#[derive(Default)]
pub(super) struct FolderGate {
    model: Option<u32>,
    pending: Option<u32>,
    generation: u32,
    selected: Option<(u32, SelectedWorkspace)>,
}

impl FolderGate {
    pub(super) fn activate(&mut self, model: Option<u32>) {
        self.model = model;
        self.selected = None;
    }

    pub(super) fn leave(&mut self, session: u32) -> bool {
        if self.model != Some(session) {
            return false;
        }
        self.activate(None);
        true
    }

    fn begin(&mut self, session: u32) -> Result<(), FolderError> {
        if self.model != Some(session) {
            return Err(FolderError::Changed);
        }
        if self.pending.is_some() {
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
        let Some(folder) = result? else {
            return Ok(FolderReply::Cancelled);
        };
        let id = self
            .generation
            .checked_add(1)
            .ok_or(FolderError::Unavailable)?;
        let display_path = folder.path().display().to_string();
        self.selected = Some((id, folder));
        self.generation = id;
        Ok(FolderReply::Selected { id, display_path })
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

#[tauri::command]
pub(crate) async fn choose_work_folder(
    window: WebviewWindow,
    host: State<'_, ModelHost>,
    session: u32,
) -> Result<FolderReply, FolderError> {
    host.state.lock().await.folder.begin(session)?;
    let home = host.home.clone();
    let result = async {
        let Some(path) = directory_from_dialog(window).await? else {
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
    host.state.lock().await.folder.finish(session, result)
}

#[tauri::command]
pub(crate) async fn leave_work_folder(
    host: State<'_, ModelHost>,
    session: u32,
) -> Result<bool, FolderError> {
    Ok(host.state.lock().await.folder.leave(session))
}

#[cfg(test)]
mod tests;
