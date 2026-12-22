use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use tokio::sync::{
    Mutex,
    mpsc::{self, Receiver},
};

use anyhow::Context;
use async_trait::async_trait;
use thalion_core::agent::{
    Agent, ApprovalRequest, Approver, CtrlC, ManualCompaction, SessionHistory,
};
use thalion_core::event::{Event, TaskFinished, UsageRecorded};
use thalion_core::permission::{DefaultPermissionService, Risk, UserAnswer};
use thalion_core::provider::{CacheInputAccounting, Provider, ProviderErrorKind};
use thalion_core::session::{LimitKind, Message, Part, Role, TaskEndKind, TaskOutcome};
use thalion_core::store::{
    AsyncStore, ExplicitMemory, MemoryError, MemoryIntent, MemoryScope, memory_intent,
};
use thalion_core::tool::{CheckpointStore, EffectState};
use thalion_tools::ToolRegistry;

use crate::{app, resume};

#[derive(Clone, Copy)]
pub(crate) enum ChatMode {
    Real,
    OfflineMock,
}

fn registry_for_chat(
    home: &std::path::Path,
    mode: ChatMode,
    locale: &str,
) -> anyhow::Result<ToolRegistry> {
    match mode {
        ChatMode::Real => app::create_registry(home, locale),
        ChatMode::OfflineMock => app::create_eval_registry_with_locale(home, locale),
    }
}

pub(crate) struct ChatLaunch<'a> {
    pub provider: &'a dyn Provider,
    pub workspace: PathBuf,
    pub home: PathBuf,
    pub model: String,
    pub first: String,
    pub one_shot: bool,
    pub mode: ChatMode,
    pub locale: &'a str,
    pub scope: resume::Scope,
    pub proof: Option<resume::Pointer>,
}

