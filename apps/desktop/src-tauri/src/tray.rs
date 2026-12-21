use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{App, AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use thalion_core::jobs::JobStatus;
use thalion_core::store::{LanguagePreferences, SavedLanguage, UiLanguage};

use crate::jobs_host::JobsHost;
use crate::mcp_store::McpStoreHost;
use crate::model_commands::ModelHost;

#[derive(Default)]
pub(crate) struct TrayAvailability(AtomicBool);

impl TrayAvailability {
    pub(crate) fn is_available(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    fn set_available(&self, available: bool) {
        self.0.store(available, Ordering::Release);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TrayLabels {
    jobs: String,
    emergency_stop: String,
    show_window: String,
    quit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NotificationContent {
    title: String,
    body: String,
}

#[derive(Clone)]
struct TrayMenuItems {
    jobs: MenuItem<tauri::Wry>,
    emergency_stop: MenuItem<tauri::Wry>,
    show_window: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

impl TrayMenuItems {
    fn set_labels(&self, language: UiLanguage, running_jobs: usize) {
        let labels = tray_labels(language, running_jobs);
        let _ = self.jobs.set_text(labels.jobs);
        let _ = self.emergency_stop.set_text(labels.emergency_stop);
        let _ = self.show_window.set_text(labels.show_window);
        let _ = self.quit.set_text(labels.quit);
    }
}

pub(crate) fn setup(app: &mut App<tauri::Wry>, home: PathBuf) {
    let jobs = app.state::<JobsHost>().inner().clone();
    let mut menu_items = None;

    if let Ok((tray, items)) = build_tray(app) {
        let _ = app.manage(tray);
        menu_items = Some(items);
        app.state::<TrayAvailability>().set_available(true);
    }

    spawn_job_monitor(app.handle().clone(), jobs, home, menu_items);
}

fn build_tray(app: &App<tauri::Wry>) -> tauri::Result<(TrayIcon, TrayMenuItems)> {
    let labels = tray_labels(system_language(), 0);
    let jobs_item = MenuItem::with_id(app, "background-jobs", labels.jobs, false, None::<&str>)?;
    let emergency_stop = MenuItem::with_id(
        app,
        "emergency-stop",
        labels.emergency_stop,
        true,
        None::<&str>,
    )?;
    let show_window =
        MenuItem::with_id(app, "show-window", labels.show_window, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", labels.quit, true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[&jobs_item, &separator, &emergency_stop, &show_window, &quit],
    )?;
    let mut builder = TrayIconBuilder::with_id("thalion-main-tray").menu(&menu);
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let tray = builder
        .show_menu_on_left_click(true)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "emergency-stop" => {
                app.state::<ModelHost>().stop_active_task();
                let jobs = app.state::<JobsHost>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = jobs.stop_all().await;
                });
            }
            "show-window" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            "quit" => {
                let app = app.clone();
                let jobs = app.state::<JobsHost>().inner().clone();
                let mcp = app.state::<McpStoreHost>().inner().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = jobs.shutdown().await;
                    let _ = mcp.shutdown().await;
                    app.exit(0);
                });
            }
            _ => {}
        })
        .build(app)?;

    Ok((
        tray,
        TrayMenuItems {
            jobs: jobs_item,
            emergency_stop,
            show_window,
            quit,
        },
    ))
}

fn spawn_job_monitor(app: AppHandle, jobs: JobsHost, home: PathBuf, menu: Option<TrayMenuItems>) {
    let mut events = jobs.subscribe_job_events();
    tauri::async_runtime::spawn(async move {
        let mut language = selected_language(home.clone()).await;
        let mut running_jobs = jobs
            .read()
            .await
            .map(|snapshot| snapshot.running_count)
            .unwrap_or(0);
        if let Some(menu) = &menu {
            menu.set_labels(language, running_jobs);
        }

        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            language = selected_language(home.clone()).await;
            if let Some(content) = notification_content(language, event.status) {
                let _ = app
                    .notification()
                    .builder()
                    .title(content.title)
                    .body(content.body)
                    .show();
            }
            if let Ok(snapshot) = jobs.read().await {
                running_jobs = snapshot.running_count;
            }
            if let Some(menu) = &menu {
                menu.set_labels(language, running_jobs);
            }
        }
    });
}

