use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{Manager, Url, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, FilePath};
use thalion_core::diagnostics::DiagnosticError;
use thalion_core::tool::CancelToken;
use thalion_providers::desktop::ConfiguredModel;
use tokio::sync::{Mutex, oneshot};

use super::{ModelHost, WindowState};
use crate::folder_task::{DiagnosticExportError, FolderConversation};

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ExportReply {
    Saved,
    Cancelled,
    Busy,
    NotSaved { reason: Reason },
    Unknown,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Changed,
    Unavailable,
    Unsupported,
    InvalidDestination,
    DestinationExists,
}

impl From<DiagnosticExportError> for ExportReply {
    fn from(error: DiagnosticExportError) -> Self {
        use DiagnosticError as Archive;
        use DiagnosticExportError as Error;

        match error {
            Error::Busy => Self::Busy,
            Error::Changed => Self::NotSaved {
                reason: Reason::Changed,
            },
            Error::Archive(Archive::UnsupportedPlatform) => Self::NotSaved {
                reason: Reason::Unsupported,
            },
            Error::Archive(Archive::InvalidDestination) => Self::NotSaved {
                reason: Reason::InvalidDestination,
            },
            Error::Archive(Archive::DestinationExists) => Self::NotSaved {
                reason: Reason::DestinationExists,
            },
            Error::Unavailable
            | Error::Archive(
                Archive::InvalidSnapshot | Archive::ArchiveFailed | Archive::SaveFailed,
            ) => Self::NotSaved {
                reason: Reason::Unavailable,
            },
            Error::Archive(_) => Self::Unknown,
        }
    }
}

fn settings_page(url: &Url) -> Option<NonZeroU32> {
    if !crate::is_internal_app_url(url)
        || !matches!(url.path(), "" | "/" | "/index.html")
        || url.query().is_some()
    {
        return None;
    }
    let instance = url.fragment()?.strip_prefix("diagnostics-settings-")?;
    let number: NonZeroU32 = instance.parse().ok()?;
    (instance == number.to_string()).then_some(number)
}

fn current_page(window: &WebviewWindow) -> Option<NonZeroU32> {
    settings_page(&window.url().ok()?)
}

struct Binding {
    page: NonZeroU32,
    document: CancelToken,
    model: Arc<ConfiguredModel>,
    chat: Arc<FolderConversation>,
}

#[cfg(feature = "native-smoke")]
#[derive(Default)]
pub(crate) struct ProbePicker(std::sync::atomic::AtomicUsize);