pub(crate) async fn chat(launch: ChatLaunch<'_>) -> anyhow::Result<()> {
    let ChatLaunch {
        provider,
        workspace,
        home,
        model,
        first,
        one_shot,
        mode,
        locale,
        scope,
        proof,
    } = launch;
    let store = app::open_checkpoints_with_locale(&workspace, &home, locale)?;
    let checkpoint_store: Arc<dyn CheckpointStore> = store.clone();
    let mut current_proof = proof;
    let (identity, mut history) = if let Some(expected) = current_proof.as_ref() {
        // The pointer was checked before selecting a real provider. Recheck it
        // under the application's exclusive checkpoint-owner lock before use.
        let (actual, history) = scope
            .load(&home, &workspace, provider.id(), &model)
            .await
            .map_err(|_| anyhow::anyhow!(t!("cli.errors.resume_not_proven", locale = locale)))?;
        if &actual != expected {
            return Err(anyhow::anyhow!(t!(
                "cli.errors.resume_not_proven",
                locale = locale
            )));
        }
        writeln!(
            io::stdout().lock(),
            "{}",
            t!("cli.chat.resumed", locale = locale)
        )?;
        current_proof = Some(actual.clone());
        (actual.identity(), history)
    } else {
        (
            scope
                .new_session()
                .map_err(|_| anyhow::anyhow!(t!("cli.errors.resume_scope", locale = locale)))?,
            SessionHistory::default(),
        )
    };
    let session_id = &identity.id;
    let telemetry_store = AsyncStore::open_at(home.clone())
        .await
        .map_err(|_| anyhow::anyhow!(t!("cli.errors.telemetry_unavailable", locale = locale)))?;
    let registry = registry_for_chat(&home, mode, locale)?;
    let permissions = DefaultPermissionService::new();
    let approver = ConsoleApprover {
        locale: locale.to_owned(),
    };
    let mut restored_limit_notice = current_proof
        .as_ref()
        .and_then(|pointer| pointer.pending_limit);
    let mut next_message = Some(first);

    loop {
        let message = match next_message.take() {
            Some(message) => Some(message),
            None => read_message(locale).await?,
        };
        let Some(message) = message else { break };
        if message.trim().is_empty() {
            continue;
        }
        if handle_memory(&message, &home, &workspace, locale).await? {
            if one_shot {
                break;
            }
            continue;
        }

        let task_id = app::new_task_id();
        let ctx = app::create_context_with_locale(
            &workspace,
            task_id.clone(),
            session_id.clone(),
            checkpoint_store.clone(),
            locale,
        )?;
        let _interrupt = CtrlC::install(ctx.cancel.clone())
            .context(t!("cli.errors.interrupt_unavailable", locale = locale).to_string())?;
        let observer = usage_observer(provider.cache_input_accounting(), locale.to_owned());

        if message.trim() == "/compact" {
            let actor = Agent::new(provider, &registry, &permissions, &approver);
            let settings = app::task_settings(&model, String::new(), 1, false, locale);
            let outcome = actor
                .compact_history(&mut history, &settings, &ctx, observer)
                .await;
            telemetry_store
                .append_task_telemetry(
                    session_id.clone(),
                    task_id,
                    workspace.clone(),
                    history.take_task_telemetry(),
                )
                .await
                .map_err(|_| {
                    anyhow::anyhow!(t!("cli.errors.telemetry_not_saved", locale = locale))
                })?;
            print_manual_compaction(outcome, locale)?;
        } else {
            let mut dynamic_reference = recall(&home, &workspace, &message)
                .await
                .unwrap_or_default();
            if let Some(limit) = restored_limit_notice.take() {
                let notice = serde_json::json!({"thalion.limit_reached":limit}).to_string();
                if !dynamic_reference.is_empty() {
                    dynamic_reference.push_str("\n\n");
                }
                dynamic_reference.push_str(&notice);
            }
            let task_start = history.messages().len();
            let can_undo_files = Arc::new(AtomicBool::new(false));
            let observed_undo = Arc::clone(&can_undo_files);
            let mut observer = observer;
            let (finish, telemetry) = app::run_task(
                app::TaskRun {
                    provider,
                    registry: &registry,
                    telemetry_store: &telemetry_store,
                    permissions: &permissions,
                    approver: &approver,
                    history: &mut history,
                    ctx: &ctx,
                    model: &model,
                    user_message: message,
                    dynamic_reference,
                    max_steps: 40,
                    include_eval_args: false,
                    locale,
                },
                move |event| {
                    // The registry emits the file result after journaling its
                    // effect. An approval, an undo checkpoint alone, or an
                    // unknown command effect is not evidence of an applied edit.
                    if matches!(event, Event::ToolFinished(done)
                        if matches!(done.effect, Some(EffectState::Applied | EffectState::Partial))
                            && done.targets.as_ref().is_some_and(|targets| !targets.is_empty()))
                    {
                        observed_undo.store(true, Ordering::Relaxed);
                    }
                    observer(event);
                },
            )
            .await;
            let mut display = &history.messages()[task_start..];
            if matches!(finish.kind, Some(TaskEndKind::Limit(_))) {
                // Controller limit markers are solely model-facing.
                display = &display[..display.len().saturating_sub(1)];
            }
            print_answer(display, &workspace, locale)?;
            print_task_result(
                &finish,
                &task_id,
                can_undo_files.load(Ordering::Relaxed),
                locale,
            )?;
            telemetry.map_err(|_| {
                anyhow::anyhow!(t!("cli.errors.telemetry_not_saved", locale = locale))
            })?;
            if let Some(TaskEndKind::Limit(limit)) = finish.kind {
                if let Some(pointer) = current_proof.as_ref() {
                    current_proof = Some(
                        scope
                            .set_limit_notice(&home, pointer, Some(limit))
                            .await
                            .map_err(|_| {
                                anyhow::anyhow!(t!("cli.errors.resume_not_saved", locale = locale))
                            })?,
                    );
                }
            } else if finish.outcome == TaskOutcome::Completed {
                if let Some(pair) = history.resumable_text(task_start, &finish, &workspace) {
                    let rows = telemetry_store
                        .append_messages(session_id.clone(), pair.into())
                        .await
                        .map_err(|_| {
                            anyhow::anyhow!(t!("cli.errors.resume_not_saved", locale = locale))
                        })?;
                    current_proof =
                        Some(scope.save(&home, &identity, &rows).await.map_err(|_| {
                            anyhow::anyhow!(t!("cli.errors.resume_not_saved", locale = locale))
                        })?);
                } else if let Some(pointer) = current_proof.as_ref()
                    && pointer.pending_limit.is_some()
                {
                    current_proof = Some(
                        scope
                            .set_limit_notice(&home, pointer, None)
                            .await
                            .map_err(|_| {
                                anyhow::anyhow!(t!("cli.errors.resume_not_saved", locale = locale))
                            })?,
                    );
                }
            }
        }
        if one_shot {
            break;
        }
    }
    Ok(())
}

