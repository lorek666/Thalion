use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::jobs_host::JobsHost;
use serde::Serialize;
use thalion_core::agent::{Agent, SessionHistory, TaskRequest};
use thalion_core::diagnostics::{
    DiagnosticArchive, DiagnosticCall, DiagnosticCapabilities, DiagnosticError,
    DiagnosticObservations,
};
use thalion_core::event::Event;
use thalion_core::memory_extract::{MemoryExtractInput, MemoryExtractJob};
use thalion_core::permission::DefaultPermissionService;
use thalion_core::provider::{Provider, Usage};
use thalion_core::session::{Part, Role, TaskEndKind, TaskOutcome};
use thalion_core::store::{AsyncStore, ExplicitMemory, UiLanguage};
use thalion_core::tool::{CheckpointStore, new_tool_id};
use thalion_providers::desktop::ConfiguredModel;
use thalion_tools::{
    FileCheckpointStore, PreparedWorkspaceDiagnostic, SelectedWorkspace, ToolRegistry,
    register_organizer_tools,
};
use tokio::sync::Mutex as AsyncMutex;

mod activity;
mod counters;
pub(crate) mod memory;
mod review;
use activity::Activity;
pub(crate) use review::ReviewKey;
use review::{MovePair, MovePreview};

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskError {
    Changed,
    Busy,
    Unavailable,
    InvalidMessage,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DiagnosticExportError {
    Busy,
    Changed,
    Unavailable,
    Archive(DiagnosticError),
}

impl From<DiagnosticError> for DiagnosticExportError {
    fn from(error: DiagnosticError) -> Self {
        Self::Archive(error)
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum TaskNotice {
    Started { task: String },
    Text { text: String },
    Usage { reading: MeterReading },
    Review { preview: MovePreview },
}

#[derive(Clone, Serialize)]
pub(crate) struct MeterReading {
    step: u32,
    #[serde(serialize_with = "counters::usage")]
    usage: Usage,
    #[serde(serialize_with = "counters::estimate")]
    estimated_input: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct TaskReply {
    answers: Vec<String>,
    meter: Vec<MeterReading>,
    task: String,
    outcome: TaskOutcome,
    detail: Option<TaskEndKind>,
    steps: u32,
    telemetry_saved: bool,
    moves: Vec<MovePair>,
    can_undo: bool,
    moves_not_approved: bool,
    needs_inspection: bool,
    project_truncated: bool,
}

#[derive(Serialize)]
pub(crate) struct UndoReply {
    files_restored: u32,
    conflicts: Vec<Option<String>>,
}

#[derive(Default)]
struct State {
    closed: bool,
    picking: bool,
    live: Option<Arc<Activity>>,
    undoable: HashSet<String>,
}

pub(crate) struct FolderConversation {
    workspace: Arc<SelectedWorkspace>,
    session: String,
    history: Arc<AsyncMutex<SessionHistory>>,
    diagnostics: Arc<Mutex<DiagnosticObservations>>,
    state: Mutex<State>,
}

struct Lease<'a>(&'a FolderConversation);

pub(crate) struct DiagnosticLease<'a> {
    _history: tokio::sync::MutexGuard<'a, SessionHistory>,
    _state: std::sync::MutexGuard<'a, State>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if let Some(live) = self
            .0
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live
            .take()
        {
            live.cancel.cancel();
        }
    }
}

struct CheckedModel<'a> {
    provider: &'a dyn Provider,
    model: &'a str,
    tools: bool,
}

struct MemoryExtractionContext {
    jobs: JobsHost,
    provider: Arc<dyn Provider>,
    model: String,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl FolderConversation {
    pub(crate) fn new(workspace: SelectedWorkspace) -> Self {
        let session = new_tool_id();
        Self {
            workspace: Arc::new(workspace),
            diagnostics: Arc::new(Mutex::new(DiagnosticObservations::new(session.clone()))),
            session,
            history: Arc::default(),
            state: Mutex::default(),
        }
    }

    pub(crate) fn diagnostics_directory(&self) -> Result<&Path, DiagnosticError> {
        self.workspace.diagnostics_directory()
    }

    pub(crate) fn diagnostic_archive(
        &self,
        destination: &Path,
        capabilities: Option<DiagnosticCapabilities>,
        current: impl FnOnce() -> bool,
    ) -> Result<DiagnosticArchive, DiagnosticExportError> {
        let _lease = self.diagnostic_lease(current)?;
        self.workspace
            .validate_diagnostics_destination(destination)?;
        Ok(self
            .diagnostics
            .lock()
            .map_err(|_| DiagnosticExportError::Unavailable)?
            .build(capabilities)?)
    }

    pub(crate) fn prepare_diagnostics(
        &self,
        archive: &DiagnosticArchive,
        destination: PathBuf,
    ) -> Result<PreparedWorkspaceDiagnostic, DiagnosticError> {
        self.workspace
            .clone()
            .prepare_diagnostics(archive, destination)
    }

    pub(crate) fn diagnostic_lease(
        &self,
        current: impl FnOnce() -> bool,
    ) -> Result<DiagnosticLease<'_>, DiagnosticExportError> {
        use DiagnosticExportError as Error;

        let history = self.history.try_lock().map_err(|_| Error::Busy)?;
        let state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if state.closed || !current() {
            return Err(Error::Changed);
        }
        if state.picking {
            return Err(Error::Busy);
        }
        Ok(DiagnosticLease {
            _history: history,
            _state: state,
        })
    }

