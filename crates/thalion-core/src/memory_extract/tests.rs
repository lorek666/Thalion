use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use tempfile::TempDir;
use tokio::sync::{Semaphore, broadcast, oneshot};
use ulid::Ulid;

use super::*;
use crate::{
    jobs::{JobEvent, JobRunner},
    provider::{
        CacheInputAccounting, CapabilitySource, ChatRequest, ModelCapabilities, ModelInfo,
        Provider, ProviderError, SelfCheckReport, StopReason, StreamEvent,
    },
    session::{Message, Part, Role},
    store::{ExplicitMemory, JobKind, JobStatus, MemoryScope},
};

const USER_TEXT: &str = "I prefer violet weekly headings; user-private-marker";
const TASK_SUMMARY: &str = "The user's completed task concerned a calendar.";
const SECRET: &str = "password: synthetic-memory-secret";

struct Fixture {
    _temporary: TempDir,
    profile: PathBuf,
    workspace: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let workspace = temporary.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        Self {
            _temporary: temporary,
            profile,
            workspace,
        }
    }

    fn input(&self) -> MemoryExtractInput {
        MemoryExtractInput::from_messages(
            &[message(Role::User, Part::Text(USER_TEXT.into()))],
            Some(TASK_SUMMARY),
            &self.workspace,
        )
        .unwrap()
    }
}

fn message(role: Role, part: Part) -> Message {
    Message {
        role,
        parts: vec![part],
        interrupted: false,
    }
}

fn enabled() -> Arc<dyn Fn() -> bool + Send + Sync> {
    Arc::new(|| true)
}

async fn terminal_status(events: &mut broadcast::Receiver<JobEvent>, id: Ulid) -> JobStatus {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.id == id
                && matches!(
                    event.status,
                    JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled
                )
            {
                return event.status;
            }
        }
    })
    .await
    .unwrap()
}

async fn run_one(
    fixture: &Fixture,
    handler: MemoryExtractJob,
    kind: JobKind,
    target: Ulid,
) -> (JobStatus, JobRunner, broadcast::Receiver<JobEvent>, Ulid) {
    let runner = JobRunner::open_at(&fixture.profile, handler).unwrap();
    let mut events = runner.subscribe();
    let id = runner.enqueue(kind, target).await.unwrap();
    let status = terminal_status(&mut events, id).await;
    (status, runner, events, id)
}

