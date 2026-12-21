use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::connection::{Connection, check_error};
use anyhow::{Context, anyhow};
use thalion_core::agent::{Agent, Approver, SessionHistory, TaskRequest};
use thalion_core::event::TaskFinished;
use thalion_core::permission::DefaultPermissionService;
use thalion_core::provider::{ModelInfo, Provider, ProviderError, SelfCheckKind, SelfCheckReport};
use thalion_core::store::{AsyncStore, StoreError, UiLanguage};
use thalion_core::tool::{CancelToken, CheckpointStore, ReadLedger, ToolCtx, new_tool_id};
use thalion_tools::{
    FileCheckpointStore, ToolRegistry, register_command_tool, register_file_tools,
    register_http_request_tool, register_web_read_tool,
};

pub fn create_registry(runtime_home: &Path, locale: &str) -> anyhow::Result<ToolRegistry> {
    registry(runtime_home, true, locale)
}

pub(crate) fn create_eval_registry(runtime_home: &Path) -> anyhow::Result<ToolRegistry> {
    registry(runtime_home, false, "en")
}

pub(crate) fn create_eval_registry_with_locale(
    runtime_home: &Path,
    locale: &str,
) -> anyhow::Result<ToolRegistry> {
    if locale == "en" {
        return create_eval_registry(runtime_home);
    }
    // The Eval approver is scripted; it must never reach real network tools.
    registry(runtime_home, false, locale)
}

fn registry(
    runtime_home: &Path,
    public_references: bool,
    locale: &str,
) -> anyhow::Result<ToolRegistry> {
    let mut registry = ToolRegistry::at(runtime_home);
    register_file_tools(&mut registry)
        .map_err(|_| anyhow!(t!("cli.errors.tool_setup_failed", locale = locale)))?;
    if public_references {
        register_http_request_tool(&mut registry)
            .map_err(|_| anyhow!(t!("cli.errors.tool_setup_failed", locale = locale)))?;
        register_web_read_tool(&mut registry)
            .map_err(|_| anyhow!(t!("cli.errors.tool_setup_failed", locale = locale)))?;
    }
    let executable = std::env::current_exe()
        .map_err(|_| anyhow!(t!("cli.errors.tool_setup_failed", locale = locale)))?;
    let runtime = runtime_home.join("sandbox");
    register_command_tool(&mut registry, &executable, &runtime)
        .map_err(|_| anyhow!(t!("cli.errors.tool_setup_failed", locale = locale)))?;
    Ok(registry)
}

pub fn create_context(
    workspace: &Path,
    task_id: String,
    session_id: String,
    checkpoints: Arc<dyn CheckpointStore>,
) -> anyhow::Result<ToolCtx> {
    create_context_inner(workspace, task_id, session_id, checkpoints, "en")
}

pub fn create_context_with_locale(
    workspace: &Path,
    task_id: String,
    session_id: String,
    checkpoints: Arc<dyn CheckpointStore>,
    locale: &str,
) -> anyhow::Result<ToolCtx> {
    if locale == "en" {
        return create_context(workspace, task_id, session_id, checkpoints);
    }
    create_context_inner(workspace, task_id, session_id, checkpoints, locale)
}

fn create_context_inner(
    workspace: &Path,
    task_id: String,
    session_id: String,
    checkpoints: Arc<dyn CheckpointStore>,
    locale: &str,
) -> anyhow::Result<ToolCtx> {
    let workspace_dir = ToolCtx::open_workspace(workspace)
        .context(t!("cli.errors.workspace_unavailable", locale = locale).to_string())?;
    Ok(ToolCtx {
        session_id,
        task_id,
        workspace: workspace.to_path_buf(),
        workspace_dir,
        cancel: CancelToken::new(),
        ledger: Arc::new(ReadLedger::default()),
        checkpoints,
    })
}

pub fn open_checkpoints(workspace: &Path, home: &Path) -> anyhow::Result<Arc<FileCheckpointStore>> {
    open_checkpoints_inner(workspace, home, "en")
}

pub fn open_checkpoints_with_locale(
    workspace: &Path,
    home: &Path,
    locale: &str,
) -> anyhow::Result<Arc<FileCheckpointStore>> {
    if locale == "en" {
        return open_checkpoints(workspace, home);
    }
    open_checkpoints_inner(workspace, home, locale)
}

fn open_checkpoints_inner(
    workspace: &Path,
    home: &Path,
    locale: &str,
) -> anyhow::Result<Arc<FileCheckpointStore>> {
    FileCheckpointStore::open(home, workspace)
        .map(Arc::new)
        .context(t!("cli.errors.checkpoint_unavailable", locale = locale).to_string())
}

pub struct TaskRun<'a> {
    pub provider: &'a dyn Provider,
    pub telemetry_store: &'a AsyncStore,
    pub registry: &'a ToolRegistry,
    pub permissions: &'a DefaultPermissionService,
    pub approver: &'a dyn Approver,
    pub history: &'a mut SessionHistory,
    pub ctx: &'a ToolCtx,
    pub model: &'a str,
    pub user_message: String,
    pub dynamic_reference: String,
    pub max_steps: u32,
    pub include_eval_args: bool,
    pub locale: &'a str,
}

