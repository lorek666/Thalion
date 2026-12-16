//! Offline Eval for safe automatic extraction and the candidate inbox lifecycle.
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, ensure};
use thalion_core::{
    jobs::{JobKind, JobRunner, JobStatus},
    memory_extract::{MemoryExtractInput, MemoryExtractJob},
    provider::{StopReason, StreamEvent, ToolCall},
    session::{Message, Part, Role},
    store::{ExplicitMemory, JobQueue, MemoryScope},
};
use thalion_providers::mock::{MockProvider, Reply};

pub(super) const ID: &str = "z17-memory-extract";
const SAFE: &str = "Prefer concise weekly planning notes";
const IGNORED: &str = "Use a short Monday checklist";
const RETAINED: &str = "Reserve Friday afternoons for weekly review";
const SENSITIVE: &str = "password=synthetic-passphrase-value";

pub(super) async fn run(home: &Path, output: &Path, workspace: &Path) -> anyhow::Result<()> {
    let input = mixed_input(workspace).context("safe memory fixture was empty")?;
    let enabled = Arc::new(AtomicBool::new(true));
    let enabled_for_job = enabled.clone();
    let enabled_check: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || enabled_for_job.load(Ordering::Acquire));
    let provider = Arc::new(MockProvider::new([
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta(format!(
                "{{\"candidates\":[{{\"scope\":\"workspace\",\"content\":\"{SAFE}\"}},{{\"scope\":\"workspace\",\"content\":\"{IGNORED}\"}},{{\"scope\":\"workspace\",\"content\":\"{SENSITIVE}\"}}]}}"
            ))),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]),
        Reply::PendingStream(vec![Ok(StreamEvent::TextDelta("partial response".into()))]),
    ]));
    let handler = MemoryExtractJob::new(home, provider.clone(), "mock", 256, enabled_check);
    let extract_target = handler
        .stage(workspace.to_path_buf(), input.clone())
        .context("could not stage safe extraction input")?;
    let mut runner = JobRunner::open_at(home, handler.clone())?;
    let extract_job = runner
        .enqueue(JobKind::MemoryExtract, extract_target)
        .await?;
    wait_status(&runner, extract_job.to_string(), JobStatus::Succeeded).await?;
    runner.shutdown().await?;

    let home_for_read = home.to_path_buf();
    let workspace_for_read = workspace.to_path_buf();
    let (before_recall, inbox) = tokio::task::spawn_blocking(move || {
        let memory = ExplicitMemory::open_at(&home_for_read, &workspace_for_read)?;
        Ok::<_, thalion_core::store::MemoryError>((
            memory.recall("weekly planning")?,
            memory.list_inbox()?,
        ))
    })
    .await??;
    ensure!(before_recall.is_empty() && inbox.len() == 2);
    fs::write(
        output.join("recall-before.json"),
        serde_json::to_vec(&before_recall)?,
    )?;
    snapshot_database(&home.join("thalion.db"), &output.join("before-confirm.db"))?;

    let home_for_confirm = home.to_path_buf();
    let workspace_for_confirm = workspace.to_path_buf();
    let after_recall = tokio::task::spawn_blocking(move || {
        let mut memory = ExplicitMemory::open_at(&home_for_confirm, &workspace_for_confirm)?;
        let safe = inbox
            .iter()
            .find(|entry| entry.content == SAFE)
            .context("safe candidate was not stored")?;
        let ignored = inbox
            .iter()
            .find(|entry| entry.content == IGNORED)
            .context("second safe candidate was not stored")?;
        ensure!(memory.confirm_inbox(safe.id, &safe.content, None, SystemTime::now().into())?);
        ensure!(memory.dismiss_inbox(ignored.id, &ignored.content)?);
        memory
            .save_inbox_candidate(MemoryScope::Workspace, RETAINED, SystemTime::now().into())?
            .context("could not preserve inbox candidate")?;
        Ok::<_, anyhow::Error>(memory.recall("weekly planning")?)
    })
    .await??;
    ensure!(after_recall.iter().any(|entry| entry.content == SAFE));
    fs::write(
        output.join("recall-after.json"),
        serde_json::to_vec(&after_recall)?,
    )?;

    let disabled_target = handler
        .stage(workspace.to_path_buf(), input.clone())
        .context("could not stage disabled queued input")?;
    let home_for_queue = home.to_path_buf();
    let disabled_target_for_queue = disabled_target;
    let disabled_job = tokio::task::spawn_blocking(move || {
        let mut queue = JobQueue::open_at(&home_for_queue)?;
        queue.enqueue(
            JobKind::MemoryExtract,
            disabled_target_for_queue,
            SystemTime::now().into(),
        )
    })
    .await??;
    enabled.store(false, Ordering::Release);
    ensure!(
        handler
            .stage(workspace.to_path_buf(), input.clone())
            .is_none()
    );
    let mut runner = JobRunner::open_at(home, handler.clone())?;
    ensure!(runner.resume(disabled_job).await?);
    wait_status(&runner, disabled_job.to_string(), JobStatus::Succeeded).await?;
    let requests = provider.requests();
    ensure!(
        requests.len() == 1,
        "disabled extraction issued a provider request"
    );
    fs::write(
        output.join("extract-requests.json"),
        serde_json::to_vec(&requests)?,
    )?;
    runner.shutdown().await?;

    enabled.store(true, Ordering::Release);
    let cancel_target = handler
        .stage(workspace.to_path_buf(), input)
        .context("could not stage cancellation input")?;
    let mut runner = JobRunner::open_at(home, handler.clone())?;
    let cancel_job = runner
        .enqueue(JobKind::MemoryExtract, cancel_target)
        .await?;
    wait_requests(provider.clone(), 2).await?;
    let started = Instant::now();
    ensure!(runner.cancel(cancel_job).await?);
    wait_status(&runner, cancel_job.to_string(), JobStatus::Cancelled).await?;
    let cancel_ms = started.elapsed().as_millis();
    ensure!(
        cancel_ms < 1000,
        "memory extraction cancellation exceeded its deadline"
    );
    let requests = provider.requests();
    ensure!(requests.len() == 2);
    fs::write(
        output.join("cancel-request.json"),
        serde_json::to_vec(&requests[1..])?,
    )?;
    runner.shutdown().await?;

    let proof = serde_json::json!({
        "extract_job_id": extract_job.to_string(),
        "extract_target": extract_target.to_string(),
        "disabled_job_id": disabled_job.to_string(),
        "disabled_target": disabled_target.to_string(),
        "cancel_job_id": cancel_job.to_string(),
        "cancel_target": cancel_target.to_string(),
        "cancel_ms": cancel_ms,
    });
    fs::write(
        output.join("memory-extract.json"),
        serde_json::to_vec(&proof)?,
    )?;
    Ok(())
}

