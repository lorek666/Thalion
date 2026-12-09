use super::*;
use thalion_core::agent::ApprovalRequest;
use thalion_core::context::budget::TokenEstimator;
use thalion_core::permission::UserAnswer;
use thalion_core::provider::{StopReason, StreamEvent, ToolCall, Usage};
use thalion_core::session::TaskOutcome;
use thalion_core::store::{Store, UsageFilter};
use thalion_providers::mock::{MockProvider, Reply};

struct Refuse;
#[async_trait::async_trait]
impl Approver for Refuse {
    async fn approve(&self, _: &ApprovalRequest) -> UserAnswer {
        UserAnswer::Refused
    }
}

#[tokio::test]
async fn t12_real_task_entry_keeps_multiple_usage_chunks_and_never_persists_bodies() {
    const BODY: &str = "synthetic-t12-entire-body-should-not-persist";
    const KEY_LABEL: &str = "sk-FAKEleak0123456789abcdef";
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("runtime");
    let ws = temp.path().join("workspace");
    std::fs::create_dir(&ws).unwrap();
    let workspace = crate::cli::canonicalize_path(&ws).unwrap();
    let checkpoint = open_checkpoints(&workspace, &home).unwrap();
    let telemetry_store = AsyncStore::open_at(home.clone()).await.unwrap();
    let ctx = create_context(
        &workspace,
        "task-observed".into(),
        "session-observed".into(),
        checkpoint,
    )
    .unwrap();
    let registry = create_registry(&home).unwrap();
    let perm = DefaultPermissionService::new();
    let mut history = SessionHistory::default();

    let provider = MockProvider::new([
        Reply::Stream(vec![
            Ok(StreamEvent::Usage(Usage {
                input: Some(101),
                ..Usage::default()
            })),
            Ok(StreamEvent::Usage(Usage {
                cached_input: Some(0),
                output: Some(2),
                total: Some(103),
                ..Usage::default()
            })),
            Ok(StreamEvent::ToolCall(ToolCall {
                id: "unapproved-input".into(),
                name: "read_file".into(),
                args: serde_json::json!({"path":".env"}),
                provider_state: None,
            })),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]),
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta(BODY.into())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]),
    ]);
    let (outcome, saved) = run_task(
        TaskRun {
            provider: &provider,
            telemetry_store: &telemetry_store,
            registry: &registry,
            permissions: &perm,
            approver: &Refuse,
            history: &mut history,
            ctx: &ctx,
            model: KEY_LABEL,
            user_message: BODY.into(),
            max_steps: 3,
            include_eval_args: false,
            locale: "en",
        },
        |_| {},
    )
    .await;
    assert_eq!(outcome.outcome, TaskOutcome::Completed);
    saved.unwrap();

    let db = Store::open_at(&home).unwrap();
    let rows = db
        .usage_records(UsageFilter {
            session_id: Some(&ctx.session_id),
            task_id: Some(&ctx.task_id),
            model: None,
        })
        .unwrap();
    let first = rows.iter().find(|row| row.turn == Some(1)).unwrap();
    let second = rows.iter().find(|row| row.turn == Some(2)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        first.actual,
        Usage {
            input: Some(101),
            cached_input: Some(0),
            output: Some(2),
            total: Some(103),
            ..Usage::default()
        }
    );
    assert_eq!(second.actual, Usage::default());
    assert_eq!(first.model, "[REDACTED]");
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let estimate = TokenEstimator::new().estimate(&requests[0]);
    assert_eq!(first.estimated_input, Some(estimate.input()));
    assert_ne!(first.estimated_input, Some(estimate.total));
    let model = db
        .trace_spans(&ctx.session_id, Some(&ctx.task_id))
        .unwrap()
        .into_iter()
        .find(|span| span.id == first.id)
        .unwrap();
    assert_eq!(model.tokens, Some(103));
    assert_eq!(model.cache_hit, Some(false));
    let stored = db.events_jsonl(&ctx.session_id).unwrap();
    assert!(!stored.contains(BODY));
    for name in ["thalion.db", "thalion.db-wal", "thalion.db-shm"] {
        let p = home.join(name);
        if p.exists() {
            let bytes = std::fs::read(p).unwrap();
            for marker in [BODY, KEY_LABEL] {
                assert!(!bytes.windows(marker.len()).any(|b| b == marker.as_bytes()));
            }
        }
    }
}

struct ApproveFixture;
#[async_trait::async_trait]
impl Approver for ApproveFixture {
    async fn approve(&self, _: &ApprovalRequest) -> UserAnswer {
        UserAnswer::Approved
    }
}

