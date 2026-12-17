use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use tempfile::tempdir;
use tokio::sync::mpsc;
use ulid::Ulid;

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Receipt {
    id: Ulid,
    kind: JobKind,
    target: Ulid,
    permission_scope: String,
    was_cancelled: bool,
}

struct RecordingHandler {
    receipts: mpsc::UnboundedSender<Receipt>,
    cancel: bool,
}

#[async_trait]
impl JobHandler for RecordingHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        let cancel = execution.cancel_token();
        execution.report_progress(0.2);
        execution.report_progress(0.7);
        let _ = self.receipts.send(Receipt {
            id: execution.id(),
            kind: execution.kind(),
            target: execution.target(),
            permission_scope: execution.permission_scope(),
            was_cancelled: cancel.is_cancelled(),
        });
        if self.cancel {
            cancel.cancelled().await;
            JobRunOutcome::Cancelled
        } else {
            JobRunOutcome::Succeeded
        }
    }
}

async fn wait_for_terminal_rows(runner: &JobRunner, ids: &[Ulid]) -> Vec<JobRecord> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let rows = runner.list().await.unwrap();
            if ids.iter().all(|id| {
                rows.iter().any(|row| {
                    row.id == *id
                        && matches!(
                            row.status,
                            JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled
                        )
                })
            }) {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[test]
fn router_builder_rejects_empty_and_duplicate_routes_and_orders_kinds() {
    assert!(matches!(
        JobRouter::builder().build(),
        Err(JobRouterError::Empty)
    ));

    let (sender, _) = mpsc::unbounded_channel();
    let duplicate = JobRouter::builder()
        .route(
            JobKind::McpRefresh,
            RecordingHandler {
                receipts: sender.clone(),
                cancel: false,
            },
        )
        .unwrap()
        .route(
            JobKind::McpRefresh,
            RecordingHandler {
                receipts: sender,
                cancel: false,
            },
        );
    assert!(matches!(
        duplicate,
        Err(JobRouterError::DuplicateKind(JobKind::McpRefresh))
    ));

    let (sender, _) = mpsc::unbounded_channel();
    let router = JobRouter::builder()
        .route_arc(
            JobKind::CheckpointGc,
            Arc::new(RecordingHandler {
                receipts: sender.clone(),
                cancel: false,
            }),
        )
        .unwrap()
        .route(
            JobKind::Compact,
            RecordingHandler {
                receipts: sender.clone(),
                cancel: false,
            },
        )
        .unwrap()
        .route(
            JobKind::MemoryExtract,
            RecordingHandler {
                receipts: sender,
                cancel: false,
            },
        )
        .unwrap()
        .build()
        .unwrap();
    assert!(router.has_route(JobKind::Compact));
    assert!(!router.has_route(JobKind::Scheduled));
    assert_eq!(
        router.registered_kinds(),
        [
            JobKind::Compact,
            JobKind::MemoryExtract,
            JobKind::CheckpointGc
        ]
    );
    assert_eq!(
        router
            .registered_kinds()
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
}

#[tokio::test]
async fn router_debug_lists_kinds_without_exposing_handler_state() {
    #[derive(Debug)]
    struct HandlerWithPrivateState(&'static str);

    #[async_trait]
    impl JobHandler for HandlerWithPrivateState {
        async fn run(&self, _execution: JobExecution) -> JobRunOutcome {
            let _ = self.0;
            JobRunOutcome::Succeeded
        }
    }

    let router = JobRouter::builder()
        .route(
            JobKind::Compact,
            HandlerWithPrivateState("private-handler-marker"),
        )
        .unwrap()
        .build()
        .unwrap();
    let debug = format!("{router:?}");

    assert!(debug.contains("Compact"));
    assert!(!debug.contains("private-handler-marker"));
}

#[tokio::test]
async fn router_dispatches_by_kind_and_preserves_execution_context() {
    let home = tempdir().unwrap();
    let (receipts, mut received) = mpsc::unbounded_channel();
    let router = JobRouter::builder()
        .route(
            JobKind::Compact,
            RecordingHandler {
                receipts: receipts.clone(),
                cancel: false,
            },
        )
        .unwrap()
        .route(
            JobKind::MemoryExtract,
            RecordingHandler {
                receipts: receipts.clone(),
                cancel: false,
            },
        )
        .unwrap()
        .route(
            JobKind::McpRefresh,
            RecordingHandler {
                receipts: receipts.clone(),
                cancel: false,
            },
        )
        .unwrap()
        .route(
            JobKind::CheckpointGc,
            RecordingHandler {
                receipts,
                cancel: false,
            },
        )
        .unwrap()
        .build()
        .unwrap();
    let mut runner = JobRunner::open_at(home.path(), router.clone()).unwrap();
    let targets: Vec<_> = [
        JobKind::Compact,
        JobKind::MemoryExtract,
        JobKind::McpRefresh,
        JobKind::CheckpointGc,
        JobKind::Scheduled,
    ]
    .into_iter()
    .map(|kind| {
        let target = Ulid::generate();
        (kind, target)
    })
    .collect();
    let ids = futures::future::join_all(targets.iter().map(|(kind, target)| {
        let runner = &runner;
        async move {
            (
                *kind,
                *target,
                runner.enqueue(*kind, *target).await.unwrap(),
            )
        }
    }))
    .await;

    let mut receipts = Vec::new();
    for _ in 0..4 {
        receipts.push(
            tokio::time::timeout(Duration::from_secs(3), received.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    let rows = wait_for_terminal_rows(
        &runner,
        &ids.iter().map(|(_, _, id)| *id).collect::<Vec<_>>(),
    )
    .await;
    for (kind, target, id) in &ids {
        let status = rows.iter().find(|row| row.id == *id).unwrap().status;
        assert_eq!(
            status,
            if *kind == JobKind::Scheduled {
                JobStatus::Failed
            } else {
                JobStatus::Succeeded
            }
        );
        if *kind != JobKind::Scheduled {
            let receipt = receipts.iter().find(|receipt| receipt.id == *id).unwrap();
            assert_eq!(receipt.kind, *kind);
            assert_eq!(receipt.target, *target);
            assert!(
                receipt
                    .permission_scope
                    .starts_with(&format!("job:{id}:attempt:"))
            );
            assert!(!receipt.was_cancelled);
        }
    }
    assert_eq!(receipts.len(), 4);
    assert!(
        runner
            .list()
            .await
            .unwrap()
            .iter()
            .any(|job| { job.kind == JobKind::Scheduled && job.status == JobStatus::Failed })
    );
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn router_forwards_cancel_token_to_selected_handler_without_cross_cancelling() {
    let home = tempdir().unwrap();
    let (receipts, mut received) = mpsc::unbounded_channel();
    let router = JobRouter::builder()
        .route(
            JobKind::McpRefresh,
            RecordingHandler {
                receipts: receipts.clone(),
                cancel: true,
            },
        )
        .unwrap()
        .route(
            JobKind::CheckpointGc,
            RecordingHandler {
                receipts,
                cancel: false,
            },
        )
        .unwrap()
        .build()
        .unwrap();
    let mut runner = JobRunner::open_at(home.path(), router).unwrap();
    let refresh_target = Ulid::generate();
    let gc_target = Ulid::generate();
    let refresh = runner
        .enqueue(JobKind::McpRefresh, refresh_target)
        .await
        .unwrap();
    let gc = runner
        .enqueue(JobKind::CheckpointGc, gc_target)
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.id, second.id);
    assert!(
        first
            .permission_scope
            .starts_with(&format!("job:{}:attempt:", first.id))
    );
    assert!(
        second
            .permission_scope
            .starts_with(&format!("job:{}:attempt:", second.id))
    );

    let (refresh_receipt, gc_receipt) = if first.id == refresh {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(refresh_receipt.kind, JobKind::McpRefresh);
    assert_eq!(refresh_receipt.target, refresh_target);
    assert_eq!(gc_receipt.kind, JobKind::CheckpointGc);
    assert_eq!(gc_receipt.target, gc_target);

    let began = std::time::Instant::now();
    assert!(runner.cancel(refresh).await.unwrap());
    assert!(began.elapsed() < Duration::from_secs(1));
    let rows = wait_for_terminal_rows(&runner, &[gc]).await;
    assert_eq!(
        rows.iter().find(|job| job.id == gc).unwrap().status,
        JobStatus::Succeeded
    );
    runner.shutdown().await.unwrap();
}

#[test]
fn snapshot_counts_are_derived_from_a_single_record_list() {
    let records = vec![
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::Compact,
            status: JobStatus::Running,
            progress: 0.4,
        },
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::MemoryExtract,
            status: JobStatus::Queued,
            progress: 0.0,
        },
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::CheckpointGc,
            status: JobStatus::Paused,
            progress: 0.2,
        },
        JobRecord {
            id: Ulid::generate(),
            kind: JobKind::McpRefresh,
            status: JobStatus::Running,
            progress: 0.8,
        },
    ];
    let snapshot = JobSnapshot::from_records(records.clone());
    assert_eq!(snapshot.jobs, records);
    assert_eq!(snapshot.running_count, 2);
    assert_eq!(snapshot.queued_count, 1);
    assert_eq!(snapshot.paused_count, 1);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(json.contains("runningCount"));
    assert!(json.contains("queuedCount"));
    assert!(json.contains("pausedCount"));
    assert!(!json.contains("target"));
    assert!(!json.contains("payload_json"));
    assert!(!json.contains("error"));
}

struct ExpectedKindHandler {
    kind: JobKind,
    receipts: mpsc::UnboundedSender<Receipt>,
}

#[async_trait]
impl JobHandler for ExpectedKindHandler {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        assert_eq!(execution.kind(), self.kind, "wrong route selected");
        RecordingHandler {
            receipts: self.receipts.clone(),
            cancel: true,
        }
        .run(execution)
        .await
    }
}

#[tokio::test]
async fn router_transparently_forwards_each_attempt_and_progress_channel() {
    let home = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let (receipts, mut received) = mpsc::unbounded_channel();
    let kinds = [
        JobKind::Compact,
        JobKind::MemoryExtract,
        JobKind::McpRefresh,
        JobKind::CheckpointGc,
    ];
    let mut builder = JobRouter::builder();
    for kind in kinds {
        builder = builder
            .route(
                kind,
                ExpectedKindHandler {
                    kind,
                    receipts: receipts.clone(),
                },
            )
            .unwrap();
    }
    let router = builder.build().unwrap();
    for kind in kinds {
        let target = Ulid::generate();
        let id = queue
            .enqueue(kind, target, time::OffsetDateTime::UNIX_EPOCH)
            .unwrap();
        let attempt = Arc::new(queue.claim().unwrap().unwrap());
        let cancel = CancelToken::new();
        let (commands, mut progress) = mpsc::unbounded_channel();
        let execution = JobExecution {
            attempt: attempt.clone(),
            cancel: cancel.clone(),
            commands,
        };
        let expected_scope = execution.permission_scope();
        let run = router.run(execution);
        tokio::pin!(run);
        let receipt = tokio::select! {
            result = &mut run => std::panic::resume_unwind(Box::new(format!(
                "handler returned before cancellation: {result:?}"
            ))),
            receipt = received.recv() => receipt.unwrap(),
        };
        assert_eq!(
            receipt,
            Receipt {
                id,
                kind,
                target,
                permission_scope: expected_scope,
                was_cancelled: false
            }
        );
        for expected in [0.2, 0.7] {
            let actor::Command::Progress(reported_attempt, value) = progress.recv().await.unwrap()
            else {
                std::panic::resume_unwind(Box::new("unexpected command"));
            };
            assert!(Arc::ptr_eq(&reported_attempt, &attempt));
            assert_eq!(value, expected);
        }
        cancel.cancel();
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(900), run)
                .await
                .unwrap(),
            JobRunOutcome::Cancelled
        );
        queue
            .finish(&attempt, crate::store::JobOutcome::Succeeded)
            .unwrap();
    }
}
