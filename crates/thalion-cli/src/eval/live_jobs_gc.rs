//! Real checkpoint cleanup, cancellation and its private compaction manifest.
use super::*;
use anyhow::ensure;
use std::time::Duration;
use thalion_core::{
    agent::{Agent, ManualCompaction},
    jobs::{JobKind, JobRunner},
    tool::{
        CancelToken, CheckpointOp, Effect, EffectState, EffectTarget, FileSnapshot, Intent, ToolCtx,
    },
};
use thalion_tools::{CheckpointGcJob, CheckpointRetention, FileCheckpointStore};

pub(super) const ID: &str = "z16-live-jobs-gc";

pub(super) async fn run(
    home: &Path,
    output: &Path,
    workspace: &Path,
    store: Arc<FileCheckpointStore>,
    ctx: &ToolCtx,
    locale: &str,
) -> anyhow::Result<()> {
    let workspace = crate::cli::canonicalize_path(workspace)?;
    for task in ["gc-first", "gc-second"] {
        let path = workspace.join(task);
        let bytes = b"synthetic checkpoint data";
        fs::write(&path, bytes)?;
        store.checkpoint(task, &path, CheckpointOp::Modify)?;
        let hash = FileSnapshot::from_bytes(bytes, None).sha256;
        let targets = vec![EffectTarget {
            path,
            before_sha256: Some(hash.clone()),
            after_sha256: Some(hash),
        }];
        store.log_intent(
            task,
            &Intent {
                tool: "run_command".into(),
                tool_call_id: task.into(),
                approval_digest: "approved".into(),
                targets: targets.clone(),
            },
        )?;
        store.log_effect(
            task,
            &Effect {
                tool_call_id: task.into(),
                state: EffectState::Applied,
                targets,
            },
        )?;
    }
    let handler = CheckpointGcJob::new(store, Vec::new)
        .with_retention(CheckpointRetention {
            max_age: Duration::ZERO,
            max_bytes: u64::MAX,
        })
        .with_progress_observer(move |progress, cancel: &CancelToken| {
            if progress == 0.5 {
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
    let mut runner = JobRunner::open_at(home, handler)?;
    let result = async {
        let target = new_tool_id().parse()?;
        let id = runner.enqueue(JobKind::CheckpointGc, target).await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if runner
                    .running()
                    .await?
                    .iter()
                    .any(|job| job.id == id.to_string() && job.progress == "50%")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            anyhow::Ok(())
        })
        .await??;
        let registry = app::create_eval_registry_with_locale(home, locale)?;
        let permissions = DefaultPermissionService::new();
        let mut history = SessionHistory::default();
        compression::prime(&mut history, &registry, &permissions, ctx).await?;
        let seed = MockProvider::new([text_reply("Noted.")]);
        let approver = EvalApprover(UserAnswer::Refused);
        let seed_actor = Agent::new(&seed, &registry, &permissions, &approver);
        let seed_ctx = ToolCtx {
            task_id: new_tool_id(),
            ..ctx.clone()
        };
        let settings =
            app::task_settings("mock", "Warm the local history.".into(), 1, false, locale);
        let result = seed_actor
            .run_task(&mut history, settings, &seed_ctx, |_| {})
            .await;
        ensure!(result.outcome == TaskOutcome::Completed);
        let provider = compression::provider(Vec::new());
        let actor = Agent::new(
            &provider,
            &registry,
            &permissions,
            &EvalApprover(UserAnswer::Refused),
        )
        .with_running_jobs_source(&runner);
        let events_before = history.events().len();
        let settings = app::task_settings("mock", "Continue the fixture.".into(), 1, false, locale);
        let compacted = actor
            .compact_history(&mut history, &settings, ctx, |_| {})
            .await;
        ensure!(matches!(compacted, ManualCompaction::Applied { .. }));
        fs::write(
            output.join("compaction-requests.json"),
            serde_json::to_vec(&provider.requests())?,
        )?;
        let event = history
            .events()
            .into_iter()
            .skip(events_before)
            .find(|event| matches!(event, Event::Compacted(_)))
            .context("missing installed compaction")?;
        let followup = MockProvider::new([text_reply("Noted.")]);
        let next_ctx = ToolCtx {
            task_id: new_tool_id(),
            ..ctx.clone()
        };
        let resumed = Agent::new(&followup, &registry, &permissions, &approver)
            .run_task(&mut history, settings, &next_ctx, |_| {})
            .await;
        ensure!(resumed.outcome == TaskOutcome::Completed);
        let requests = followup.requests();
        ensure!(requests.len() == 1);
        fs::write(
            output.join("installed-window.json"),
            serde_json::to_vec(&json!({"event": event, "messages": requests[0].messages}))?,
        )?;
        let started = tokio::time::Instant::now();
        ensure!(runner.cancel(id).await?);
        let cancel_ms = started.elapsed().as_millis();
        ensure!(
            cancel_ms < 1000,
            "checkpoint cancellation exceeded its deadline"
        );
        fs::write(
            output.join("live-jobs-gc.json"),
            serde_json::to_vec(&json!({"job_id": id, "target": target, "cancel_ms": cancel_ms}))?,
        )?;
        anyhow::Ok(())
    }
    .await;
    let shutdown = runner.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}