pub(crate) async fn handle_memory(
    message: &str,
    home: &Path,
    workspace: &Path,
    locale: &str,
) -> anyhow::Result<bool> {
    let Some(intent) = memory_intent(message, workspace) else {
        return Ok(false);
    };
    let result = match intent {
        MemoryIntent::Sensitive => Err(MemoryError::Sensitive),
        MemoryIntent::Clarify => {
            writeln!(
                io::stdout().lock(),
                "{}",
                t!("cli.chat.memory_separate", locale = locale)
            )?;
            return Ok(true);
        }
        MemoryIntent::Save(text) => {
            let content = text.to_owned();
            let home = home.to_owned();
            let workspace = workspace.to_owned();
            tokio::task::spawn_blocking(move || {
                ExplicitMemory::open_at(&home, &workspace)?.remember(
                    MemoryScope::Workspace,
                    &content,
                    std::time::SystemTime::now().into(),
                )
            })
            .await
            .unwrap_or(Err(MemoryError::Unavailable))
        }
    };
    let notice = match result {
        Ok(_) => t!("cli.chat.memory_saved", locale = locale),
        Err(MemoryError::InvalidContent) => t!("cli.chat.memory_invalid", locale = locale),
        Err(MemoryError::Sensitive) => t!("cli.chat.memory_sensitive", locale = locale),
        Err(MemoryError::ScopeFull) => t!("cli.chat.memory_full", locale = locale),
        Err(MemoryError::Unavailable | MemoryError::InvalidWorkspace) => {
            t!("cli.chat.memory_unavailable", locale = locale)
        }
    };
    writeln!(io::stdout().lock(), "{notice}")?;
    Ok(true)
}

pub(crate) async fn recall(
    home: &Path,
    workspace: &Path,
    message: &str,
) -> Result<String, MemoryError> {
    let home = home.to_owned();
    let workspace = workspace.to_owned();
    let message = message.to_owned();
    tokio::task::spawn_blocking(move || {
        ExplicitMemory::open_at(&home, &workspace)?.recall_tail(&message)
    })
    .await
    .map_err(|_| MemoryError::Unavailable)?
}

fn usage_observer(
    basis: CacheInputAccounting,
    locale: String,
) -> impl FnMut(&Event) + Send + 'static {
    move |event| {
        if let Event::UsageRecorded(record) = event {
            // Exactly the completed typed model observation, not token-chunk
            // notifications, guessing from model labels, or summarizing SQL rows.
            let _ = writeln!(
                io::stdout().lock(),
                "{}",
                usage_text(record, basis, &locale)
            );
        }
    }
}

fn usage_text(record: &UsageRecorded, basis: CacheInputAccounting, locale: &str) -> String {
    let unknown = t!("cli.chat.not_reported", locale = locale);
    let count = |value: Option<u64>| value.map_or_else(|| unknown.to_string(), |n| n.to_string());
    let cache = record.usage.cache_hit_rate(basis).map_or_else(
        || unknown.to_string(),
        |rate| format!("{:.1}%", rate * 100.0),
    );
    t!(
        "cli.chat.usage",
        locale = locale,
        turn = record.step,
        input = count(record.usage.input),
        output = count(record.usage.output),
        total = count(record.usage.total),
        estimate = count(record.estimated_input),
        cache = cache,
    )
    .to_string()
}

pub(crate) fn print_manual_compaction(
    result: ManualCompaction,
    locale: &str,
) -> anyhow::Result<()> {
    let note = match result {
        ManualCompaction::Applied {
            before_tokens,
            after_tokens,
        } => t!(
            "cli.chat.compacted",
            locale = locale,
            before = before_tokens,
            after = after_tokens
        ),
        ManualCompaction::NoSmallerWindow => {
            t!("cli.chat.compaction_not_beneficial", locale = locale)
        }
        ManualCompaction::Cancelled => t!("cli.chat.compaction_cancelled", locale = locale),
        ManualCompaction::Unavailable => t!("cli.chat.compaction_unavailable", locale = locale),
    };
    writeln!(io::stdout().lock(), "{note}")?;
    Ok(())
}

