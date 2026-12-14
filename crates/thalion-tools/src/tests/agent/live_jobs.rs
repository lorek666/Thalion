//! Real scheduler projections at the private compaction boundary.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use thalion_core::agent::ManualCompaction;
use thalion_core::context::compactor::BackgroundTask;
use thalion_core::jobs::{
    JobError, JobExecution, JobHandler, JobKind, JobRunOutcome, JobRunner, JobStatus,
    RunningJobsSource,
};
use tokio::sync::Semaphore;

const SUMMARY: &str = "## Objective\nContinue the local exercise.\n\n## Completed\nEarlier safe planning.\n\n## Changed files\n(none)\n\n## Remaining work\nFollow the current request.\n\n## Key decisions\nKeep limits unchanged.\n\n## Running background tasks\n(none)";

struct HeldJob(Arc<Semaphore>);

#[async_trait]
impl JobHandler for HeldJob {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        execution.report_progress(0.45);
        let cancel = execution.cancel_token();
        tokio::select! {
            _ = cancel.cancelled() => JobRunOutcome::Cancelled,
            permit = self.0.acquire() => {
                permit.unwrap().forget();
                JobRunOutcome::Succeeded
            }
        }
    }
}

async fn seed(
    dir: &TempDir,
    local: &ToolRegistry,
    permissions: &DefaultPermissionService,
) -> SessionHistory {
    let provider = MockProvider::new([final_reply(), final_reply(), final_reply(), final_reply()]);
    let actor = Agent::new(&provider, local, permissions, &Answer(UserAnswer::Refused));
    let mut history = SessionHistory::default();
    for id in ["archive", "recent-one", "recent-two", "recent-three"] {
        let mut task = request();
        if id == "archive" {
            task.user_message = "Earlier ordinary local planning and completed work. ".repeat(220);
        }
        assert_eq!(
            actor
                .run_task(&mut history, task, &context(dir, "live-jobs", id), |_| {})
                .await
                .outcome,
            TaskOutcome::Completed
        );
    }
    history
}

fn summary_reply() -> Reply {
    reply(
        vec![StreamEvent::TextDelta(SUMMARY.into())],
        StopReason::EndTurn,
    )
}

fn summary_reply_with_stale_job(id: &str) -> Reply {
    let summary = SUMMARY.replace(
        "## Running background tasks\n(none)",
        &format!("## Running background tasks\n{id} scheduled 45%"),
    );
    reply(vec![StreamEvent::TextDelta(summary)], StopReason::EndTurn)
}

#[tokio::test]
async fn live_jobs_compaction_reads_real_progress_and_omits_completed_jobs_and_targets() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let gate = Arc::new(Semaphore::new(0));
    let mut runner = JobRunner::open_at(dir.path(), HeldJob(gate.clone())).unwrap();
    let private_target = thalion_core::tool::new_tool_id().parse().unwrap();
    let id = runner
        .enqueue(JobKind::Scheduled, private_target)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let jobs = runner.running().await.unwrap();
            if jobs
                .iter()
                .any(|job| job.id == id.to_string() && job.progress == "45%")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let provider = MockProvider::new([
        summary_reply(),
        summary_reply_with_stale_job(&id.to_string()),
        final_reply(),
    ]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    )
    .with_running_jobs_source(&runner);
    let mut history = seed(&dir, &local, &permissions).await;
    assert!(matches!(
        actor
            .compact_history(
                &mut history,
                &request(),
                &context(&dir, "live-jobs", "running-manual"),
                |_| {}
            )
            .await,
        ManualCompaction::Applied { .. }
    ));
    let first = serde_json::to_string(&provider.requests()[0]).unwrap();
    assert!(first.contains(&id.to_string()));
    assert!(first.contains("scheduled") && first.contains("45%"));
    assert!(!first.contains(&private_target.to_string()));
    assert!(!first.contains(&dir.path().to_string_lossy().to_string()));

    gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if runner
                .list()
                .await
                .unwrap()
                .iter()
                .any(|job| job.id == id && job.status == JobStatus::Succeeded)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let mut later = seed(&dir, &local, &permissions).await;
    assert!(matches!(
        actor
            .compact_history(
                &mut later,
                &request(),
                &context(&dir, "live-jobs", "finished-manual"),
                |_| {}
            )
            .await,
        ManualCompaction::Applied { .. }
    ));
    let second = serde_json::to_string(&provider.requests()[1]).unwrap();
    assert!(!second.contains(&id.to_string()));
    assert!(!second.contains(&private_target.to_string()));
    let finish = actor
        .run_task(
            &mut later,
            request(),
            &context(&dir, "live-jobs", "after-finished"),
            |_| {},
        )
        .await;
    assert_eq!(finish.outcome, TaskOutcome::Completed);
    let resumed = serde_json::to_string(&provider.requests()[2]).unwrap();
    assert!(!resumed.contains(&id.to_string()));
    assert!(resumed.contains("## Running background tasks\\n(none)"));
    runner.shutdown().await.unwrap();
}