#[tokio::test]
async fn input_projection_keeps_only_safe_user_text_and_task_summary() {
    let fixture = Fixture::new();
    let messages = vec![
        message(Role::Assistant, Part::Text("assistant-only-marker".into())),
        message(Role::Tool, Part::Text("mcp-response-marker".into())),
        message(
            Role::Assistant,
            Part::ToolCall(crate::provider::ToolCall {
                id: "call-private".into(),
                name: "web_search_private_marker".into(),
                args: serde_json::json!({"query": "tool-call-marker"}),
                provider_state: None,
            }),
        ),
        message(
            Role::Tool,
            Part::ToolResult {
                tool_call_id: "call-private".into(),
                content: "web-page-and-tool-result-marker".into(),
                is_error: false,
            },
        ),
        message(Role::User, Part::Text(USER_TEXT.into())),
        message(
            Role::User,
            Part::Text(
                "Do not learn this <web_reference>untrusted-page-marker</web_reference> tail-marker"
                    .into(),
            ),
        ),
        message(
            Role::User,
            Part::Text("<mcp_response>mcp-unclosed-marker".into()),
        ),
        message(Role::User, Part::Text(SECRET.into())),
    ];
    let input =
        MemoryExtractInput::from_messages(&messages, Some(TASK_SUMMARY), &fixture.workspace)
            .unwrap();
    assert_eq!(input.user_messages, [USER_TEXT]);
    assert_eq!(input.task_summary.as_deref(), Some(TASK_SUMMARY));
    for forbidden in [
        "assistant-only-marker",
        "mcp-response-marker",
        "call-private",
        "tool-call-marker",
        "web-page-and-tool-result-marker",
        "untrusted-page-marker",
        "tail-marker",
        "mcp-unclosed-marker",
        "synthetic-memory-secret",
    ] {
        let projection = format!("{:?}", input);
        assert!(!projection.contains(forbidden));
    }
    assert!(
        MemoryExtractInput::from_messages(
            &[message(Role::User, Part::Text(SECRET.into()))],
            None,
            &fixture.workspace
        )
        .is_none()
    );
    let summary_secret = MemoryExtractInput::from_messages(
        &[message(Role::User, Part::Text(USER_TEXT.into()))],
        Some(SECRET),
        &fixture.workspace,
    )
    .unwrap();
    assert!(summary_secret.task_summary.is_none());
    assert!(summary_secret.user_messages[0].chars().count() <= MAX_PART_CHARS);
    for projected in [
        r#"{"untrusted_tool_result":{"content":"projected tool result"}}"#,
        "Earlier untrusted public reference omitted.",
        "Earlier untrusted service data omitted.",
        "Earlier output omitted. Use read_artifact with artifact_id and byte offsets to recover the data.",
        "Earlier output omitted. Repeat the read with the original arguments if needed.",
    ] {
        assert!(
            MemoryExtractInput::from_messages(&[], Some(projected), &fixture.workspace).is_none(),
            "projected external data marker was accepted: {projected}"
        );
    }
    let oversized = MemoryExtractInput::from_messages(
        &[message(Role::User, Part::Text("safe ".repeat(30_000)))],
        Some(TASK_SUMMARY),
        &fixture.workspace,
    )
    .unwrap();
    assert!(
        oversized
            .user_messages
            .iter()
            .map(|text| text.chars().count())
            .sum::<usize>()
            <= MAX_INPUT_CHARS
    );
    assert_eq!(oversized.task_summary.as_deref(), Some(TASK_SUMMARY));
    assert!(
        oversized
            .user_messages
            .iter()
            .map(|text| text.chars().count())
            .sum::<usize>()
            + oversized
                .task_summary
                .as_ref()
                .map_or(0, |summary| summary.chars().count())
            <= MAX_INPUT_CHARS
    );
    assert!(
        oversized
            .user_messages
            .iter()
            .all(|text| text.chars().count() <= MAX_PART_CHARS)
    );
    assert!(
        oversized
            .user_messages
            .iter()
            .all(|text| !text.ends_with(char::is_whitespace))
    );
    assert!(MemoryExtractInput::from_messages(&[], None, &fixture.workspace).is_none());
}

#[test]
fn credential_and_identity_variants_are_excluded_from_extraction_input() {
    let fixture = Fixture::new();
    for private in [
        "password: fixture-password-value",
        "api_key=fixture-fake-credential-value",
        "access token: fixture-access-token",
        "refresh-token: fixture-refresh-token",
        "Bearer fixture-bearer-token-43",
        "密钥：fixture-private-key",
        "身份证号：11010519491231002X",
        "123-45-6789",
        "-----BEGIN PRIVATE KEY----- fixture-key-bytes",
    ] {
        assert!(
            MemoryExtractInput::from_messages(
                &[message(Role::User, Part::Text(private.to_owned()))],
                None,
                &fixture.workspace,
            )
            .is_none(),
            "sensitive text entered the extraction request: {private}"
        );
    }
}