pub(crate) async fn first_input(
    message: Option<String>,
    locale: &str,
) -> anyhow::Result<Option<String>> {
    if let Some(message) = message {
        return Ok((!message.trim().is_empty()).then_some(message));
    }
    writeln!(
        io::stdout().lock(),
        "{}",
        t!("cli.chat.controls", locale = locale)
    )?;
    while let Some(message) = read_message(locale).await? {
        if !message.trim().is_empty() {
            return Ok(Some(message));
        }
    }
    Ok(None)
}

type InputLines = Mutex<Receiver<io::Result<String>>>;

static INPUT_LINES: OnceLock<InputLines> = OnceLock::new();

fn input_lines() -> &'static InputLines {
    INPUT_LINES.get_or_init(|| {
        let (sender, receiver) = mpsc::channel(16);
        let thread_sender = sender.clone();
        let spawned = std::thread::Builder::new()
            .name("thalion-stdin".to_owned())
            .spawn(move || {
                let stdin = io::stdin();
                let mut stdin = stdin.lock();
                loop {
                    let mut line = String::new();
                    match stdin.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if thread_sender.blocking_send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = thread_sender.blocking_send(Err(error));
                            break;
                        }
                    }
                }
            });
        if let Err(error) = spawned {
            let _ = sender.try_send(Err(error));
        }
        Mutex::new(receiver)
    })
}

async fn read_input_line() -> io::Result<Option<String>> {
    let mut receiver = input_lines().lock().await;
    match receiver.recv().await {
        Some(Ok(line)) => Ok(Some(line)),
        Some(Err(error)) => Err(error),
        None => Ok(None),
    }
}

pub(crate) async fn read_message(locale: &str) -> anyhow::Result<Option<String>> {
    {
        let mut stdout = io::stdout().lock();
        write!(stdout, "{}", t!("cli.chat.prompt", locale = locale))?;
        stdout.flush()?;
    }
    Ok(read_input_line()
        .await?
        .map(|message| message.trim_end().to_owned()))
}

