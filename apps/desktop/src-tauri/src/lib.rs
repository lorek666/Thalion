#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

use std::path::PathBuf;
mod folder_task;
mod jobs_host;
pub mod mcp_store;
mod model_commands;
mod model_editor;
mod tray;

use tauri::{Manager, State, Url};
use thalion_core::store::{LanguagePreferences, SavedLanguage, StoreError, UiLanguage};
use thalion_core::store::{UsageAxis, UsageGroupKey, UsagePage, read_usage_page};

struct LanguageHome(PathBuf);
const STORAGE_UNAVAILABLE: &str = "language-storage-unavailable";

/// Whether navigation stays at the platform's packaged application origin.
pub fn is_internal_app_url(url: &Url) -> bool {
    let (scheme, host) = if cfg!(windows) {
        ("http", "tauri.localhost")
    } else {
        ("tauri", "localhost")
    };
    url.scheme() == scheme
        && url.host_str() == Some(host)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}

impl LanguageHome {
    fn absolute_path(&self) -> Result<PathBuf, &'static str> {
        self.0
            .is_absolute()
            .then(|| self.0.clone())
            .ok_or(STORAGE_UNAVAILABLE)
    }
}

#[tauri::command]
fn system_ui_language() -> Option<UiLanguage> {
    sys_locale::get_locale()
        .as_deref()
        .and_then(UiLanguage::from_locale)
}

async fn preferences<T: Send + 'static>(
    home: PathBuf,
    operation: impl FnOnce(&LanguagePreferences) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = LanguagePreferences::open_at(&home)?;
        operation(&store)
    })
    .await
    .map_err(|_| STORAGE_UNAVAILABLE)?
    .map_err(|_| STORAGE_UNAVAILABLE)
}

#[tauri::command]
async fn read_ui_language(home: State<'_, LanguageHome>) -> Result<SavedLanguage, &'static str> {
    preferences(home.absolute_path()?, LanguagePreferences::read).await
}

#[tauri::command]
async fn set_ui_language(
    home: State<'_, LanguageHome>,
    expected: Option<UiLanguage>,
    replacement: UiLanguage,
) -> Result<bool, &'static str> {
    preferences(home.absolute_path()?, move |store| {
        store.compare_and_swap(expected, replacement)
    })
    .await
}

#[tauri::command]
async fn read_usage_dashboard(
    home: State<'_, LanguageHome>,
    axis: UsageAxis,
    after: Option<UsageGroupKey>,
) -> Result<UsagePage, &'static str> {
    const UNAVAILABLE: &str = "usage-unavailable";
    let path = home.absolute_path().map_err(|_| UNAVAILABLE)?;
    tauri::async_runtime::spawn_blocking(move || read_usage_page(&path, axis, after.as_ref()))
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)
}

/// Build the native host with typed onboarding commands and a host-owned data directory.
pub fn desktop_builder(home: PathBuf) -> tauri::Builder<tauri::Wry> {
    build_host(home, model_commands::folder::DirectorySource::System)
}

/// The smoke executable supplies a workspace it created itself, never a webview argument.
#[cfg(feature = "native-smoke")]
pub fn organizer_probe_builder(
    home: PathBuf,
    folder: thalion_tools::SelectedWorkspace,
) -> tauri::Builder<tauri::Wry> {
    build_host(
        home,
        model_commands::folder::DirectorySource::Fixture(folder),
    )
}

/// Use fixed picker outcomes in the smoke executable while retaining the normal export command.
#[cfg(feature = "native-smoke")]
pub fn diagnostics_probe_builder(
    home: PathBuf,
    folder: thalion_tools::SelectedWorkspace,
) -> tauri::Builder<tauri::Wry> {
    organizer_probe_builder(home, folder)
        .manage(model_commands::diagnostics::ProbePicker::default())
}

