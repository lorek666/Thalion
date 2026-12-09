use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use tokio::sync::{
    Mutex,
    mpsc::{self, Receiver},
};

use anyhow::Context;
use async_trait::async_trait;
use thalion_core::agent::{ApprovalRequest, Approver, CtrlC, SessionHistory};
use thalion_core::event::TaskFinished;
use thalion_core::permission::{DefaultPermissionService, Risk, UserAnswer};
use thalion_core::provider::{Provider, ProviderErrorKind};
use thalion_core::session::{LimitKind, Message, Part, Role, TaskEndKind, TaskOutcome};
use thalion_core::store::AsyncStore;
use thalion_core::tool::CheckpointStore;
use thalion_tools::ToolRegistry;

use crate::app;

#[derive(Clone, Copy)]
pub(crate) enum ChatMode {
    Real,
    OfflineMock,
}

fn registry_for_chat(home: &std::path::Path, mode: ChatMode) -> anyhow::Result<ToolRegistry> {
    match mode {
        ChatMode::Real => app::create_registry(home),
        ChatMode::OfflineMock => app::create_eval_registry(home),
    }
}

pub(crate) async fn chat(
    provider: Box<dyn Provider>,
    workspace: PathBuf,
    home: PathBuf,
    model: String,
    first_message: Option<String>,
    mode: ChatMode,
    locale: &str,
) -> anyhow::Result<()> {
    let store = app::open_checkpoints(&workspace, &home)
        .context(t!("cli.errors.checkpoint_unavailable", locale = locale).to_string())?;
    let checkpoint_store: Arc<dyn CheckpointStore> = store.clone();
    let telemetry_store = AsyncStore::open_at(home.clone())
        .await
        .map_err(|_| anyhow::anyhow!(t!("cli.errors.telemetry_unavailable", locale = locale)))?;
    let registry = registry_for_chat(&home, mode)?;
    let permissions = DefaultPermissionService::new();
    let approver = ConsoleApprover {
        locale: locale.to_owned(),
    };
    let session_id = app::new_task_id();
    let mut history = SessionHistory::default();
    let single_message = first_message.is_some();
    let mut next_message = first_message;

    loop {
        let message = match next_message.take() {
            Some(message) => Some(message),
            None => read_message(locale).await?,
        };
        let Some(message) = message else {
            break;
        };
        if message.trim().is_empty() {
            continue;
        }

        let task_id = app::new_task_id();
        let ctx = app::create_context(
            &workspace,
            task_id.clone(),
            session_id.clone(),
            checkpoint_store.clone(),
        )?;
        let _interrupt = CtrlC::install(ctx.cancel.clone())
            .context(t!("cli.errors.interrupt_unavailable", locale = locale).to_string())?;
        let task_start = history.messages().len();
        let (finish, telemetry) = app::run_task(
            app::TaskRun {
                provider: provider.as_ref(),
                registry: &registry,
                telemetry_store: &telemetry_store,
                permissions: &permissions,
                approver: &approver,
                history: &mut history,
                ctx: &ctx,
                model: &model,
                user_message: message,
                max_steps: 20,
                include_eval_args: false,
                locale,
            },
            |_| {},
        )
        .await;
        let mut display = &history.messages()[task_start..];
        if finish.kind == Some(TaskEndKind::Limit(LimitKind::CompactionExhausted)) {
            // The internal limit marker is for the next model request, not
            // the person's answer. The localized status below explains it.
            display = &display[..display.len().saturating_sub(1)];
        }
        print_answer(display, locale)?;
        print_task_result(&finish, &task_id, locale)?;
        telemetry
            .map_err(|_| anyhow::anyhow!(t!("cli.errors.telemetry_not_saved", locale = locale)))?;
        if single_message {
            break;
        }
    }
    Ok(())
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

async fn read_message(locale: &str) -> anyhow::Result<Option<String>> {
    {
        let mut stdout = io::stdout().lock();
        write!(stdout, "{}", t!("cli.chat.prompt", locale = locale))?;
        stdout.flush()?;
    }
    Ok(read_input_line()
        .await?
        .map(|message| message.trim_end().to_owned()))
}

fn print_answer(messages: &[Message], locale: &str) -> anyhow::Result<()> {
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
        writeln!(io::stdout().lock(), "{answer}")?;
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

fn print_task_result(finish: &TaskFinished, task_id: &str, locale: &str) -> anyhow::Result<()> {
    let result = task_result_text(&finish.outcome, finish.kind.as_ref(), locale);
    writeln!(
        io::stdout().lock(),
        "{}",
        t!(
            "cli.chat.task_result",
            locale = locale,
            result = result,
            task = task_id
        )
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
        let real = registry_for_chat(home.path(), ChatMode::Real).unwrap();
        let mock = registry_for_chat(home.path(), ChatMode::OfflineMock).unwrap();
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
