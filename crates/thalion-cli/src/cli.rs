use std::io;
use std::path::{Path, PathBuf};

use crate::connection::{self, ConnectionPlan, ProviderChoice};
use crate::interactive::{ChatLaunch, ChatMode};
use crate::{app, eval, interactive, resume};
use anyhow::{Context, anyhow};
use clap::{Args, Parser, Subcommand};
use thalion_core::provider::Provider;
use thalion_core::store::UiLanguage;

#[derive(Parser)]
#[command(name = "thalion", version)]
struct Cli {
    #[arg(long, global = true, value_name = "LOCALE")]
    locale: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Chat(ChatArgs),
    #[command(name = "test-connection")]
    TestConnection(ConnectionArgs),
    Undo {
        task: String,
        #[arg(long, default_value = ".", value_name = "WORKSPACE")]
        workspace: PathBuf,
    },
    Eval {
        #[command(subcommand)]
        command: EvalCommand,
    },
}

#[derive(Args)]
struct ChatArgs {
    #[command(flatten)]
    provider: ProviderArgs,
    #[arg(long, hide = true, value_name = "TASK")]
    mock_task: Option<String>,
    #[arg(long)]
    resume: bool,
}

#[derive(Args)]
struct ConnectionArgs {
    #[command(flatten)]
    provider: ProviderArgs,
    #[arg(long)]
    retest: bool,
}

#[derive(Args)]
struct ProviderArgs {
    #[arg(long, value_enum, default_value = "relay")]
    provider: ProviderChoice,
    #[arg(long, value_name = "URL")]
    base_url: Option<String>,
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
    #[arg(long, default_value = "default", value_name = "ACCOUNT")]
    keyring_account: String,
    #[arg(long, default_value = ".", value_name = "WORKSPACE")]
    workspace: PathBuf,
    #[arg(long, value_name = "TEXT")]
    message: Option<String>,
}

#[derive(Subcommand)]
enum EvalCommand {
    Live {
        #[arg(long, value_enum)]
        provider: ProviderChoice,
        #[arg(long)]
        model: String,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long, default_value = "default")]
        keyring_account: String,
    },
    Run {
        #[arg(value_name = "TASKS")]
        tasks: PathBuf,
        #[arg(long, default_value_t = 0.9, value_name = "RATE")]
        min_pass: f64,
        #[arg(long, hide = true)]
        force_compaction: bool,
    },
}

pub async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let locale = cli
        .locale
        .as_deref()
        .and_then(UiLanguage::from_locale)
        .unwrap_or_else(detected_locale)
        .tag();
    match cli.command {
        Command::Chat(args) => chat(args, locale).await,
        Command::TestConnection(args) => {
            let plan = connection_plan(&args.provider, locale)?;
            let provider = plan.connect(locale)?;
            let result = app::connection_test(
                &provider,
                args.provider.model.as_deref(),
                args.retest,
                locale,
            )
            .await?;
            app::write_connection_result(io::stdout().lock(), &result, locale)
        }
        Command::Undo { task, workspace } => {
            let workspace = canonical_workspace(&workspace, locale)?;
            app::undo_from_environment(&workspace, &task, locale)
        }
        Command::Eval {
            command:
                EvalCommand::Live {
                    provider,
                    model,
                    base_url,
                    keyring_account,
                },
        } => {
            let relay = std::env::var("THALION_BASE_URL").ok();
            let plan = ConnectionPlan::new(
                provider,
                base_url.as_deref(),
                relay.as_deref(),
                &keyring_account,
            )
            .map_err(|err| connection::config_error(err, locale))?;
            let client = plan.connect(locale)?;
            eval::live::run(client.provider(), &model, locale)
                .await
                .context(t!("cli.errors.eval_live_failed", locale = locale).to_string())
        }
        Command::Eval {
            command:
                EvalCommand::Run {
                    tasks,
                    min_pass,
                    force_compaction,
                },
        } => eval::run(&tasks, min_pass, locale, force_compaction).await,
    }
}

fn connection_plan(args: &ProviderArgs, locale: &str) -> anyhow::Result<ConnectionPlan> {
    let relay = std::env::var("THALION_BASE_URL").ok();
    ConnectionPlan::new(
        args.provider,
        args.base_url.as_deref(),
        relay.as_deref(),
        &args.keyring_account,
    )
    .map_err(|error| connection::config_error(error, locale))
}