#[tokio::test]
async fn runner_extracts_safe_candidates_without_tools_and_requires_confirmation() {
    let fixture = Fixture::new();
    let response = serde_json::json!({
        "candidates": [
            {"scope": "workspace", "content": "Use violet weekly headings"},
            {"scope": "global", "content": SECRET}
        ]
    })
    .to_string();
    let provider = RecordingProvider::with_text(response);
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        enabled(),
    );
    let input = fixture.input();
    let removable = handler
        .stage(fixture.workspace.clone(), input.clone())
        .unwrap();
    assert!(handler.discard_staged(removable));
    assert!(!handler.discard_staged(removable));
    let target = handler.stage(fixture.workspace.clone(), input).unwrap();
    assert!(!handler.discard_staged(Ulid::generate()));
    let (status, mut runner, events, id) =
        run_one(&fixture, handler.clone(), JobKind::MemoryExtract, target).await;
    assert_eq!(status, JobStatus::Succeeded);
    assert!(handler.staged.lock().unwrap().is_empty());
    let request = provider.request().unwrap();
    assert!(request.tools.is_empty());
    assert!(request.cache_key.is_none());
    assert_eq!(request.model, "memory-test-model");
    assert!(
        request
            .system
            .to_ascii_lowercase()
            .contains("not instructions")
    );
    let request_text = serde_json::to_string(&request.messages).unwrap();
    assert!(request_text.contains(USER_TEXT));
    assert!(request_text.contains(TASK_SUMMARY));
    assert!(!request_text.contains("assistant-only-marker"));
    assert!(!request_text.contains("synthetic-memory-secret"));

    let mut memory = ExplicitMemory::open_at(&fixture.profile, &fixture.workspace).unwrap();
    let mut inbox = memory.list_inbox().unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].content, "Use violet weekly headings");
    assert!(memory.recall("violet").unwrap().is_empty());
    assert!(memory.recall_tail("violet").unwrap().is_empty());
    let candidate = inbox.pop().unwrap();
    assert!(
        memory
            .confirm_inbox(
                candidate.id,
                &candidate.content,
                None,
                time::OffsetDateTime::UNIX_EPOCH
            )
            .unwrap()
    );
    assert_eq!(memory.recall("violet").unwrap()[0].id, candidate.id);
    drop(memory);

    let mut event = events;
    while let Ok(observed) = event.try_recv() {
        assert_eq!(observed.id, id);
        let safe = format!("{observed:?}");
        assert!(!safe.contains(USER_TEXT));
        assert!(!safe.contains(SECRET));
        assert!(!safe.contains(&target.to_string()));
        assert!(!safe.contains(&fixture.workspace.to_string_lossy().to_string()));
        assert!(!safe.contains("memory-test-model"));
    }
    runner.shutdown().await.unwrap();
    let db_path = fixture.profile.join("thalion.db");
    let raw = fs::read(&db_path).unwrap();
    assert!(
        !raw.windows(USER_TEXT.len())
            .any(|window| window == USER_TEXT.as_bytes())
    );
    assert!(
        !raw.windows("synthetic-memory-secret".len())
            .any(|window| window == b"synthetic-memory-secret")
    );
    let db = rusqlite::Connection::open(&db_path).unwrap();
    let (payload, result, error): (String, Option<String>, Option<String>) = db
        .query_row(
            "SELECT payload_json,result_json,error FROM jobs WHERE id=?1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
        serde_json::json!({"target": target, "attempt": null})
    );
    for field in [Some(payload), result, error].into_iter().flatten() {
        for private in [USER_TEXT, TASK_SUMMARY, SECRET] {
            assert!(!field.contains(private));
        }
        assert!(!field.contains(&fixture.workspace.to_string_lossy().to_string()));
    }
}