    pub(crate) fn pause_for_picker(&self) -> bool {
        let Ok(_exclusive) = self.history.try_lock() else {
            return false;
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed || state.picking {
            return false;
        }
        state.picking = true;
        true
    }

    pub(crate) fn resume_after_picker(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .picking = false;
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        if let Some(live) = &state.live {
            live.cancel.cancel();
        }
        state.undoable.clear();
    }

    pub(crate) fn stop(&self, task: &str) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .live
            .as_ref()
            .filter(|live| live.id == task)
            .is_some_and(|live| {
                live.cancel.cancel();
                true
            })
    }

    pub(crate) fn stop_active(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.live.as_ref().is_some_and(|live| {
            if live.cancel.is_cancelled() {
                return false;
            }
            live.cancel.cancel();
            true
        })
    }

    pub(crate) fn checkpoint_gc_store(&self) -> Option<Arc<FileCheckpointStore>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed || state.picking || state.live.is_some() {
            return None;
        }
        drop(state);
        self.workspace.open_checkpoints().ok()
    }

    pub(crate) fn checkpoint_gc_protected_tasks(&self) -> Vec<String> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut protected = state.undoable.iter().cloned().collect::<Vec<_>>();
        if let Some(live) = &state.live {
            protected.push(live.id.clone());
        }
        protected.sort();
        protected.dedup();
        protected
    }

    #[cfg(test)]
    pub(crate) fn install_test_activity(&self) -> thalion_core::tool::CancelToken {
        let activity = Arc::new(Activity::new(self.workspace.path(), |_| true));
        let cancel = activity.cancel.clone();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live = Some(activity);
        cancel
    }

    #[cfg(test)]
    pub(crate) fn add_test_undoable_task(&self, task: String) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .undoable
            .insert(task);
    }

    pub(crate) fn answer(&self, key: &ReviewKey, approve: bool) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        !state.closed
            && state
                .live
                .as_ref()
                .filter(|live| live.id == key.task)
                .is_some_and(|live| live.answer(key, approve))
    }

    pub(crate) async fn send(
        &self,
        model: &ConfiguredModel,
        message: String,
        locale: UiLanguage,
        deliver: impl Fn(TaskNotice) -> bool + Send + Sync + 'static,
        jobs: &JobsHost,
        auto_extract_enabled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<TaskReply, TaskError> {
        self.run_with_memory(
            CheckedModel {
                provider: model.provider(),
                model: &model.selection().model,
                tools: model.tools_available(),
            },
            message,
            locale,
            deliver,
            MemoryExtractionContext {
                jobs: jobs.clone(),
                provider: model.shared_provider(),
                model: model.selection().model.clone(),
                enabled: Arc::new(auto_extract_enabled),
            },
        )
        .await
    }

    #[cfg(test)]
    async fn run(
        &self,
        model: CheckedModel<'_>,
        message: String,
        locale: UiLanguage,
        deliver: impl Fn(TaskNotice) -> bool + Send + Sync + 'static,
    ) -> Result<TaskReply, TaskError> {
        self.run_inner(model, message, locale, deliver, None).await
    }

    async fn run_with_memory(
        &self,
        model: CheckedModel<'_>,
        message: String,
        locale: UiLanguage,
        deliver: impl Fn(TaskNotice) -> bool + Send + Sync + 'static,
        extract_context: MemoryExtractionContext,
    ) -> Result<TaskReply, TaskError> {
        self.run_inner(model, message, locale, deliver, Some(extract_context))
            .await
    }

    async fn run_inner(
        &self,
        model: CheckedModel<'_>,
        message: String,
        locale: UiLanguage,
        deliver: impl Fn(TaskNotice) -> bool + Send + Sync + 'static,
        extract_context: Option<MemoryExtractionContext>,
    ) -> Result<TaskReply, TaskError> {
        if message.trim().is_empty() || message.len() > 64 * 1024 {
            return Err(TaskError::InvalidMessage);
        }
        let mut history = self.history.try_lock().map_err(|_| TaskError::Busy)?;
        let active = Arc::new(Activity::new(self.workspace.path(), deliver));
        {
            let mut state = self.state.lock().map_err(|_| TaskError::Unavailable)?;
            if state.closed {
                return Err(TaskError::Changed);
            }
            if state.picking {
                return Err(TaskError::Busy);
            }
            state.live = Some(active.clone());
        }
        let _lease = Lease(self);
        if !active.send(TaskNotice::Started {
            task: active.id.clone(),
        }) {
            return Err(TaskError::Changed);
        }
        let workspace = self.workspace.clone();
        let (session, task) = (self.session.clone(), active.id.clone());
        let mut ctx = tokio::task::spawn_blocking(move || {
            let store = workspace
                .open_checkpoints()
                .map_err(|_| TaskError::Unavailable)?;
            store
                .task_context(session, task)
                .map_err(|_| TaskError::Unavailable)
        })
        .await
        .map_err(|_| TaskError::Unavailable)??;
        ctx.cancel = active.cancel.clone();
        let home = self.workspace.application_home();
        let store = AsyncStore::open_at(home.into())
            .await
            .map_err(|_| TaskError::Unavailable)?;
        let mut registry = ToolRegistry::at(home);
        if model.tools {
            register_organizer_tools(&mut registry).map_err(|_| TaskError::Unavailable)?;
        }
        let observe = active.clone();
        let diagnostics = self.diagnostics.clone();
        let first = history.messages().len();
        let permission = DefaultPermissionService::new();
        let memory_home = home.to_owned();
        let memory_workspace = ctx.workspace.clone();
        let query = message.clone();
        let memory = tokio::task::spawn_blocking(move || {
            ExplicitMemory::open_at(&memory_home, &memory_workspace)?.recall_tail(&query)
        })
        .await;
        let mut request = TaskRequest::conversation(model.model, message, locale);
        let project = thalion_tools::load_project_memory(&ctx).await;
        request.project_memory = project.text;
        if let Ok(Ok(tail)) = memory
            && !tail.is_empty()
        {
            request.dynamic_environment.push_str("\n\n");
            request.dynamic_environment.push_str(&tail);
        }
        let result = Agent::new(model.provider, &registry, &permission, active.as_ref())
            .run_task(&mut history, request, &ctx, move |event| {
                if !matches!(event, Event::AssistantDelta(_)) {
                    diagnostics
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .observe(event);
                }
                observe.observe(event);
            })
            .await;
        let effects = active.take_effects();
        let answers = history.messages()[first..]
            .iter()
            .filter(|row| row.role == Role::Assistant)
            .flat_map(|row| row.parts.iter())
            .filter_map(|part| match part {
                Part::Text(text) if !text.is_empty() => Some(text.clone()),
                _ => None,
            })
            .collect();
        if effects.can_undo {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.closed {
                state.undoable.insert(active.id.clone());
            }
        }
        let telemetry = history.take_task_telemetry();
        let calls = DiagnosticCall::from_recent_telemetry(&telemetry);
        let telemetry_saved = store
            .append_task_telemetry(
                self.session.clone(),
                active.id.clone(),
                ctx.workspace.clone(),
                telemetry,
            )
            .await
            .is_ok();
        if telemetry_saved && !calls.is_empty() {
            self.diagnostics
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .observe_committed_calls(calls);
        }
        if result.outcome == TaskOutcome::Completed
            && !active.cancel.is_cancelled()
            && let Some(memory) = extract_context
            && (memory.enabled)()
            && let Some(input) = MemoryExtractInput::from_messages(
                &history.messages()[first..],
                Some("Folder task completed successfully."),
                &ctx.workspace,
            )
        {
            let job = MemoryExtractJob::new(
                self.workspace.application_home().to_owned(),
                memory.provider,
                memory.model,
                512,
                memory.enabled,
            );
            let _ = memory
                .jobs
                .enqueue_memory_extract(job, ctx.workspace.clone(), input, active.cancel.clone())
                .await;
        }
        Ok(TaskReply {
            answers,
            meter: effects.meter,
            task: active.id.clone(),
            outcome: result.outcome,
            detail: result.kind,
            steps: result.steps,
            telemetry_saved,
            moves: effects.moves,
            can_undo: effects.can_undo,
            moves_not_approved: effects.not_approved,
            needs_inspection: effects.needs_inspection,
            project_truncated: project.truncated,
        })
    }

    pub(crate) async fn undo(&self, task: &str) -> Result<UndoReply, TaskError> {
        let guard = self
            .history
            .clone()
            .try_lock_owned()
            .map_err(|_| TaskError::Busy)?;
        {
            let state = self.state.lock().map_err(|_| TaskError::Unavailable)?;
            if state.closed || !state.undoable.contains(task) {
                return Err(TaskError::Changed);
            }
            if state.picking {
                return Err(TaskError::Busy);
            }
        }
        let workspace = self.workspace.clone();
        let owner = task.to_owned();
        let (report, _guard) = tokio::task::spawn_blocking(move || {
            let store = workspace
                .open_checkpoints()
                .map_err(|_| TaskError::Unavailable)?;
            store
                .undo_task(&owner)
                .map(|report| (report, guard))
                .map_err(|_| TaskError::Unavailable)
        })
        .await
        .map_err(|_| TaskError::Unavailable)??;
        self.diagnostics
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe_undo(report.files_restored > 0, !report.conflicts.is_empty());
        if report.conflicts.is_empty() {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .undoable
                .remove(task);
        }
        Ok(UndoReply {
            files_restored: report.files_restored,
            conflicts: report
                .conflicts
                .iter()
                .map(|path| {
                    path.strip_prefix(self.workspace.path())
                        .ok()
                        .and_then(Path::to_str)
                        .map(str::to_owned)
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests;