fn print_answer(messages: &[Message], workspace: &Path, locale: &str) -> anyhow::Result<()> {
    let answer = messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .and_then(|message| {
            message.parts.iter().rev().find_map(|part| match part {
                Part::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
        });
    if let Some(answer) = answer {
        let display = thalion_core::telemetry::redact(answer, workspace)
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
            .collect::<String>();
        writeln!(io::stdout().lock(), "{display}")?;
    } else {
        writeln!(
            io::stdout().lock(),
            "{}",
            t!("cli.chat.no_answer", locale = locale)
        )?;
    }
    Ok(())
}

fn task_result_text(outcome: &TaskOutcome, kind: Option<&TaskEndKind>, locale: &str) -> String {
    match (outcome, kind) {
        (_, Some(TaskEndKind::Limit(LimitKind::CompactionExhausted))) => {
            t!("cli.chat.compaction_exhausted", locale = locale)
        }
        (_, Some(TaskEndKind::Error(ProviderErrorKind::ContextOverflow))) => {
            t!("cli.chat.context_too_large", locale = locale)
        }
        (TaskOutcome::Completed, _) => t!("cli.chat.completed", locale = locale),
        (TaskOutcome::LimitReached, _) => t!("cli.chat.limit_reached", locale = locale),
        (TaskOutcome::Cancelled, _) => t!("cli.chat.cancelled", locale = locale),
        (TaskOutcome::Truncated, _) => t!("cli.chat.truncated", locale = locale),
        (TaskOutcome::Error, _) => t!("cli.chat.failed", locale = locale),
    }
    .to_string()
}

fn print_task_result(
    finish: &TaskFinished,
    task_id: &str,
    can_undo_files: bool,
    locale: &str,
) -> anyhow::Result<()> {
    let result = task_result_text(&finish.outcome, finish.kind.as_ref(), locale);
    let key = if can_undo_files {
        "cli.chat.task_result"
    } else {
        "cli.chat.task_result_no_undo"
    };
    writeln!(
        io::stdout().lock(),
        "{}",
        t!(key, locale = locale, result = result, task = task_id)
    )?;
    Ok(())
}

#[derive(Clone)]
struct ConsoleApprover {
    locale: String,
}

#[async_trait]
impl Approver for ConsoleApprover {
    async fn approve(&self, request: &ApprovalRequest) -> UserAnswer {
        ask_user(request, &self.locale).await
    }
}

async fn ask_user(request: &ApprovalRequest, locale: &str) -> UserAnswer {
    let prompt = confirmation_text(request, locale);
    {
        let mut stdout = io::stdout().lock();
        if writeln!(stdout, "{prompt}").is_err()
            || writeln!(stdout, "{}", t!("cli.confirm.answer", locale = locale)).is_err()
            || stdout.flush().is_err()
        {
            return UserAnswer::Refused;
        }
    }
    let Ok(Some(answer)) = read_input_line().await else {
        return UserAnswer::Refused;
    };
    let answer = answer.trim().to_ascii_lowercase();
    if (locale.starts_with("zh") && matches!(answer.as_str(), "是" | "允许"))
        || (!locale.starts_with("zh") && matches!(answer.as_str(), "y" | "yes"))
    {
        UserAnswer::Approved
    } else {
        UserAnswer::Refused
    }
}

pub fn confirmation_text(request: &ApprovalRequest, locale: &str) -> String {
    let prompt = match request.risk {
        Risk::Normal => t!("cli.confirm.normal", locale = locale, tool = request.tool),
        Risk::Dangerous => t!(
            "cli.confirm.dangerous",
            locale = locale,
            tool = request.tool
        ),
    };
    let mut lines = vec![prompt.to_string()];
    for path in &request.paths {
        lines.push(path.display().to_string());
    }
    if let Some(destination) = &request.network_destination {
        lines.push(
            t!(
                "cli.confirm.public_https_destination",
                locale = locale,
                destination = destination
            )
            .to_string(),
        );
    }
    if let Some(argv) = &request.argv {
        lines.push(
            t!(
                "cli.confirm.command_detail",
                locale = locale,
                argv = format!("{argv:?}")
            )
            .to_string(),
        );
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    #[test]
    fn t17_real_chat_keeps_readers_and_mock_chat_registers_neither() {
        let home = tempfile::tempdir().unwrap();
        let real = registry_for_chat(home.path(), ChatMode::Real, "en").unwrap();
        let mock = registry_for_chat(home.path(), ChatMode::OfflineMock, "en").unwrap();
        let names = |registry: ToolRegistry| {
            registry
                .schemas("synthetic")
                .into_iter()
                .map(|tool| tool.name)
                .filter(|name| matches!(name.as_str(), "http_request" | "web_read"))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(real), ["http_request", "web_read"]);
        assert!(names(mock).is_empty());
    }

    #[test]
    fn t15_cli_shows_the_exact_approved_public_url_as_a_destination() {
        let request = ApprovalRequest {
            tool_call_id: "public-ref".into(),
            tool: "http_request".into(),
            summary_key: "permission.confirm".into(),
            risk: Risk::Normal,
            approval_digest: "digest".into(),
            paths: Vec::new(),
            argv: None,
            network_destination: Some("https://example.com/reference".into()),
        };
        let en = confirmation_text(&request, "en");
        let zh = confirmation_text(&request, "zh-CN");
        assert!(en.contains("Public HTTPS destination: https://example.com/reference"));
        assert!(zh.contains("公开 HTTPS 地址：https://example.com/reference"));
        assert!(!en.contains("Command details:"));
    }

    #[test]
    fn t14_context_stops_have_a_localized_actionable_status() {
        let exhausted = TaskEndKind::Limit(LimitKind::CompactionExhausted);
        let overflow = TaskEndKind::Error(ProviderErrorKind::ContextOverflow);
        assert!(
            task_result_text(&TaskOutcome::LimitReached, Some(&exhausted), "en")
                .contains("three attempts")
        );
        assert!(
            task_result_text(&TaskOutcome::LimitReached, Some(&exhausted), "zh-CN")
                .contains("压缩三次")
        );
        assert!(task_result_text(&TaskOutcome::Error, Some(&overflow), "en").contains("shorter"));
        assert!(task_result_text(&TaskOutcome::Error, Some(&overflow), "zh-CN").contains("缩短"));
    }

    use super::*;

    #[test]
    fn confirmation_text_is_localized_and_shows_original_arguments() {
        let request = ApprovalRequest {
            tool_call_id: "call-1".into(),
            tool: "run_command".into(),
            summary_key: "permission.confirm".into(),
            risk: Risk::Dangerous,
            approval_digest: "digest".into(),
            paths: vec![PathBuf::from("/workspace")],
            argv: Some(vec!["rm".into(), "-rf".into(), "./important".into()]),
            network_destination: None,
        };
        let chinese = confirmation_text(&request, "zh-CN");
        let english = confirmation_text(&request, "en");
        assert!(chinese.contains("危险"));
        assert!(english.contains("dangerous"));
        assert!(chinese.contains("[\"rm\", \"-rf\", \"./important\"]"));
        assert_ne!(chinese, english);
    }
}

#[cfg(test)]
mod t18_console_path {
    use super::*;
    use thalion_core::agent::ToolDispatcher;
    use thalion_core::context::budget::TokenEstimator;
    use thalion_core::provider::{ChatRequest, StopReason, StreamEvent, Usage};
    use thalion_core::store::{Store, UsageFilter};
    use thalion_providers::mock::{MockProvider, Reply};

    const REMEMBER: &str = "The green lamp marks the start of the ordinary notes.";
    const SUMMARY: &str = "## Objective\nFinish the local notes.\n\n## Completed\nReviewed the old paragraphs.\n\n## Changed files\n(none)\n\n## Remaining work\nKeep the lamp near the desk.\n\n## Key decisions\nNo file changes.\n\n## Running background tasks\n(none)";

    fn reply(answer: &str) -> Reply {
        Reply::Stream(vec![
            Ok(StreamEvent::Usage(Usage {
                input: Some(20),
                cached_input: Some(0),
                output: Some(5),
                total: Some(25),
                ..Usage::default()
            })),
            Ok(StreamEvent::TextDelta(answer.to_owned())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ])
    }

    #[tokio::test]
    async fn explicit_memory_is_local_and_recalled_on_the_next_matching_cli_task()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace)?;
        let workspace = crate::cli::canonicalize_path(&workspace)?;
        let home = temp.path().join("home");
        let provider = MockProvider::new([reply("OK"), reply("OK")]);
        for (index, message) in [
            "记住：password: synthetic-example",
            "Remember: use blue calendar headings",
            "piano",
            "calendar",
        ]
        .into_iter()
        .enumerate()
        {
            chat(ChatLaunch {
                provider: &provider,
                workspace: workspace.clone(),
                home: home.clone(),
                model: "mock".into(),
                first: message.into(),
                one_shot: true,
                mode: ChatMode::OfflineMock,
                locale: "zh-CN",
                scope: resume::Scope::new(&workspace, "fake-only", "mock")?,
                proof: None,
            })
            .await?;
            assert_eq!(provider.requests().len(), index.saturating_sub(1));
        }
        let requests = provider.requests();
        assert!(!requests[0].dynamic_environment.contains("blue calendar"));
        assert!(requests[1].dynamic_environment.contains("blue calendar"));
        assert!(!serde_json::to_string(&requests)?.contains("synthetic-example"));
        assert!(!serde_json::to_string(&requests[1].messages)?.contains("blue calendar"));
        Ok(())
    }

    #[tokio::test]
    async fn t18_real_interactive_scope_projects_on_reconnect_and_slash_command_writes_metadata_only()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let local = temp.path().join("local");
        std::fs::create_dir(&local)?;
        let workspace = crate::cli::canonicalize_path(&local)?;
        let home = workspace
            .parent()
            .ok_or_else(|| io::Error::other("fixture parent missing"))?
            .join("home");
        let scope = resume::Scope::new(&workspace, "fake-only", "mock")?;
        let mut proof = None;
        for (index, text) in [
            format!(
                "{REMEMBER} {}",
                "A normal local paragraph about the green lamp and the shelves. ".repeat(135)
            ),
            "First recent turn.".into(),
            "Second recent turn.".into(),
            "Third recent turn.".into(),
        ]
        .into_iter()
        .enumerate()
        {
            let fixture = MockProvider::new([reply("Understood.")]);
            chat(ChatLaunch {
                provider: &fixture,
                workspace: workspace.clone(),
                home: home.clone(),
                model: "mock".into(),
                first: text,
                one_shot: true,
                mode: ChatMode::OfflineMock,
                locale: if index % 2 == 0 { "en" } else { "zh-CN" },
                scope: scope.clone(),
                proof,
            })
            .await?;
            let observed = fixture.requests();
            assert_eq!(observed.len(), 1, "only the fresh mock task is sent");
            let locale = if index % 2 == 0 { "en" } else { "zh-CN" };
            assert_eq!(
                observed[0].dynamic_environment,
                format!("Reply in the user's UI language: {locale}")
            );
            assert!(!serde_json::to_string(&observed[0].messages)?.contains("Reply in"));
            assert!(
                observed[0]
                    .tools
                    .iter()
                    .all(|tool| !matches!(tool.name.as_str(), "http_request" | "web_read"))
            );
            if index > 0 {
                assert!(serde_json::to_string(&observed[0].messages)?.contains(REMEMBER));
            }
            let (anchor, actual) = scope.load(&home, &workspace, "mock", "mock").await?;
            assert_eq!(actual.messages().len(), (index + 1) * 2);
            assert!(!serde_json::to_string(actual.messages())?.contains("Reply in"));
            proof = Some(anchor);
        }
        let anchor = proof
            .clone()
            .ok_or_else(|| io::Error::other("resume proof missing"))?;
        let (_, safe_history) = scope.load(&home, &workspace, "mock", "mock").await?;
        let full_tools =
            registry_for_chat(&home, ChatMode::OfflineMock, "en")?.specs(&anchor.session_id);
        assert!(!full_tools.is_empty());
        let expected_before = TokenEstimator::new()
            .estimate(&ChatRequest {
                model: "mock".into(),
                system: app::task_settings("mock", String::new(), 1, false, "en").system,
                messages: safe_history.messages().to_vec(),
                dynamic_environment: "Reply in the user's UI language: en".into(),
                tools: full_tools,
                max_output: 4_000,
                cache_key: Some(anchor.session_id.clone()),
            })
            .total;
        let fixture = MockProvider::new([reply(SUMMARY)]);
        chat(ChatLaunch {
            provider: &fixture,
            workspace: workspace.clone(),
            home: home.clone(),
            model: "mock".into(),
            first: "/compact".into(),
            one_shot: true,
            mode: ChatMode::OfflineMock,
            locale: "en",
            scope: scope.clone(),
            proof,
        })
        .await?;
        let wire = fixture.requests();
        assert_eq!(wire.len(), 1);
        assert!(wire[0].tools.is_empty() && !serde_json::to_string(&wire)?.contains("/compact"));
        assert!(wire[0].dynamic_environment.is_empty());
        let store = Store::open_at(&home)?;
        assert_eq!(store.session_messages(&anchor.session_id)?.len(), 8);
        let saved = store.events(&anchor.session_id)?;
        let compaction = saved
            .iter()
            .find_map(|event| match event {
                Event::Compacted(record) => Some(record),
                _ => None,
            })
            .ok_or_else(|| io::Error::other("compaction metadata not saved"))?;
        assert!(compaction.before_tokens > compaction.after_tokens);
        assert_eq!(
            compaction.before_tokens, expected_before,
            "manual budget must include the actual safe foreground tool schema"
        );
        let usage = saved
            .iter()
            .find_map(|event| match event {
                Event::UsageRecorded(record) if record.meta.task_id == compaction.meta.task_id => {
                    Some(record)
                }
                _ => None,
            })
            .ok_or_else(|| io::Error::other("manual usage not saved"))?;
        let stats = store.usage_records(UsageFilter {
            session_id: Some(&anchor.session_id),
            task_id: usage.meta.task_id.as_deref(),
            model: None,
        })?;
        assert_eq!(stats.len(), 1);
        assert_eq!(
            usage_text(usage, CacheInputAccounting::Inclusive, "en"),
            format!(
                "Model turn 1 tokens: input 20, output 5, total 25, estimated input {}; cache hit 0.0%.",
                usage.estimated_input.unwrap()
            )
        );
        let mut unknown = usage.clone();
        unknown.usage.cached_input = None;
        assert!(
            usage_text(&unknown, CacheInputAccounting::Inclusive, "zh-CN")
                .contains("缓存命中 未报告")
        );
        let mut twelve = usage.clone();
        twelve.usage.cached_input = Some(12);
        twelve.usage.cache_write_input = Some(8);
        assert!(
            usage_text(&twelve, CacheInputAccounting::Uncached, "en").contains("cache hit 30.0%")
        );
        assert!(
            usage_text(&twelve, CacheInputAccounting::Unknown, "en")
                .contains("cache hit not reported")
        );

        let diagnostic = store.events_jsonl(&anchor.session_id)?;
        assert!(
            !diagnostic.contains(SUMMARY)
                && !diagnostic.contains(REMEMBER)
                && !diagnostic.contains("/compact")
        );
        assert_eq!(
            scope.load(&home, &workspace, "mock", "mock").await?.0,
            anchor
        );
        Ok(())
    }
}
