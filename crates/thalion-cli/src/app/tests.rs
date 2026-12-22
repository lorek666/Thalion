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
    let checkpoint = open_checkpoints_with_locale(&workspace, &home, "en").unwrap();
    let telemetry_store = AsyncStore::open_at(home.clone()).await.unwrap();
    let ctx = create_context_with_locale(
        &workspace,
        "task-observed".into(),
        "session-observed".into(),
        checkpoint,
        "en",
    )
    .unwrap();
    let registry = create_registry(&home, "en").unwrap();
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
            dynamic_reference: String::new(),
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
    let checkpoint = open_checkpoints_with_locale(&workspace, &home, "en").unwrap();
    let ctx = create_context_with_locale(
        &workspace,
        "safe-operation".into(),
        "different-workspace".into(),
        checkpoint.clone(),
        "en",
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
    let registry = create_registry(&home, "en").unwrap();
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
            dynamic_reference: String::new(),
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
    let registry = create_registry(home.path(), "en").unwrap();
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
    let registry = create_registry(home.path(), "en").unwrap();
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

#[tokio::test]
async fn t14_full_real_catalog_and_minimal_chinese_request_are_below_d3_and_8k() {
    use thalion_core::context::tool_output::ArtifactStore;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("runtime");
    let ws = temp.path().join("workspace");
    std::fs::create_dir(&ws).unwrap();
    let workspace = crate::cli::canonicalize_path(&ws).unwrap();
    let checkpoint = open_checkpoints_with_locale(&workspace, &home, "zh-CN").unwrap();
    let telemetry_store = AsyncStore::open_at(home.clone()).await.unwrap();
    let ctx = create_context_with_locale(
        &workspace,
        "hello".into(),
        "small-fixture-session".into(),
        checkpoint,
        "zh-CN",
    )
    .unwrap();
    ArtifactStore::at(&home)
        .store(
            &ctx.session_id,
            "fixture-artifact",
            "ordinary fixture content",
            &workspace,
        )
        .unwrap();
    let normal = create_registry(&home, "zh-CN").unwrap();
    let isolated_eval = create_eval_registry_with_locale(&home, "zh-CN").unwrap();
    assert!(
        isolated_eval
            .schemas(&ctx.session_id)
            .iter()
            .all(|tool| !matches!(tool.name.as_str(), "http_request" | "web_read"))
    );
    let provider = MockProvider::new([Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("你好".into())),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ])]);
    let permissions = DefaultPermissionService::new();
    let mut history = SessionHistory::default();
    let (result, saved) = run_task(
        TaskRun {
            provider: &provider,
            registry: &normal,
            telemetry_store: &telemetry_store,
            permissions: &permissions,
            approver: &Refuse,
            history: &mut history,
            ctx: &ctx,
            model: "mock",
            user_message: "你好".into(),
            dynamic_reference: String::new(),
            max_steps: 1,
            include_eval_args: false,
            locale: "zh-CN",
        },
        |_| {},
    )
    .await;
    assert_eq!(result.outcome, TaskOutcome::Completed);
    saved.unwrap();
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    assert_eq!(
        history.messages()[0].parts,
        [thalion_core::session::Part::Text("你好".into())]
    );
    assert_eq!(sent.messages, history.messages()[..1]);
    assert_eq!(
        serde_json::to_value(sent).unwrap()["dynamic_environment"],
        "Reply in the user's UI language: zh-CN"
    );
    for name in ["read_artifact", "run_command", "http_request", "web_read"] {
        assert!(sent.tools.iter().any(|tool| tool.name == name));
    }
    assert!(
        sent.tools
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
    );
    let estimate = TokenEstimator::new();
    let schema: u64 = sent
        .tools
        .iter()
        .map(|tool| estimate.tool_schema_tokens(tool))
        .sum();
    let input = estimate.estimate(sent).input();
    assert!(
        schema <= 4_000,
        "D3 requires a decision before a larger catalog"
    );
    assert!(
        input <= 8_000,
        "minimal user greeting must remain below the documented input cap"
    );
    if std::env::var_os("THALION_TEST_CAPTURE_T14").is_some() {
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        writeln!(
            out,
            "T14_GREETING_REQUEST={}",
            serde_json::to_string(&requests).unwrap()
        )
        .unwrap();
        writeln!(out, "T14_GREETING_INPUT={input};SCHEMA={schema}").unwrap();
    }
}

struct FakeConnectionProbe {
    list_error: Option<ProviderError>,
    observations: std::sync::Mutex<Vec<(String, bool)>>,
    report: SelfCheckReport,
    persisted: bool,
}

