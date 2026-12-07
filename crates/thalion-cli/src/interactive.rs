use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use thalion_core::agent::{ApprovalRequest, Approver, CtrlC, SessionHistory};
use thalion_core::permission::{DefaultPermissionService, Risk, UserAnswer};
use thalion_core::provider::Provider;
use thalion_core::session::{Part, Role, TaskOutcome};
use thalion_core::tool::CheckpointStore;

use crate::app;

pub async fn chat(
    provider: Box<dyn Provider>,
    workspace: PathBuf,
    home: PathBuf,
    model: String,
    first_message: Option<String>,
    locale: &str,
) -> anyhow::Result<()> {
    let store = app::open_checkpoints(&workspace, &home)
        .context(t!("cli.errors.checkpoint_unavailable", locale = locale).to_string())?;
    let checkpoint_store: Arc<dyn CheckpointStore> = store.clone();
    let registry = app::create_registry(&home)?;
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
            None => read_message(locale)?,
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
        let finish = app::run_task(
            app::TaskRun {
                provider: provider.as_ref(),
                registry: &registry,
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
        print_answer(&history, locale)?;
        print_task_result(&finish.outcome, &task_id, locale)?;
        if single_message {
            break;
        }
    }
    Ok(())
}

fn read_message(locale: &str) -> anyhow::Result<Option<String>> {
    let mut stdout = io::stdout().lock();
    write!(stdout, "{}", t!("cli.chat.prompt", locale = locale))?;
    stdout.flush()?;
    let mut message = String::new();
    let read = io::stdin().lock().read_line(&mut message)?;
    if read == 0 {
        return Ok(None);
    }
    Ok(Some(message.trim_end().to_owned()))
}

fn print_answer(history: &SessionHistory, locale: &str) -> anyhow::Result<()> {
    let answer = history
        .messages()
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

fn print_task_result(outcome: &TaskOutcome, task_id: &str, locale: &str) -> anyhow::Result<()> {
    let result = match outcome {
        TaskOutcome::Completed => t!("cli.chat.completed", locale = locale),
        TaskOutcome::LimitReached => t!("cli.chat.limit_reached", locale = locale),
        TaskOutcome::Cancelled => t!("cli.chat.cancelled", locale = locale),
        TaskOutcome::Truncated => t!("cli.chat.truncated", locale = locale),
        TaskOutcome::Error => t!("cli.chat.failed", locale = locale),
    };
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
        let locale = self.locale.clone();
        let request = request.clone();
        tokio::task::spawn_blocking(move || ask_user(&request, &locale))
            .await
            .unwrap_or(UserAnswer::Refused)
    }
}

fn ask_user(request: &ApprovalRequest, locale: &str) -> UserAnswer {
    let mut stdout = io::stdout().lock();
    let prompt = confirmation_text(request, locale);
    if writeln!(stdout, "{prompt}").is_err() {
        return UserAnswer::Refused;
    }
    if writeln!(stdout, "{}", t!("cli.confirm.answer", locale = locale)).is_err() {
        return UserAnswer::Refused;
    }
    if stdout.flush().is_err() {
        return UserAnswer::Refused;
    }
    let mut answer = String::new();
    if io::stdin().lock().read_line(&mut answer).is_err() {
        return UserAnswer::Refused;
    }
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
        };
        let chinese = confirmation_text(&request, "zh-CN");
        let english = confirmation_text(&request, "en");
        assert!(chinese.contains("危险"));
        assert!(english.contains("dangerous"));
        assert!(chinese.contains("[\"rm\", \"-rf\", \"./important\"]"));
        assert_ne!(chinese, english);
    }
}