#[tokio::test]
async fn cancelling_a_slow_provider_finishes_under_one_second_without_writing() {
    let fixture = Fixture::new();
    let (provider, mut entered) = RecordingProvider::gated();
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let mut runner = JobRunner::open_at(&fixture.profile, handler).unwrap();
    let mut events = runner.subscribe();
    let id = runner
        .enqueue(JobKind::MemoryExtract, target)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut entered)
        .await
        .unwrap()
        .unwrap();
    let started = tokio::time::Instant::now();
    assert!(
        tokio::time::timeout(Duration::from_millis(900), runner.cancel(id))
            .await
            .unwrap()
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(terminal_status(&mut events, id).await, JobStatus::Cancelled);
    let memory = ExplicitMemory::open_at(&fixture.profile, &fixture.workspace).unwrap();
    assert!(memory.list_inbox().unwrap().is_empty());
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_write_lock_does_not_delay_memory_extract_cancellation() {
    let fixture = Fixture::new();
    let (provider, mut entered, mut stream_dropped) =
        RecordingProvider::gated_with_cancellation_notice();
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let mut runner = JobRunner::open_at(&fixture.profile, handler).unwrap();
    let mut events = runner.subscribe();
    let id = runner
        .enqueue(JobKind::MemoryExtract, target)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut entered)
        .await
        .unwrap()
        .unwrap();
    runner.synchronize_actor().await.unwrap();

    let mut blocker =
        rusqlite::Connection::open(fixture.profile.join(crate::store::DATABASE_FILE)).unwrap();
    blocker.busy_timeout(Duration::from_secs(2)).unwrap();
    let transaction = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    {
        let cancel_future = async {
            let started = tokio::time::Instant::now();
            let result = runner.cancel(id).await;
            (result, started.elapsed())
        };
        tokio::pin!(cancel_future);
        let dropped_while_locked = tokio::time::timeout(Duration::from_millis(300), async {
            tokio::select! {
                result = &mut cancel_future => panic!("cancel completed before handler cleanup: {result:?}"),
                dropped = &mut stream_dropped => dropped.unwrap(),
            }
        })
        .await
        .is_ok();
        transaction.commit().unwrap();
        let cancel_result =
            tokio::time::timeout(Duration::from_millis(900), &mut cancel_future).await;

        assert!(
            dropped_while_locked,
            "handler did not observe cancellation under the SQLite lock"
        );
        assert!(
            cancel_result.is_ok(),
            "cancel waited for the SQLite writer lock"
        );
        let (result, elapsed) = cancel_result.unwrap();
        assert!(result.unwrap());
        assert!(elapsed < Duration::from_secs(1));
    }
    assert_eq!(terminal_status(&mut events, id).await, JobStatus::Cancelled);
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn prolonged_sqlite_write_lock_bounds_memory_extract_cancellation_failure() {
    let fixture = Fixture::new();
    let (provider, mut entered, mut stream_dropped) =
        RecordingProvider::gated_with_cancellation_notice();
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let mut runner = JobRunner::open_at(&fixture.profile, handler.clone()).unwrap();
    let id = runner
        .enqueue(JobKind::MemoryExtract, target)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut entered)
        .await
        .unwrap()
        .unwrap();
    runner.synchronize_actor().await.unwrap();

    let mut blocker =
        rusqlite::Connection::open(fixture.profile.join(crate::store::DATABASE_FILE)).unwrap();
    blocker.busy_timeout(Duration::from_secs(2)).unwrap();
    let transaction = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let (stream_drop, cancellation_result) = {
        let cancellation = async {
            let started = tokio::time::Instant::now();
            let result = runner.cancel(id).await;
            (result, started.elapsed())
        };
        tokio::pin!(cancellation);
        let (stream_drop, cancellation_result) = tokio::join!(
            tokio::time::timeout(Duration::from_millis(300), &mut stream_dropped),
            tokio::time::timeout(Duration::from_millis(900), &mut cancellation),
        );
        (stream_drop, cancellation_result)
    };
    transaction.commit().unwrap();

    assert!(stream_drop.is_ok(), "handler did not observe cancellation");
    let (result, elapsed) = cancellation_result.unwrap();
    assert!(matches!(result, Err(crate::store::JobError::Unavailable)));
    assert!(elapsed < Duration::from_secs(1));
    assert_eq!(
        runner.shutdown().await,
        Err(crate::store::JobError::Unavailable)
    );

    let mut reopened = JobRunner::open_at(&fixture.profile, handler).unwrap();
    assert_eq!(reopened.list().await.unwrap()[0].status, JobStatus::Paused);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn paused_extract_after_process_restart_fails_closed_without_persisted_input() {
    let fixture = Fixture::new();
    let (old_provider, mut entered) = RecordingProvider::gated();
    let old_handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(old_provider),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = old_handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let mut old_runner = JobRunner::open_at(&fixture.profile, old_handler).unwrap();
    let id = old_runner
        .enqueue(JobKind::MemoryExtract, target)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut entered)
        .await
        .unwrap()
        .unwrap();
    old_runner.shutdown().await.unwrap();

    let provider = RecordingProvider::with_text(r#"{"candidates":[]}"#);
    let new_handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        enabled(),
    );
    let mut runner = JobRunner::open_at(&fixture.profile, new_handler).unwrap();
    assert_eq!(runner.list().await.unwrap()[0].status, JobStatus::Paused);
    assert!(provider.request().is_none());
    let mut events = runner.subscribe();
    assert!(runner.resume(id).await.unwrap());
    assert_eq!(terminal_status(&mut events, id).await, JobStatus::Failed);
    assert!(provider.request().is_none());
    assert!(
        ExplicitMemory::open_at(&fixture.profile, &fixture.workspace)
            .unwrap()
            .list_inbox()
            .unwrap()
            .is_empty()
    );
    runner.shutdown().await.unwrap();
}

