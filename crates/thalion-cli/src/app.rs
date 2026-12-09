use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use thalion_core::agent::{Agent, Approver, SessionHistory, TaskLimits, TaskRequest};
use thalion_core::event::TaskFinished;
use thalion_core::permission::DefaultPermissionService;
use thalion_core::provider::{Provider, SelfCheckKind, SelfCheckReport};
use thalion_core::store::{AsyncStore, StoreError};
use thalion_core::tool::{CancelToken, CheckpointStore, ReadLedger, ToolCtx, new_tool_id};
use thalion_providers::openai::OpenAiCompatibleProvider;
use thalion_tools::{
    FileCheckpointStore, ToolRegistry, register_command_tool, register_file_tools,
    register_http_request_tool, register_web_read_tool,
};

pub fn create_registry(runtime_home: &Path) -> anyhow::Result<ToolRegistry> {
    registry(runtime_home, true)
}

pub(crate) fn create_eval_registry(runtime_home: &Path) -> anyhow::Result<ToolRegistry> {
    // The Eval approver is scripted; it must never reach real network tools.
    registry(runtime_home, false)
}

fn registry(runtime_home: &Path, public_references: bool) -> anyhow::Result<ToolRegistry> {
    let mut registry = ToolRegistry::at(runtime_home);
    register_file_tools(&mut registry)
        .map_err(|_| anyhow!("tool registry initialization failed"))?;
    if public_references {
        register_http_request_tool(&mut registry)
            .map_err(|_| anyhow!("public HTTPS tool initialization failed"))?;
        register_web_read_tool(&mut registry)
            .map_err(|_| anyhow!("public HTML tool initialization failed"))?;
    }
    let executable = std::env::current_exe().context("CLI executable path unavailable")?;
    let runtime = runtime_home.join("sandbox");
    register_command_tool(&mut registry, &executable, &runtime)
        .map_err(|_| anyhow!("command tool initialization failed"))?;
    Ok(registry)
}

pub fn create_context(
    workspace: &Path,
    task_id: String,
    session_id: String,
    checkpoints: Arc<dyn CheckpointStore>,
) -> anyhow::Result<ToolCtx> {
    let workspace_dir =
        ToolCtx::open_workspace(workspace).context("workspace directory could not be opened")?;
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
    FileCheckpointStore::open(home, workspace)
        .map(Arc::new)
        .context("checkpoint storage could not be opened")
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
    pub max_steps: u32,
    pub include_eval_args: bool,
    pub locale: &'a str,
}

pub async fn run_task(
    task: TaskRun<'_>,
    observe: impl FnMut(&thalion_core::event::Event) + Send + 'static,
) -> (TaskFinished, Result<(), StoreError>) {
    let finish = Agent::new(
        task.provider,
        task.registry,
        task.permissions,
        task.approver,
    )
    .run_task(
        task.history,
        TaskRequest {
            model: task.model.to_owned(),
            system:
                "You are Thalion, a helpful desktop assistant. Use tools for requested changes."
                    .to_owned(),
            user_message: format!(
                "{}\n\nReply in the interface language {}.",
                task.user_message, task.locale
            ),
            max_output: 4_000,
            limits: TaskLimits {
                max_steps: task.max_steps,
                max_duration: std::time::Duration::from_secs(900),
                max_tokens: 64_000,
            },
            include_eval_args: task.include_eval_args,
        },
        task.ctx,
        observe,
    )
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

pub fn print_connection_result(
    models: &[thalion_core::provider::ModelInfo],
    report: &SelfCheckReport,
    model: &str,
    locale: &str,
) -> anyhow::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", t!("cli.connection.success", locale = locale))?;
    writeln!(
        stdout,
        "{}",
        t!("cli.connection.model", locale = locale, model = model)
    )?;
    for item in &report.items {
        let name = match item.kind {
            SelfCheckKind::Tools => t!("cli.connection.check.tools", locale = locale),
            SelfCheckKind::Streaming => t!("cli.connection.check.streaming", locale = locale),
            SelfCheckKind::LongContext => t!("cli.connection.check.long_context", locale = locale),
            SelfCheckKind::PromptCache => t!("cli.connection.check.prompt_cache", locale = locale),
        };
        let result = if item.passed {
            t!("cli.connection.check.passed", locale = locale)
        } else {
            t!("cli.connection.check.failed", locale = locale)
        };
        writeln!(stdout, "{name}: {result}")?;
    }
    writeln!(
        stdout,
        "{}",
        t!(
            "cli.connection.models",
            locale = locale,
            count = models.len()
        )
    )?;
    for model in models.iter().take(8) {
        writeln!(stdout, "- {}", model.id)?;
    }
    Ok(())
}

pub fn default_home() -> PathBuf {
    thalion_core::store::thalion_home()
}

pub async fn connection_test(
    provider: &OpenAiCompatibleProvider,
    requested_model: Option<&str>,
    retest: bool,
    locale: &str,
) -> anyhow::Result<()> {
    let models = provider
        .test_connection()
        .await
        .map_err(|_| anyhow!(t!("cli.errors.connection_failed", locale = locale)))?;
    let model = match requested_model {
        Some(model) => model.to_owned(),
        None => models
            .first()
            .map(|model| model.id.clone())
            .ok_or_else(|| anyhow!(t!("cli.errors.no_models", locale = locale)))?,
    };
    let (report, persisted) = provider
        .check_connection_model(&model, retest)
        .await
        .map_err(|_| anyhow!(t!("cli.errors.capability_storage_failed", locale = locale)))?;
    print_connection_result(&models, &report, &model, locale)?;
    if !persisted {
        writeln!(
            io::stdout().lock(),
            "{}",
            t!("cli.connection.cache_not_updated", locale = locale)
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