async fn chat(args: ChatArgs, locale: &str) -> anyhow::Result<()> {
    let workspace = canonical_workspace(&args.provider.workspace, locale)?;
    let home = app::default_home();
    let requested_first = args.provider.message.clone();
    if let Some(task_id) = args.mock_task {
        // This dedicated branch never constructs a production provider or an
        // HTTPS tool. Old mock scripts still accept their built-in task text.
        let (provider, message) = eval::mock_chat(&task_id, locale)?;
        let first = if args.resume || requested_first.is_some() {
            interactive::first_input(requested_first, locale).await?
        } else {
            Some(message)
        };
        let Some(first) = first else { return Ok(()) };
        let scope = make_scope(&workspace, "offline-mock-v1", "mock", locale)?;
        let proof = prepare_resume(
            args.resume,
            &scope,
            &home,
            &workspace,
            provider.id(),
            "mock",
            locale,
        )
        .await?;
        return interactive::chat(ChatLaunch {
            provider: &provider,
            workspace,
            home,
            model: "mock".into(),
            first,
            one_shot: true,
            mode: ChatMode::OfflineMock,
            locale,
            scope,
            proof,
        })
        .await;
    }
    // An empty/EOF launch has not requested a model operation. Wait before
    // credentials, tool initialization, database migration, or model listing.
    let one_shot = requested_first.is_some();
    let mut next = interactive::first_input(requested_first, locale).await?;
    let first = loop {
        let Some(message) = next else { return Ok(()) };
        if !message.trim().is_empty()
            && (args.resume
                || !interactive::handle_memory(&message, &home, &workspace, locale).await?)
        {
            break message;
        }
        if one_shot {
            return Ok(());
        }
        next = interactive::read_message(locale).await?;
    };
    if first.trim() == "/compact" && !args.resume {
        return interactive::print_manual_compaction(
            thalion_core::agent::ManualCompaction::NoSmallerWindow,
            locale,
        );
    }
    let provider_args = args.provider;
    let plan = connection_plan(&provider_args, locale)?;
    let connection = plan.identity()?;
    let configured_model = provider_args
        .model
        .or_else(|| std::env::var("THALION_MODEL").ok());
    let early_scope = if args.resume {
        let model = configured_model
            .as_ref()
            .filter(|model| !model.trim().is_empty())
            .ok_or_else(|| anyhow!(t!("cli.errors.resume_model", locale = locale)))?;
        let scope = make_scope(&workspace, &connection, model, locale)?;
        let proof =
            prepare_resume(true, &scope, &home, &workspace, plan.id(), model, locale).await?;
        Some((scope, proof))
    } else {
        None
    };
    let provider = plan.connect(locale)?;
    let model = match configured_model {
        Some(model) => model,
        None => provider
            .models(locale)
            .await?
            .into_iter()
            .next()
            .map(|model| model.id)
            .ok_or_else(|| anyhow!(t!("cli.errors.no_models", locale = locale)))?,
    };
    let (scope, proof) = match early_scope {
        Some(prepared) => prepared,
        None => (make_scope(&workspace, &connection, &model, locale)?, None),
    };
    interactive::chat(ChatLaunch {
        provider: provider.provider(),
        workspace,
        home,
        model,
        first,
        one_shot,
        mode: ChatMode::Real,
        locale,
        scope,
        proof,
    })
    .await
}

fn make_scope(
    workspace: &Path,
    connection: &str,
    model: &str,
    locale: &str,
) -> anyhow::Result<resume::Scope> {
    resume::Scope::new(workspace, connection, model)
        .map_err(|_| anyhow!(t!("cli.errors.resume_scope", locale = locale)))
}

// The pre-check is read-only (no SQLite migration and no framework initialization).
// Interactive chat rechecks the same pointer while owning the checkpoint lock.
async fn prepare_resume(
    requested: bool,
    scope: &resume::Scope,
    home: &Path,
    workspace: &Path,
    provider: &str,
    model: &str,
    locale: &str,
) -> anyhow::Result<Option<resume::Pointer>> {
    if !requested {
        return Ok(None);
    }
    let (proof, _) = scope
        .load(home, workspace, provider, model)
        .await
        .map_err(|_| anyhow!(t!("cli.errors.resume_not_proven", locale = locale)))?;
    Ok(Some(proof))
}

fn canonical_workspace(path: &Path, locale: &str) -> anyhow::Result<PathBuf> {
    canonicalize_path(path)
        .context(t!("cli.errors.workspace_unavailable", locale = locale).to_string())
}

pub(crate) fn canonicalize_path(path: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        dunce::canonicalize(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::canonicalize(path)
    }
}

fn detected_locale() -> UiLanguage {
    let system = std::env::var("LC_ALL")
        .ok()
        .filter(|locale| !locale.is_empty())
        .or_else(|| std::env::var("LANG").ok())
        .unwrap_or_default();
    UiLanguage::from_locale(&system).unwrap_or(UiLanguage::English)
}

#[cfg(test)]
mod t18_preflight_parse {
    use super::*;

    #[test]
    fn t18_prep_parser_accepts_three_provider_choices_without_constructing_any_client() {
        // Parse only: no dispatch, keyring, model discovery or transport.
        assert!(
            Cli::try_parse_from([
                "thalion",
                "test-connection",
                "--base-url",
                "https://relay.invalid"
            ])
            .is_ok()
        );
        let rejected = ["relay", "anthropic", "gemini"]
            .into_iter()
            .filter(|kind| {
                Cli::try_parse_from(["thalion", "test-connection", "--provider", kind]).is_err()
            })
            .collect::<Vec<_>>();
        assert!(
            rejected.is_empty(),
            "CLI parser does not yet support the requested providers: {rejected:?}"
        );
    }

    #[test]
    fn t18_prep_parser_reaches_explicit_scoped_resume_without_opening_runtime() {
        let try_parse = Cli::try_parse_from(["thalion", "chat", "--resume", "--workspace", "."]);
        assert!(
            try_parse.is_ok(),
            "CLI parser has not implemented explicit resume"
        );
    }
}