#[tokio::test]
async fn t12_a_telemetry_failure_never_replays_a_completed_tool_effect() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("runtime");
    let ws = temp.path().join("workspace");
    std::fs::create_dir(&ws).unwrap();
    let workspace = crate::cli::canonicalize_path(&ws).unwrap();
    let checkpoint = open_checkpoints(&workspace, &home).unwrap();
    let ctx = create_context(
        &workspace,
        "safe-operation".into(),
        "different-workspace".into(),
        checkpoint.clone(),
    )
    .unwrap();
    let db = Store::open_at(&home).unwrap();
    let prev = thalion_core::store::SessionRecord {
        id: ctx.session_id.clone(),
        title: Some("existing".into()),
        workspace: "another-workspace".into(),
        provider: None,
        model: None,
        created_at: "2026-12-08T00:00:00Z".into(),
        updated_at: "2026-12-08T00:00:00Z".into(),
    };
    db.upsert_session(&prev).unwrap();
    let telemetry_store = AsyncStore::open_at(home.clone()).await.unwrap();
    let registry = create_registry(&home).unwrap();
    let permission = DefaultPermissionService::new();
    let mut history = SessionHistory::default();
    let provider = MockProvider::new([
        Reply::Stream(vec![
            Ok(StreamEvent::ToolCall(ToolCall {
                id: "safe-write-once".into(),
                name: "write_file".into(),
                args: serde_json::json!({"path":"proof.txt","content":"fixture write once"}),
                provider_state: None,
            })),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]),
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("mock completed the write".into())),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]),
    ]);
    let (outcome, saved) = run_task(
        TaskRun {
            provider: &provider,
            telemetry_store: &telemetry_store,
            registry: &registry,
            permissions: &permission,
            approver: &ApproveFixture,
            history: &mut history,
            ctx: &ctx,
            model: "mock",
            user_message: "synthetic write".into(),
            max_steps: 4,
            include_eval_args: false,
            locale: "en",
        },
        |_| {},
    )
    .await;

    assert_eq!(outcome.outcome, TaskOutcome::Completed);
    assert!(matches!(saved, Err(StoreError::InvalidTelemetryBatch)));
    assert_eq!(provider.requests().len(), 2);
    assert_eq!(
        std::fs::read_to_string(workspace.join("proof.txt")).unwrap(),
        "fixture write once"
    );
    assert_eq!(db.task_checkpoints(&ctx.task_id).unwrap().len(), 1);
    assert!(db.events(&ctx.session_id).unwrap().is_empty());
    assert_eq!(db.session(&ctx.session_id).unwrap().unwrap(), prev);
}

#[test]
fn t15_normal_cli_registry_advertises_the_bounded_public_read_tool() {
    let home = tempfile::tempdir().unwrap();
    let registry = create_registry(home.path()).unwrap();
    let definitions = registry.schemas("fixture-session");
    let item = definitions
        .iter()
        .find(|tool| tool.name == "http_request")
        .expect("the ordinary CLI registry should offer the authorized public read");
    let properties = item.schema["properties"].as_object().unwrap();
    assert!(properties.contains_key("url"));
    assert!(properties.contains_key("max_bytes"));
    assert!(properties.contains_key("timeout_s"));
    assert_eq!(properties.len(), 3);
    assert_eq!(item.schema["additionalProperties"], false);
    let schema_tokens = TokenEstimator::new().count_json(&item.schema);
    assert!((1..=256).contains(&schema_tokens));
    use std::io::Write as _;
    writeln!(
        std::io::stdout().lock(),
        "t15 schema tokens: {schema_tokens}"
    )
    .unwrap();
}

#[test]
fn t16_normal_cli_registers_a_distinct_bounded_web_read_schema() {
    let home = tempfile::tempdir().unwrap();
    let registry = create_registry(home.path()).unwrap();
    let definitions = registry.schemas("fixture-session");
    assert!(definitions.iter().any(|tool| tool.name == "http_request"));
    let item = definitions
        .iter()
        .find(|tool| tool.name == "web_read")
        .expect("the ordinary CLI should offer the separately scoped HTML reader");
    let properties = item.schema["properties"].as_object().unwrap();
    assert_eq!(properties.len(), 3);
    assert_eq!(item.schema["required"], serde_json::json!(["url"]));
    assert_eq!(item.schema["additionalProperties"], false);
    assert_eq!(properties["timeout_s"]["maximum"], 30);
    assert_eq!(properties["max_bytes"]["maximum"], 32 * 1024);
    let tokens = TokenEstimator::new().count_json(&item.schema);
    assert!((1..=256).contains(&tokens));
}