#[async_trait::async_trait]
impl ConnectionProbe for FakeConnectionProbe {
    async fn list(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        if let Some(error) = &self.list_error {
            return Err(error.clone());
        }
        Ok(vec![ModelInfo {
            id: "fixture-opaque-model-label".into(),
            context_window: Some(8_000),
        }])
    }
    async fn check(
        &self,
        model: &str,
        retest: bool,
    ) -> Result<(SelfCheckReport, bool), StoreError> {
        self.observations
            .lock()
            .unwrap()
            .push((model.into(), retest));
        Ok((self.report.clone(), self.persisted))
    }
}

#[tokio::test]
async fn t18_connection_results_are_actionable_without_provider_text_or_real_credentials()
-> anyhow::Result<()> {
    let probe = FakeConnectionProbe {
        list_error: None,
        observations: Default::default(),
        report: SelfCheckReport {
            items: [
                SelfCheckKind::Tools,
                SelfCheckKind::Streaming,
                SelfCheckKind::LongContext,
                SelfCheckKind::PromptCache,
            ]
            .into_iter()
            .map(|kind| thalion_core::provider::SelfCheckItem {
                kind,
                passed: true,
                detail_key: "fixture-private-detail".into(),
            })
            .collect(),
        },
        persisted: true,
    };
    let result = connection_test(&probe, None, true, "en").await?;
    for (locale, expected) in [
        (
            "en",
            [
                "Connection test succeeded",
                "Tool calls: supported",
                "Streaming: supported",
                "Long context: supported",
                "Prompt cache: supported",
                "Available models: 1",
                "All four checks were detected",
            ]
            .as_slice(),
        ),
        (
            "zh-CN",
            [
                "连接测试成功",
                "工具调用：支持",
                "流式输出：支持",
                "长上下文：支持",
                "提示缓存：支持",
                "可用模型：1 个",
                "四项兼容性检查均通过",
            ]
            .as_slice(),
        ),
    ] {
        let mut output = Vec::new();
        write_connection_result(&mut output, &result, locale)?;
        let text = String::from_utf8(output)?;
        for phrase in expected {
            assert!(text.contains(phrase), "missing {phrase} in {text}");
        }
        assert!(
            !text.contains("fixture-opaque-model-label")
                && !text.contains("fixture-private-detail")
        );
        assert!(!text.contains("could not finish") && !text.contains("未能完成"));
    }
    assert_eq!(
        *probe.observations.lock().unwrap(),
        [("fixture-opaque-model-label".to_owned(), true)]
    );
    let partial = FakeConnectionProbe {
        list_error: None,
        observations: Default::default(),
        report: SelfCheckReport {
            items: [
                (SelfCheckKind::Tools, true),
                (SelfCheckKind::Streaming, false),
                (SelfCheckKind::LongContext, true),
                (SelfCheckKind::PromptCache, false),
            ]
            .into_iter()
            .map(|(kind, passed)| thalion_core::provider::SelfCheckItem {
                kind,
                passed,
                detail_key: "fixture-private-detail".into(),
            })
            .collect(),
        },
        persisted: false,
    };
    let partial_result = connection_test(&partial, None, false, "en").await?;
    for (locale, expected) in [
        (
            "en",
            [
                "Some capabilities could not be verified",
                "saved result was not replaced",
                "Streaming: not detected",
                "Prompt cache: not detected",
            ]
            .as_slice(),
        ),
        (
            "zh-CN",
            [
                "部分能力未能验证",
                "已保存的结果没有被替换",
                "流式输出：未检测到",
                "提示缓存：未检测到",
            ]
            .as_slice(),
        ),
    ] {
        let mut partial_output = Vec::new();
        write_connection_result(&mut partial_output, &partial_result, locale)?;
        let text = String::from_utf8(partial_output)?;
        for phrase in expected {
            assert!(text.contains(phrase), "missing {phrase} in {text}");
        }
    }
    let typed = FakeConnectionProbe {
        list_error: Some(ProviderError::Http(
            503,
            "fixture-never-echo-provider-detail".into(),
        )),
        observations: Default::default(),
        report: SelfCheckReport { items: Vec::new() },
        persisted: false,
    };
    let Err(error) = connection_test(&typed, None, false, "zh-CN").await else {
        return Err(anyhow!("fake error did not reach the console boundary"));
    };
    let text = error.to_string();
    assert!(text.contains("连接失败") && !text.contains("fixture-never-echo-provider-detail"));
    assert!(typed.observations.lock().unwrap().is_empty());
    Ok(())
}