fn build_host(
    home: PathBuf,
    source: model_commands::folder::DirectorySource,
) -> tauri::Builder<tauri::Wry> {
    let model = model_commands::ModelHost::new(home.clone());
    let jobs = jobs_host::JobsHost::new(home.clone(), model.job_document());
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(source)
        .manage(model)
        .manage(jobs)
        .manage(mcp_store::McpStoreHost::new(home.clone()))
        .manage(LanguageHome(home))
        .manage(tray::TrayAvailability::default())
        .on_page_load(|webview, page| {
            if webview.label() == "main"
                && matches!(page.event(), tauri::webview::PageLoadEvent::Started)
            {
                webview
                    .state::<model_commands::ModelHost>()
                    .reset_document();
                webview.state::<mcp_store::McpStoreHost>().reset_document();
            }
        })
        .on_window_event(|window, event| {
            if window.label() == "main"
                && let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.state::<tray::TrayAvailability>().is_available()
            {
                api.prevent_close();
                let _ = window.hide();
                return;
            }
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<model_commands::ModelHost>().reset_document();
                window.state::<mcp_store::McpStoreHost>().reset_document();
                let jobs = window.state::<jobs_host::JobsHost>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = jobs.shutdown().await;
                });
                let mcp = window.state::<mcp_store::McpStoreHost>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = mcp.shutdown().await;
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            system_ui_language,
            read_ui_language,
            set_ui_language,
            read_usage_dashboard,
            jobs_host::read_background_jobs,
            jobs_host::resume_background_job,
            jobs_host::cancel_background_job,
            jobs_host::emergency_stop_jobs,
            mcp_store::list_mcp_store,
            mcp_store::toggle_mcp_service,
            mcp_store::revoke_mcp_service,
            mcp_store::add_custom_mcp_service,
            mcp_store::remove_custom_mcp_service,
            model_commands::open_model_setup,
            model_commands::invalidate_model_work,
            model_commands::close_model_setup,
            model_commands::discover_model_choices,
            model_commands::search_model_choices,
            model_commands::check_model_choice,
            model_commands::save_model_choice,
            model_commands::folder::choose_work_folder,
            model_commands::folder::leave_work_folder,
            model_commands::chat::send_folder_message,
            model_commands::chat::stop_folder_task,
            model_commands::chat::answer_move_review,
            model_commands::chat::undo_folder_task,
            model_commands::chat::read_confirmed_memories,
            model_commands::chat::change_confirmed_memory,
            model_commands::chat::read_memory_inbox,
            model_commands::chat::change_memory_inbox,
            model_commands::diagnostics::export_diagnostics
        ])
}

/// Install the optional native tray after the main window has been created.
pub fn setup_tray(app: &mut tauri::App<tauri::Wry>, home: PathBuf) {
    tray::setup(app, home);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_locale_is_projected_to_shipped_languages_only() {
        for locale in ["zh", "ZH-Hant-TW", "zh_HK.UTF-8"] {
            assert_eq!(UiLanguage::from_locale(locale), Some(UiLanguage::Chinese));
        }
        for locale in ["en-US", "fr-FR", "C", "zha"] {
            assert_eq!(UiLanguage::from_locale(locale), Some(UiLanguage::English));
        }
        assert_eq!(UiLanguage::from_locale(" "), None);
    }

    #[test]
    fn a_relative_profile_never_resolves_against_the_working_directory() {
        assert_eq!(
            LanguageHome(PathBuf::from(".thalion")).absolute_path(),
            Err(STORAGE_UNAVAILABLE)
        );
        assert_eq!(
            LanguageHome(PathBuf::new()).absolute_path(),
            Err(STORAGE_UNAVAILABLE)
        );
        let profile = tempfile::tempdir().unwrap();
        assert_eq!(
            LanguageHome(profile.path().to_owned())
                .absolute_path()
                .unwrap(),
            profile.path()
        );
    }
}

#[cfg(test)]
#[path = "jobs_host_tests.rs"]
mod jobs_host_tests;