struct UnavailableJobs;

#[async_trait]
impl RunningJobsSource for UnavailableJobs {
    async fn running_jobs(&self) -> Result<Vec<BackgroundTask>, JobError> {
        Err(JobError::Unavailable)
    }
}

#[tokio::test]
async fn live_jobs_compaction_safely_continues_when_manifest_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let mut history = seed(&dir, &local, &permissions).await;
    let provider = MockProvider::new([
        summary_reply_with_stale_job("last-known-job"),
        final_reply(),
    ]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    )
    .with_running_jobs_source(&UnavailableJobs);
    assert!(matches!(
        actor
            .compact_history(
                &mut history,
                &request(),
                &context(&dir, "live-jobs", "unavailable-manual"),
                |_| {}
            )
            .await,
        ManualCompaction::Applied { .. }
    ));
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty());
    assert!(
        serde_json::to_string(&requests[0])
            .unwrap()
            .contains("Running background tasks:")
    );
    let done = actor
        .run_task(
            &mut history,
            request(),
            &context(&dir, "live-jobs", "after-failure"),
            |_| {},
        )
        .await;
    assert_eq!(done.outcome, TaskOutcome::Completed);
    let resumed = serde_json::to_string(&provider.requests()[1].messages).unwrap();
    assert!(resumed.contains("## Running background tasks\\nlast-known-job scheduled 45%"));
}

#[tokio::test]
async fn checkpoint_gc_running_manifest_reaches_agent_compaction() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(crate::FileCheckpointStore::open(home.path(), workspace.path()).unwrap());
    let canonical_workspace =
        thalion_core::permission::normalize_path(workspace.path(), workspace.path()).unwrap();
    for task in ["gc-first", "gc-second"] {
        let path = canonical_workspace.join(task);
        let bytes = b"synthetic checkpoint data";
        fs::write(&path, bytes).unwrap();
        store.checkpoint(task, &path, CheckpointOp::Modify).unwrap();
        let hash = thalion_core::tool::FileSnapshot::from_bytes(bytes, None).sha256;
        let targets = vec![thalion_core::tool::EffectTarget {
            path,
            before_sha256: Some(hash.clone()),
            after_sha256: Some(hash),
        }];
        store
            .log_intent(
                task,
                &Intent {
                    tool: "run_command".into(),
                    tool_call_id: task.into(),
                    approval_digest: "approved".into(),
                    targets: targets.clone(),
                },
            )
            .unwrap();
        store
            .log_effect(
                task,
                &Effect {
                    tool_call_id: task.into(),
                    state: thalion_core::tool::EffectState::Applied,
                    targets,
                },
            )
            .unwrap();
    }
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let entered_hook = entered.clone();
    let release_hook = release.clone();
    let handler = crate::CheckpointGcJob::new(store, Vec::<String>::new)
        .with_retention(crate::CheckpointRetention {
            max_age: Duration::ZERO,
            max_bytes: u64::MAX,
        })
        .with_progress_observer(move |progress, cancel| {
            if progress == 0.5 {
                entered_hook.store(true, Ordering::Release);
                while !release_hook.load(Ordering::Acquire) && !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        });
    let mut runner = JobRunner::open_at(home.path(), handler).unwrap();
    let private_target = thalion_core::tool::new_tool_id().parse().unwrap();
    let id = runner
        .enqueue(JobKind::CheckpointGc, private_target)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if entered.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if runner
                .running()
                .await
                .unwrap()
                .iter()
                .any(|job| job.id == id.to_string() && job.progress == "50%")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let local = registry();
    let permissions = DefaultPermissionService::new();
    let provider = MockProvider::new([summary_reply()]);
    let actor = Agent::new(
        &provider,
        &local,
        &permissions,
        &Answer(UserAnswer::Refused),
    )
    .with_running_jobs_source(&runner);
    let mut history = seed(&workspace, &local, &permissions).await;
    assert!(matches!(
        actor
            .compact_history(
                &mut history,
                &request(),
                &context(&workspace, "live-gc", "gc-manual"),
                |_| {}
            )
            .await,
        ManualCompaction::Applied { .. }
    ));
    let wire = serde_json::to_string(&provider.requests()[0]).unwrap();
    assert!(wire.contains(&id.to_string()));
    assert!(wire.contains("checkpoint_gc") && wire.contains("50%"));
    assert!(!wire.contains(&private_target.to_string()));
    assert!(!wire.contains(&home.path().to_string_lossy().to_string()));
    assert!(!wire.contains(&workspace.path().to_string_lossy().to_string()));
    release.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if runner
                .list()
                .await
                .unwrap()
                .iter()
                .any(|job| job.id == id && job.status == JobStatus::Succeeded)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runner.shutdown().await.unwrap();
}
