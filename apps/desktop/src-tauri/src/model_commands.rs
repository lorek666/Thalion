use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::State;
use thalion_core::provider::{ModelInfo, SelfCheckReport};
use thalion_core::tool::CancelToken;
use thalion_providers::desktop::{
    CheckedChoice, ConfiguredModel, ConnectionError, DiscoveredChoice, ModelChoice, ModelSetup,
    Preset, SavedChoice, presets,
};
use tokio::sync::Mutex;

use crate::model_editor::{Editor, Superseded, Ticket};
pub(crate) mod chat;
pub(crate) mod diagnostics;
pub(crate) mod folder;

type Reply<T> = Result<T, ConnectionError>;

impl From<Superseded> for ConnectionError {
    fn from(_: Superseded) -> Self {
        Self::Changed
    }
}

#[derive(Default)]
struct WindowState {
    document: CancelToken,
    editor: Editor<Arc<ModelSetup>, Arc<DiscoveredChoice>, CheckedChoice>,
    active: Option<Arc<ConfiguredModel>>,
    folder: folder::FolderGate,
}

impl WindowState {
    fn close_model_page(&mut self, session: u32) -> bool {
        let closed_editor = self.editor.close(session);
        let left_folder = self.folder.leave(session);
        closed_editor || left_folder
    }
}

pub(crate) struct ModelHost {
    document: Arc<chat::Document>,
    home: PathBuf,
    auto_extract_enabled: Arc<AtomicBool>,
    state: Arc<Mutex<WindowState>>,
    diagnostic_picker: Mutex<()>,
}

impl ModelHost {
    pub(crate) fn new(home: PathBuf) -> Self {
        Self {
            document: Arc::new(chat::Document::default()),
            home,
            auto_extract_enabled: Arc::new(AtomicBool::new(true)),
            state: Arc::default(),
            diagnostic_picker: Mutex::default(),
        }
    }

    pub(crate) fn reset_document(&self) {
        self.document.reset();
    }

    pub(crate) fn stop_active_task(&self) -> bool {
        self.document.stop_active()
    }

    pub(crate) fn job_document(&self) -> Arc<chat::Document> {
        self.document.clone()
    }

    pub(crate) fn auto_extract_flag(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let enabled = self.auto_extract_enabled.clone();
        move || enabled.load(Ordering::Acquire)
    }

    fn auto_extract_setter(&self) -> impl Fn(bool) + Send + Sync + 'static {
        let enabled = self.auto_extract_enabled.clone();
        move |value| enabled.store(value, Ordering::Release)
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "choice", rename_all = "snake_case")]
enum PriorChoice {
    Missing,
    Unavailable,
    Present(ModelChoice),
}

#[derive(Serialize)]
pub(crate) struct OpenPage {
    session: u32,
    presets: Vec<Preset>,
    saved: PriorChoice,
}

#[derive(Serialize)]
pub(crate) struct CatalogPage {
    catalog: u32,
    models: Vec<ModelInfo>,
    partial: bool,
}

#[derive(Serialize)]
pub(crate) struct Confirmation {
    choice: ModelChoice,
    previous_retired: bool,
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Reply<T> + Send + 'static,
) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(operation)
        .await
        .map_err(|_| ConnectionError::Storage)?
}

async fn current<T>(cancel: CancelToken, operation: impl Future<Output = Reply<T>>) -> Reply<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ConnectionError::Changed),
        result = operation => result,
    }
}

#[tauri::command]
pub(crate) async fn open_model_setup(host: State<'_, ModelHost>) -> Reply<OpenPage> {
    let session = {
        let mut state = host.state.lock().await;
        let session = state.editor.open()?;
        state.folder.activate(None);
        state.document = host.document.current();
        session
    };
    let home = host.home.clone();
    let setup = blocking(move || ModelSetup::open(&home)).await?;
    let saved = match setup.view() {
        SavedChoice::Missing => PriorChoice::Missing,
        SavedChoice::Unavailable => PriorChoice::Unavailable,
        SavedChoice::Present(choice) => PriorChoice::Present(choice.clone()),
    };
    let choices = presets().map_err(|_| ConnectionError::Storage)?;
    host.state
        .lock()
        .await
        .editor
        .ready(session, Arc::new(setup))?;
    Ok(OpenPage {
        session,
        presets: choices,
        saved,
    })
}

#[tauri::command]
pub(crate) async fn invalidate_model_work(
    host: State<'_, ModelHost>,
    ticket: Ticket,
    retain_catalog: bool,
) -> Reply<()> {
    Ok(host
        .state
        .lock()
        .await
        .editor
        .invalidate(ticket, retain_catalog)?)
}

#[tauri::command]
pub(crate) async fn close_model_setup(host: State<'_, ModelHost>, session: u32) -> Reply<bool> {
    Ok(host.state.lock().await.close_model_page(session))
}

#[tauri::command]
pub(crate) async fn discover_model_choices(
    host: State<'_, ModelHost>,
    ticket: Ticket,
    preset: String,
    address: Option<String>,
    api_key: Option<String>,
) -> Reply<CatalogPage> {
    let (setup, cancel) = host.state.lock().await.editor.discover(ticket)?;
    let snapshot = current(cancel, async move {
        let prepared =
            blocking(move || setup.prepare(&preset, address.as_deref(), api_key)).await?;
        prepared.verify().await
    })
    .await?;
    let catalog = snapshot.catalog();
    let result = CatalogPage {
        catalog: ticket.revision,
        partial: catalog.is_partial(),
        models: catalog.search(""),
    };
    host.state.lock().await.editor.found(ticket, snapshot)?;
    Ok(result)
}

#[tauri::command]
pub(crate) async fn search_model_choices(
    host: State<'_, ModelHost>,
    session: u32,
    catalog: u32,
    query: String,
) -> Reply<Vec<ModelInfo>> {
    let snapshot = host
        .state
        .lock()
        .await
        .editor
        .catalog(session, catalog)?
        .clone();
    Ok(snapshot.catalog().search(&query))
}

#[tauri::command]
pub(crate) async fn check_model_choice(
    host: State<'_, ModelHost>,
    ticket: Ticket,
    catalog: u32,
    model: String,
    retest: bool,
) -> Reply<SelfCheckReport> {
    let (snapshot, cancel) = host.state.lock().await.editor.probe(ticket, catalog)?;
    let checked = current(cancel, snapshot.check(&model, retest)).await?;
    let report = checked.report().clone();
    host.state.lock().await.editor.checked(ticket, checked)?;
    Ok(report)
}

#[tauri::command]
pub(crate) async fn save_model_choice(
    host: State<'_, ModelHost>,
    ticket: Ticket,
    proof: u32,
) -> Reply<Confirmation> {
    let window = host.state.clone();
    blocking(move || {
        let mut state = window.blocking_lock();
        if state.document.is_cancelled() {
            return Err(ConnectionError::Changed);
        }
        let checked = state.editor.confirm(ticket, proof)?.save()?;
        let active = state.active.insert(Arc::new(checked));
        let tools_available = active.tools_available();
        let confirmation = Confirmation {
            choice: active.selection().clone(),
            previous_retired: active.previous_retired,
        };
        state.editor.close(ticket.session);
        state.folder.confirm(ticket.session, tools_available);
        Ok(confirmation)
    })
    .await
}
