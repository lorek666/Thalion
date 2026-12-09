use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use clap::{Args, Parser, Subcommand};
use thalion_core::provider::Provider;
use thalion_providers::openai::{OpenAiCompatibleConfig, OpenAiCompatibleProvider};

use crate::{app, eval, interactive};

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
    let locale = cli.locale.unwrap_or_else(detected_locale);
    match cli.command {
        Command::Chat(args) => {
            let workspace = canonical_workspace(&args.provider.workspace, &locale)?;
            if let Some(task_id) = args.mock_task {
                let (provider, message) = eval::mock_chat(&task_id, &locale)?;
                interactive::chat(
                    Box::new(provider),
                    workspace,
                    runtime_home(),
                    "mock".to_owned(),
                    Some(message),
                    interactive::ChatMode::OfflineMock,
                    &locale,
                )
                .await
            } else {
                let provider = connect(&args.provider, &locale)?;
                let model =
                    select_model(&provider, args.provider.model.as_deref(), &locale).await?;
                interactive::chat(
                    Box::new(provider),
                    workspace,
                    runtime_home(),
                    model,
                    args.provider.message,
                    interactive::ChatMode::Real,
                    &locale,
                )
                .await
            }
        }
        Command::TestConnection(args) => {
            let provider = connect(&args.provider, &locale)?;
            app::connection_test(
                &provider,
                args.provider.model.as_deref(),
                args.retest,
                &locale,
            )
            .await
        }
        Command::Undo { task, workspace } => {
            let workspace = canonical_workspace(&workspace, &locale)?;
            app::undo_from_environment(&workspace, &task, &locale)
        }
        Command::Eval {
            command:
                EvalCommand::Run {
                    tasks,
                    min_pass,
                    force_compaction,
                },
        } => eval::run(&tasks, min_pass, &locale, force_compaction).await,
    }
}

fn connect(args: &ProviderArgs, locale: &str) -> anyhow::Result<OpenAiCompatibleProvider> {
    let base_url = args
        .base_url
        .clone()
        .or_else(|| std::env::var("THALION_BASE_URL").ok())
        .ok_or_else(|| anyhow!(t!("cli.errors.base_url_required", locale = locale)))?;
    let config = OpenAiCompatibleConfig::new(base_url, "thalion", &args.keyring_account);
    OpenAiCompatibleProvider::connect(config)
        .context(t!("cli.errors.provider_unavailable", locale = locale).to_string())
}

async fn select_model(
    provider: &OpenAiCompatibleProvider,
    requested: Option<&str>,
    locale: &str,
) -> anyhow::Result<String> {
    if let Some(model) = requested {
        return Ok(model.to_owned());
    }
    if let Ok(model) = std::env::var("THALION_MODEL") {
        return Ok(model);
    }
    async_models(provider, locale).await
}

async fn async_models(
    provider: &OpenAiCompatibleProvider,
    locale: &str,
) -> Result<String, anyhow::Error> {
    provider
        .list_models()
        .await
        .map_err(|_| anyhow!(t!("cli.errors.model_unavailable", locale = locale)))?
        .into_iter()
        .next()
        .map(|model| model.id)
        .ok_or_else(|| anyhow!(t!("cli.errors.no_models", locale = locale)))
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

fn detected_locale() -> String {
    let system = std::env::var("LC_ALL")
        .ok()
        .filter(|locale| !locale.is_empty())
        .or_else(|| std::env::var("LANG").ok())
        .unwrap_or_default();
    if system.to_ascii_lowercase().starts_with("zh") {
        "zh-CN".to_owned()
    } else {
        "en".to_owned()
    }
}

fn runtime_home() -> PathBuf {
    app::default_home()
}