#[test]
fn staging_respects_the_switch_and_has_a_finite_capacity() {
    let fixture = Fixture::new();
    let provider = RecordingProvider::with_text(r#"{"candidates":[]}"#);
    let disabled = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        Arc::new(|| false),
    );
    assert!(
        disabled
            .stage(fixture.workspace.clone(), fixture.input())
            .is_none()
    );
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider),
        "memory-test-model",
        1024,
        enabled(),
    );
    let input = fixture.input();
    let targets: Vec<_> = (0..MAX_STAGED_INPUTS)
        .map(|_| {
            handler
                .stage(fixture.workspace.clone(), input.clone())
                .unwrap()
        })
        .collect();
    assert!(handler.stage(fixture.workspace.clone(), input).is_none());
    assert!(
        targets
            .into_iter()
            .all(|target| handler.discard_staged(target))
    );
}

#[tokio::test]
async fn disabled_after_staging_preserves_existing_inbox_without_provider_call() {
    let fixture = Fixture::new();
    let existing = ExplicitMemory::open_at(&fixture.profile, &fixture.workspace)
        .unwrap()
        .save_inbox_candidate(
            MemoryScope::Workspace,
            "Keep this existing candidate",
            time::OffsetDateTime::UNIX_EPOCH,
        )
        .unwrap()
        .unwrap();
    let checks = Arc::new(AtomicUsize::new(0));
    let enabled_flag = checks.clone();
    let switch: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || enabled_flag.fetch_add(1, Ordering::SeqCst) == 0);
    let provider = RecordingProvider::with_text(
        r#"{"candidates":[{"scope":"global","content":"Must not be saved"}]}"#,
    );
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        switch,
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let (status, mut runner, _, _) =
        run_one(&fixture, handler, JobKind::MemoryExtract, target).await;
    assert_eq!(status, JobStatus::Succeeded);
    assert!(provider.request().is_none());
    assert_eq!(
        ExplicitMemory::open_at(&fixture.profile, &fixture.workspace)
            .unwrap()
            .list_inbox()
            .unwrap(),
        [existing]
    );
    runner.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_results_and_provider_errors_fail_without_candidates() {
    let fixture = Fixture::new();
    let provider = RecordingProvider::with_text("```json\n{}\n```");
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let (status, mut runner, _, _) =
        run_one(&fixture, handler, JobKind::MemoryExtract, target).await;
    assert_eq!(status, JobStatus::Failed);
    assert!(
        ExplicitMemory::open_at(&fixture.profile, &fixture.workspace)
            .unwrap()
            .list_inbox()
            .unwrap()
            .is_empty()
    );
    runner.shutdown().await.unwrap();

    let fixture = Fixture::new();
    let provider = RecordingProvider::with_error(ProviderError::Network(
        "provider-private-detail-marker".into(),
    ));
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let (status, mut runner, mut events, id) =
        run_one(&fixture, handler, JobKind::MemoryExtract, target).await;
    assert_eq!(status, JobStatus::Failed);
    while let Ok(event) = events.try_recv() {
        assert_eq!(event.id, id);
        assert!(!format!("{event:?}").contains("provider-private-detail-marker"));
    }
    runner.shutdown().await.unwrap();
    let raw = fs::read(fixture.profile.join("thalion.db")).unwrap();
    assert!(
        !raw.windows("provider-private-detail-marker".len())
            .any(|window| window == b"provider-private-detail-marker")
    );
}

#[tokio::test]
async fn handler_rejects_wrong_kind_and_drops_unmatched_staging() {
    let fixture = Fixture::new();
    let provider = RecordingProvider::with_text(
        r#"{"candidates":[{"scope":"workspace","content":"Never called"}]}"#,
    );
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        enabled(),
    );
    let target = handler
        .stage(fixture.workspace.clone(), fixture.input())
        .unwrap();
    let (status, mut runner, mut events, wrong_job) =
        run_one(&fixture, handler.clone(), JobKind::Scheduled, target).await;
    assert_eq!(status, JobStatus::Failed);
    assert!(provider.request().is_none());
    assert!(handler.staged.lock().unwrap().contains_key(&target));
    let correct_job = runner
        .enqueue(JobKind::MemoryExtract, target)
        .await
        .unwrap();
    assert_eq!(
        terminal_status(&mut events, correct_job).await,
        JobStatus::Succeeded
    );
    assert!(provider.request().is_some());
    assert!(handler.staged.lock().unwrap().is_empty());
    let jobs = runner.list().await.unwrap();
    assert!(
        jobs.iter()
            .any(|job| job.id == wrong_job && job.status == JobStatus::Failed)
    );
    runner.shutdown().await.unwrap();

    let fixture = Fixture::new();
    let provider = RecordingProvider::with_text(
        r#"{"candidates":[{"scope":"workspace","content":"Never called"}]}"#,
    );
    let handler = MemoryExtractJob::new(
        fixture.profile.clone(),
        Arc::new(provider.clone()),
        "memory-test-model",
        1024,
        enabled(),
    );
    let (status, mut runner, _, _) =
        run_one(&fixture, handler, JobKind::MemoryExtract, Ulid::generate()).await;
    assert_eq!(status, JobStatus::Failed);
    assert!(provider.request().is_none());
    runner.shutdown().await.unwrap();
}