pub async fn run_task(
    task: TaskRun<'_>,
    observe: impl FnMut(&thalion_core::event::Event) + Send + 'static,
) -> (TaskFinished, Result<(), StoreError>) {
    let mut request = task_settings(
        task.model,
        task.user_message,
        task.max_steps,
        task.include_eval_args,
        task.locale,
    );
    request.project_memory = thalion_tools::load_project_memory(task.ctx).await.text;
    if !task.dynamic_reference.is_empty() {
        request.dynamic_environment.push_str("\n\n");
        request
            .dynamic_environment
            .push_str(&task.dynamic_reference);
    }
    let finish = Agent::new(
        task.provider,
        task.registry,
        task.permissions,
        task.approver,
    )
    .run_task(task.history, request, task.ctx, observe)
    .await;
    let saved = task
        .telemetry_store
        .append_task_telemetry(
            task.ctx.session_id.clone(),
            task.ctx.task_id.clone(),
            task.ctx.workspace.clone(),
            task.history.take_task_telemetry(),
        )
        .await;
    (finish, saved)
}

pub fn task_settings(
    model: &str,
    user_message: String,
    max_steps: u32,
    include_eval_args: bool,
    locale: &str,
) -> TaskRequest {
    let language = UiLanguage::from_locale(locale).unwrap_or(UiLanguage::English);
    let mut request = TaskRequest::conversation(model, user_message, language);
    request.limits.max_steps = max_steps;
    request.include_eval_args = include_eval_args;
    request
}

pub fn new_task_id() -> String {
    new_tool_id()
}

pub fn undo_from_environment(workspace: &Path, task: &str, locale: &str) -> anyhow::Result<()> {
    let store = FileCheckpointStore::from_environment(workspace)
        .context(t!("cli.errors.checkpoint_unavailable", locale = locale).to_string())?;
    undo_with_store(&store, task, locale).map(|_| ())
}

pub fn undo_with_store(
    store: &FileCheckpointStore,
    task: &str,
    locale: &str,
) -> anyhow::Result<thalion_core::tool::UndoReport> {
    let report = store
        .undo_task(task)
        .context(t!("cli.errors.undo_failed", locale = locale).to_string())?;
    print_undo_result(task, &report, locale)?;
    Ok(report)
}

fn print_undo_result(
    task: &str,
    report: &thalion_core::tool::UndoReport,
    locale: &str,
) -> anyhow::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(
        stdout,
        "{}",
        t!(
            "cli.undo.result",
            locale = locale,
            task = task,
            restored = report.files_restored,
            conflicts = report.conflicts.len()
        )
    )?;
    for path in &report.conflicts {
        writeln!(stdout, "{}", path.display())?;
    }
    Ok(())
}

pub(crate) struct ConnectionResult {
    models: usize,
    report: SelfCheckReport,
    persisted: bool,
}

pub(crate) fn write_connection_result(
    mut stdout: impl Write,
    result: &ConnectionResult,
    locale: &str,
) -> anyhow::Result<()> {
    writeln!(stdout, "{}", t!("cli.connection.success", locale = locale))?;
    let mut supported = 0;
    for item in &result.report.items {
        let name = match item.kind {
            SelfCheckKind::Tools => t!("cli.connection.check.tools", locale = locale),
            SelfCheckKind::Streaming => t!("cli.connection.check.streaming", locale = locale),
            SelfCheckKind::LongContext => t!("cli.connection.check.long_context", locale = locale),
            SelfCheckKind::PromptCache => t!("cli.connection.check.prompt_cache", locale = locale),
        };
        let detected = if item.passed {
            supported += 1;
            t!("cli.connection.check.passed", locale = locale)
        } else {
            t!("cli.connection.check.failed", locale = locale)
        };
        writeln!(
            stdout,
            "{}",
            t!(
                "cli.connection.check_result",
                locale = locale,
                name = name,
                status = detected
            )
        )?;
    }
    writeln!(
        stdout,
        "{}",
        t!(
            "cli.connection.models",
            locale = locale,
            count = result.models
        )
    )?;
    if !result.persisted {
        writeln!(
            stdout,
            "{}",
            t!("cli.connection.cache_not_updated", locale = locale)
        )?;
    }
    writeln!(
        stdout,
        "{}",
        if supported == 4 {
            t!("cli.connection.next_chat", locale = locale)
        } else {
            t!("cli.connection.next_limited", locale = locale)
        }
    )?;
    Ok(())
}

pub fn default_home() -> PathBuf {
    thalion_core::store::thalion_home()
}

/// Small adapter boundary so connection command output/decisions are testable
/// without opening the keyring or a provider transport.
#[async_trait::async_trait]
pub(crate) trait ConnectionProbe: Sync {
    async fn list(&self) -> Result<Vec<ModelInfo>, ProviderError>;
    async fn check(&self, model: &str, retest: bool)
    -> Result<(SelfCheckReport, bool), StoreError>;
}

#[async_trait::async_trait]
impl ConnectionProbe for Connection {
    async fn list(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.provider().list_models().await
    }
    async fn check(
        &self,
        model: &str,
        retest: bool,
    ) -> Result<(SelfCheckReport, bool), StoreError> {
        self.check(model, retest).await
    }
}

pub(crate) async fn connection_test(
    probe: &dyn ConnectionProbe,
    requested_model: Option<&str>,
    retest: bool,
    locale: &str,
) -> anyhow::Result<ConnectionResult> {
    let models = probe
        .list()
        .await
        .map_err(|error| check_error(error.category(), locale))?;
    let model = match requested_model {
        Some(model) => model.to_owned(),
        None => models
            .first()
            .map(|model| model.id.clone())
            .ok_or_else(|| anyhow!(t!("cli.errors.no_models", locale = locale)))?,
    };
    let (report, persisted) = probe
        .check(&model, retest)
        .await
        .map_err(|_| anyhow!(t!("cli.errors.capability_storage_failed", locale = locale)))?;
    Ok(ConnectionResult {
        models: models.len(),
        report,
        persisted,
    })
}

#[cfg(test)]
mod tests;