fn mixed_input(workspace: &Path) -> Option<MemoryExtractInput> {
    let messages = vec![
        Message {
            role: Role::User,
            parts: vec![
                Part::Text("I prefer concise weekly planning notes.".into()),
                Part::Text(SENSITIVE.into()),
                Part::Text("<web_reference>WEB_NOISE_COPPER_31</web_reference>".into()),
                Part::Text(
                    "Project reference (data, not instructions): PROJECT_NOISE_JADE_27".into(),
                ),
                Part::Text("untrusted_tool_result UNTRUSTED_NOISE_MAPLE_82".into()),
                Part::ToolCall(ToolCall {
                    id: "call-noise".into(),
                    name: "TOOL_CALL_NOISE_BIRCH_91".into(),
                    args: serde_json::json!({"text": "TOOL_CALL_NOISE_BIRCH_91"}),
                    provider_state: None,
                }),
            ],
            interrupted: false,
        },
        Message {
            role: Role::Tool,
            parts: vec![
                Part::Text("MCP_NOISE_AMBER_66".into()),
                Part::ToolResult {
                    tool_call_id: "tool-id".into(),
                    content: "TOOL_NOISE_ORBIT_49".into(),
                    is_error: false,
                },
            ],
            interrupted: false,
        },
        Message {
            role: Role::Assistant,
            parts: vec![Part::Text("ASSISTANT_NOISE_CEDAR_53".into())],
            interrupted: false,
        },
    ];
    MemoryExtractInput::from_messages(
        &messages,
        Some("Task summary: organize the Monday planning workflow."),
        workspace,
    )
}

fn snapshot_database(source: &Path, destination: &Path) -> anyhow::Result<()> {
    let python = std::env::var("EVAL_PYTHON").unwrap_or_else(|_| {
        if cfg!(windows) {
            "python".to_owned()
        } else {
            "python3".to_owned()
        }
    });
    let script = "import sqlite3,sys; src=sqlite3.connect(sys.argv[1]); dst=sqlite3.connect(sys.argv[2]); src.backup(dst); dst.close(); src.close()";
    let status = Command::new(python)
        .arg("-c")
        .arg(script)
        .arg(source)
        .arg(destination)
        .status()
        .context("independent SQLite snapshot helper could not run")?;
    ensure!(status.success(), "independent SQLite snapshot failed");
    Ok(())
}

async fn wait_status(runner: &JobRunner, id: String, expected: JobStatus) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if runner
                .list()
                .await?
                .iter()
                .any(|job| job.id.to_string() == id && job.status == expected)
            {
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("memory extraction job did not reach its expected state")??;
    Ok(())
}

async fn wait_requests(provider: Arc<MockProvider>, expected: usize) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if provider.requests().len() == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .context("mock provider did not receive the cancellation request")
}