async fn selected_language(home: PathBuf) -> UiLanguage {
    let saved = tauri::async_runtime::spawn_blocking(move || {
        LanguagePreferences::open_at(&home)
            .and_then(|preferences| preferences.read())
            .ok()
    })
    .await
    .ok()
    .flatten();
    match saved {
        Some(SavedLanguage::Present(language)) => language,
        Some(SavedLanguage::Missing | SavedLanguage::Unsupported) | None => system_language(),
    }
}

fn system_language() -> UiLanguage {
    sys_locale::get_locale()
        .as_deref()
        .and_then(UiLanguage::from_locale)
        .unwrap_or(UiLanguage::English)
}

fn tray_labels(language: UiLanguage, running_jobs: usize) -> TrayLabels {
    let locale = language.tag();
    TrayLabels {
        jobs: t!("tray.jobs", locale = locale, count = running_jobs).to_string(),
        emergency_stop: t!("tray.emergency_stop", locale = locale).to_string(),
        show_window: t!("tray.show_window", locale = locale).to_string(),
        quit: t!("tray.quit", locale = locale).to_string(),
    }
}

fn notification_content(language: UiLanguage, status: JobStatus) -> Option<NotificationContent> {
    let locale = language.tag();
    let body = match status {
        JobStatus::Succeeded => t!("notification.job_succeeded", locale = locale),
        JobStatus::Failed => t!("notification.job_failed", locale = locale),
        JobStatus::Queued | JobStatus::Running | JobStatus::Paused | JobStatus::Cancelled => {
            return None;
        }
    };
    Some(NotificationContent {
        title: t!("notification.title", locale = locale).to_string(),
        body: body.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::{NotificationContent, TrayAvailability, notification_content, tray_labels};
    use thalion_core::{jobs::JobStatus, store::UiLanguage};

    #[test]
    fn tray_menu_labels_are_localized_and_show_the_running_job_count() {
        let english = tray_labels(UiLanguage::English, 3);
        assert_eq!(english.jobs, "Background jobs (3)");
        assert_eq!(english.emergency_stop, "Emergency stop");
        assert_eq!(english.show_window, "Show Thalion");
        assert_eq!(english.quit, "Quit");

        let chinese = tray_labels(UiLanguage::Chinese, 2);
        assert_eq!(chinese.jobs, "后台任务（2）");
        assert_eq!(chinese.emergency_stop, "紧急停止");
        assert_eq!(chinese.show_window, "显示主窗口");
        assert_eq!(chinese.quit, "退出");
    }

    #[test]
    fn job_notifications_are_bilingual_terminal_only_and_contain_no_job_data() {
        let english = notification_content(UiLanguage::English, JobStatus::Succeeded);
        assert_eq!(
            english,
            Some(NotificationContent {
                title: "Thalion".into(),
                body: "A background task finished.".into(),
            })
        );
        let chinese = notification_content(UiLanguage::Chinese, JobStatus::Failed);
        assert_eq!(
            chinese,
            Some(NotificationContent {
                title: "泰然 Thalion".into(),
                body: "后台任务未能完成。".into(),
            })
        );
        for status in [
            JobStatus::Queued,
            JobStatus::Running,
            JobStatus::Paused,
            JobStatus::Cancelled,
        ] {
            assert_eq!(notification_content(UiLanguage::English, status), None);
        }
        let rendered = format!("{english:?} {chinese:?}");
        for private in ["https://", "access_token", "fixture-secret", "/Users/"] {
            assert!(!rendered.contains(private));
        }
    }

    #[test]
    fn missing_native_tray_is_a_supported_degraded_state() {
        let availability = TrayAvailability::default();
        assert!(!availability.is_available());
        availability.set_available(true);
        assert!(availability.is_available());
        availability.set_available(false);
        assert!(!availability.is_available());
    }
}