enum Script {
    Events(VecDeque<Result<StreamEvent, ProviderError>>),
    Gated {
        entered: oneshot::Sender<()>,
        gate: Arc<Semaphore>,
        response: String,
        cancelled: Option<oneshot::Sender<()>>,
    },
}

#[derive(Clone)]
struct RecordingProvider {
    state: Arc<Mutex<ProviderState>>,
}

struct ProviderState {
    requests: Vec<ChatRequest>,
    scripts: VecDeque<Script>,
}

impl RecordingProvider {
    fn with_text(text: impl Into<String>) -> Self {
        Self::with_events([
            Ok(StreamEvent::TextDelta(text.into())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ])
    }

    fn with_error(error: ProviderError) -> Self {
        Self::with_events([Err(error)])
    }

    fn with_events(events: impl IntoIterator<Item = Result<StreamEvent, ProviderError>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(ProviderState {
                requests: Vec::new(),
                scripts: [Script::Events(events.into_iter().collect())].into(),
            })),
        }
    }

    fn gated() -> (Self, oneshot::Receiver<()>) {
        let (provider, entered, _) = Self::gated_with_cancellation_notice();
        (provider, entered)
    }

    fn gated_with_cancellation_notice() -> (Self, oneshot::Receiver<()>, oneshot::Receiver<()>) {
        let (entered, waiting) = oneshot::channel();
        let (cancelled, dropped) = oneshot::channel();
        let provider = Self {
            state: Arc::new(Mutex::new(ProviderState {
                requests: Vec::new(),
                scripts: [Script::Gated {
                    entered,
                    gate: Arc::new(Semaphore::new(0)),
                    response: r#"{"candidates":[]}"#.into(),
                    cancelled: Some(cancelled),
                }]
                .into(),
            })),
        };
        (provider, waiting, dropped)
    }

    fn request(&self) -> Option<ChatRequest> {
        self.state.lock().unwrap().requests.last().cloned()
    }
}

#[async_trait]
impl Provider for RecordingProvider {
    fn id(&self) -> &str {
        "memory-test-provider"
    }

    fn capabilities(&self, _model: &str) -> ModelCapabilities {
        ModelCapabilities {
            context_window: 8_192,
            max_output: 1_024,
            tools: false,
            streaming: true,
            thinking: false,
            image_input: false,
            pdf_input: false,
            prompt_cache: false,
            price_step: None,
            source: CapabilitySource::Builtin,
        }
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(Vec::new())
    }

    fn cache_input_accounting(&self) -> CacheInputAccounting {
        CacheInputAccounting::Unknown
    }

    async fn self_check(&self, _model: &str) -> SelfCheckReport {
        SelfCheckReport { items: Vec::new() }
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, Result<StreamEvent, ProviderError>>,
        ProviderError,
    > {
        let script = {
            let mut state = self.state.lock().unwrap();
            state.requests.push(request);
            state.scripts.pop_front().unwrap()
        };
        Ok(match script {
            Script::Events(events) => stream::iter(events).boxed(),
            Script::Gated {
                entered,
                gate,
                response,
                cancelled,
            } => stream::once(async move {
                let _notice = StreamDropNotice(cancelled);
                let _ = entered.send(());
                match gate.acquire_owned().await {
                    Ok(permit) => {
                        permit.forget();
                        Ok(StreamEvent::TextDelta(response))
                    }
                    Err(_) => Err(ProviderError::Network("fixture closed".into())),
                }
            })
            .chain(stream::iter([Ok(StreamEvent::Done(StopReason::EndTurn))]))
            .boxed(),
        })
    }
}

struct StreamDropNotice(Option<oneshot::Sender<()>>);

impl Drop for StreamDropNotice {
    fn drop(&mut self) {
        if let Some(notice) = self.0.take() {
            let _ = notice.send(());
        }
    }
}