#[cfg(feature = "native-smoke")]
impl ProbePicker {
    fn choose(
        &self,
        parent: WebviewWindow,
        page: NonZeroU32,
        directory: &std::path::Path,
        send: oneshot::Sender<Result<Option<PathBuf>, ExportReply>>,
    ) {
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let result = match self.0.fetch_add(1, Ordering::Relaxed) {
            0 => {
                if parent
                    .eval("window.diagnosticsPickerWaiting = true")
                    .is_err()
                {
                    let _ = send.send(Err(DiagnosticExportError::Unavailable.into()));
                    return;
                }
                let destination = directory.join("revoked.zip");
                tauri::async_runtime::spawn(async move {
                    let replacement = tokio::time::timeout(Duration::from_secs(8), async {
                        while !current_page(&parent).is_some_and(|now| now != page) {
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                    })
                    .await;
                    let result = replacement
                        .map(|()| Some(destination))
                        .map_err(|_| ExportReply::Unknown);
                    let _ = send.send(result);
                });
                return;
            }
            1 => Ok(Some(directory.join("revoked-stage.zip"))),
            2 => Ok(None),
            3 => Ok(Some(directory.join("occupied.zip"))),
            4 => Ok(Some(directory.join("thalion-diagnostics.zip"))),
            _ => Err(DiagnosticExportError::Unavailable.into()),
        };
        let _ = send.send(result);
    }

    fn hold_stage(parent: &WebviewWindow, page: NonZeroU32) -> Result<(), DiagnosticError> {
        use std::time::{Duration, Instant};

        parent
            .eval("window.diagnosticsStageWaiting = true")
            .map_err(|_| DiagnosticError::SaveFailed)?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while !current_page(parent).is_some_and(|now| now != page) {
            if Instant::now() >= deadline {
                return Err(DiagnosticError::SaveFailed);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }
}

impl Binding {
    fn capture(state: &WindowState, page: NonZeroU32) -> Option<Self> {
        if state.document.is_cancelled() {
            return None;
        }
        Some(Self {
            page,
            document: state.document.clone(),
            model: state.active.clone()?,
            chat: state.folder.diagnostic_conversation()?.clone(),
        })
    }

    fn current(&self, state: &WindowState, window: &WebviewWindow) -> bool {
        !self.document.is_cancelled()
            && !state.document.is_cancelled()
            && state
                .active
                .as_ref()
                .is_some_and(|model| Arc::ptr_eq(model, &self.model))
            && state
                .folder
                .diagnostic_conversation()
                .is_some_and(|chat| Arc::ptr_eq(chat, &self.chat))
            && current_page(window) == Some(self.page)
    }
}

type PickerSender = oneshot::Sender<Result<Option<PathBuf>, ExportReply>>;

pub(super) fn supported(os: &str) -> bool {
    // Only this picker and volume check have been verified together.
    os == "macos"
}

fn gate_native_picker(os: &str, send: PickerSender) -> Option<PickerSender> {
    if !supported(os) {
        let _ = send.send(Err(ExportReply::NotSaved {
            reason: Reason::Unsupported,
        }));
        return None;
    }
    Some(send)
}

async fn select_destination(
    window: &WebviewWindow,
    state: Arc<Mutex<WindowState>>,
    binding: Arc<Binding>,
) -> Result<Option<PathBuf>, ExportReply> {
    let (send, receive) = oneshot::channel();
    let parent = window.clone();
    window
        .run_on_main_thread(move || {
            let Ok(state) = state.try_lock() else {
                let _ = send.send(Err(ExportReply::Busy));
                return;
            };
            if !binding.current(&state, &parent) {
                let _ = send.send(Err(ExportReply::from(DiagnosticExportError::Changed)));
                return;
            }
            let Some(send) = gate_native_picker(std::env::consts::OS, send) else {
                return;
            };
            // Check the directory only for a picker we can actually open.
            let directory = match binding.chat.diagnostics_directory() {
                Ok(directory) => directory,
                Err(error) => {
                    let _ = send.send(Err(DiagnosticExportError::from(error).into()));
                    return;
                }
            };
            #[cfg(feature = "native-smoke")]
            if let Some(picker) = parent.try_state::<ProbePicker>() {
                picker.choose(parent.clone(), binding.page, directory, send);
                return;
            }
            parent
                .dialog()
                .file()
                .set_parent(&parent)
                .set_directory(directory)
                .set_file_name("thalion-diagnostics.zip")
                .set_can_create_directories(false)
                .save_file(move |selection| {
                    let result = match selection {
                        None => Ok(None),
                        Some(FilePath::Path(path)) => Ok(Some(path)),
                        Some(FilePath::Url(_)) => Err(ExportReply::NotSaved {
                            reason: Reason::InvalidDestination,
                        }),
                    };
                    let _ = send.send(result);
                });
        })
        .map_err(|_| ExportReply::from(DiagnosticExportError::Unavailable))?;
    receive
        .await
        .map_err(|_| ExportReply::from(DiagnosticExportError::Unavailable))?
}

#[tauri::command]
pub(crate) async fn export_diagnostics(window: WebviewWindow) -> ExportReply {
    let Some(host) = window.try_state::<ModelHost>() else {
        return DiagnosticExportError::Unavailable.into();
    };
    let Some(page) = current_page(&window) else {
        return DiagnosticExportError::Changed.into();
    };
    let Ok(_picker) = host.diagnostic_picker.try_lock() else {
        return ExportReply::Busy;
    };
    let binding = {
        let state = host.state.lock().await;
        let Some(binding) = Binding::capture(&state, page) else {
            return DiagnosticExportError::Changed.into();
        };
        Arc::new(binding)
    };
    let destination = match select_destination(&window, host.state.clone(), binding.clone()).await {
        Ok(Some(destination)) => destination,
        Ok(None) => return ExportReply::Cancelled,
        Err(reply) => return reply,
    };
    let (send, receive) = oneshot::channel();
    let request = binding.clone();
    let parent = window.clone();
    let state = host.state.clone();
    let archive_target = destination.clone();
    if window
        .run_on_main_thread(move || {
            let archive = state
                .try_lock()
                .map_err(|_| DiagnosticExportError::Busy)
                .and_then(|state| {
                    request.chat.diagnostic_archive(
                        &archive_target,
                        Some(request.model.diagnostic_capabilities()),
                        || request.current(&state, &parent),
                    )
                });
            let _ = send.send(archive);
        })
        .is_err()
    {
        return DiagnosticExportError::Unavailable.into();
    }
    let archive = match receive.await {
        Ok(Ok(archive)) => archive,
        Ok(Err(error)) => return error.into(),
        Err(_) => return DiagnosticExportError::Unavailable.into(),
    };
    let chat = binding.chat.clone();
    #[cfg(feature = "native-smoke")]
    let delayed_stage = (window.try_state::<ProbePicker>().is_some()
        && destination
            .file_name()
            .is_some_and(|name| name == "revoked-stage.zip"))
    .then(|| (window.clone(), binding.page));
    let prepared = match tauri::async_runtime::spawn_blocking(move || {
        let prepared = chat.prepare_diagnostics(&archive, destination)?;
        #[cfg(feature = "native-smoke")]
        if let Some((window, page)) = delayed_stage {
            ProbePicker::hold_stage(&window, page)?;
        }
        Ok::<_, DiagnosticError>(prepared)
    })
    .await
    {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(error)) => return DiagnosticExportError::from(error).into(),
        Err(_) => return ExportReply::Unknown,
    };
    let (send, receive) = oneshot::channel();
    let parent = window.clone();
    let state = host.state.clone();
    if window
        .run_on_main_thread(move || {
            let mut rejected = None;
            let publication = match state.try_lock() {
                Ok(state) => match binding
                    .chat
                    .diagnostic_lease(|| binding.current(&state, &parent))
                {
                    Ok(_lease) => prepared.publish(|| true),
                    Err(error) => {
                        rejected = Some(error);
                        prepared.publish(|| false)
                    }
                },
                Err(_) => {
                    rejected = Some(DiagnosticExportError::Busy);
                    prepared.publish(|| false)
                }
            };
            let _ = send.send((publication, rejected));
        })
        .is_err()
    {
        return ExportReply::Unknown;
    }
    let Ok((publication, rejected)) = receive.await else {
        return ExportReply::Unknown;
    };
    match tauri::async_runtime::spawn_blocking(move || publication.finish()).await {
        Ok(Ok(())) => ExportReply::Saved,
        Ok(Err(DiagnosticError::InvalidDestination)) if rejected.is_some() => {
            rejected.map_or(ExportReply::Unknown, ExportReply::from)
        }
        Ok(Err(error)) => DiagnosticExportError::from(error).into(),
        Err(_) => ExportReply::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_refuses_the_native_picker_with_a_path_free_receipt() {
        let (send, mut receive) = oneshot::channel();
        assert!(gate_native_picker("linux", send).is_none());
        let reply = receive.try_recv().unwrap().unwrap_err();
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::json!({"kind": "not_saved", "reason": "unsupported"})
        );
    }

    #[test]
    fn windows_and_unverified_targets_refuse_export_before_selecting_a_file() {
        for os in ["windows", "unknown"] {
            let (send, mut receive) = oneshot::channel();
            assert!(gate_native_picker(os, send).is_none());
            assert_eq!(
                receive.try_recv().unwrap(),
                Err(ExportReply::NotSaved {
                    reason: Reason::Unsupported
                })
            );
        }
    }

    #[test]
    fn macos_keeps_the_native_picker_and_its_cancellation_reply() {
        let (send, mut receive) = oneshot::channel();
        let picker = gate_native_picker("macos", send).unwrap();
        picker.send(Ok(None)).unwrap();
        assert_eq!(receive.try_recv().unwrap(), Ok(None));
    }

    #[test]
    fn only_a_current_settings_instance_on_the_packaged_page_is_eligible() {
        let local = if cfg!(windows) {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        };
        for (path, expected) in [
            ("#diagnostics-settings-3", NonZeroU32::new(3)),
            ("/#diagnostics-settings-1", NonZeroU32::new(1)),
            ("/index.html#diagnostics-settings-2", NonZeroU32::new(2)),
            ("/", None),
            ("/preview.html#diagnostics-settings-1", None),
            ("/?q=1#diagnostics-settings-1", None),
            ("/#diagnostics-settings-01", None),
            ("/#diagnostics-settings-0", None),
        ] {
            assert_eq!(
                settings_page(&Url::parse(&format!("{local}{path}")).unwrap()),
                expected
            );
        }
        assert!(
            settings_page(&Url::parse("https://example.invalid/#diagnostics-settings-1").unwrap())
                .is_none()
        );
    }

    #[test]
    fn uncertain_publication_or_cleanup_uses_the_same_path_free_receipt() {
        for error in [
            DiagnosticError::PublicationUncertain,
            DiagnosticError::SavedWithCleanupIssue,
            DiagnosticError::CleanupFailed,
        ] {
            let reply = ExportReply::from(DiagnosticExportError::from(error));
            assert_eq!(
                serde_json::to_value(reply).unwrap(),
                serde_json::json!({"kind": "unknown"})
            );
        }
        assert_eq!(
            serde_json::to_value(ExportReply::from(DiagnosticExportError::Changed)).unwrap(),
            serde_json::json!({"kind": "not_saved", "reason": "changed"})
        );
    }
}
