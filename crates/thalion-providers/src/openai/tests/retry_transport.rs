use std::path::{Path, PathBuf};

use async_trait::async_trait;
use thalion_core::agent::{
    Agent, ApprovalRequest, Approver, Dispatch, SessionHistory, TaskLimits, TaskRequest,
    ToolDispatcher, ToolEventSink,
};
use thalion_core::permission::{DefaultPermissionService, PermissionService, UserAnswer};
use thalion_core::provider::ProviderErrorKind;
use thalion_core::session::{TaskEndKind, TaskOutcome};
use thalion_core::tool::{
    CancelToken, CheckpointError, CheckpointOp, CheckpointStore, Effect, Intent, ReadLedger,
    ToolCtx, UndoReport,
};

use super::*;

#[tokio::test]
async fn live_http_retry_headers_reach_the_loop_without_hidden_transport_attempts() {
    let success = || {
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"message": {"content":"done"}, "finish_reason":"stop"}]
        }))
    };
    let error = |status, hint: &str| {
        ResponseTemplate::new(status)
            .insert_header("Retry-After", hint)
            .set_body_json(json!({"error": {"message":"synthetic"}}))
    };
    for (label, first, expected_error, requests) in [
        ("rejected request", error(408, "0"), None, 2),
        ("invalid hint", error(429, "invalid"), None, 2),
        (
            "past date",
            error(502, "Wed, 21 Oct 2015 07:28:00 GMT"),
            None,
            2,
        ),
        (
            "over cap",
            error(429, "31"),
            Some(ProviderErrorKind::RateLimited),
            1,
        ),
        (
            "valid overflow",
            error(502, "99999999999999999999999999"),
            Some(ProviderErrorKind::Http),
            1,
        ),
        (
            "invalid key",
            error(401, "0"),
            Some(ProviderErrorKind::InvalidKey),
            1,
        ),
        (
            "exhausted quota",
            error(429, "0").set_body_json(json!({"error":{"code":"insufficient_quota"}})),
            Some(ProviderErrorKind::InsufficientBalance),
            1,
        ),
        (
            "plain text exhausted quota",
            error(429, "0").set_body_raw("insufficient_quota", "text/plain"),
            Some(ProviderErrorKind::InsufficientBalance),
            1,
        ),
        (
            "quota code after a long message",
            error(429, "0").set_body_raw(
                format!(
                    r#"{{"error":{{"message":"{}","code":"insufficient_quota"}}}}"#,
                    "description ".repeat(55)
                ),
                "application/json",
            ),
            Some(ProviderErrorKind::InsufficientBalance),
            1,
        ),
        (
            "timeout type after a long message",
            error(502, "0").set_body_raw(
                format!(
                    r#"{{"error":{{"message":"{}","type":"upstream_timeout"}}}}"#,
                    "description ".repeat(55)
                ),
                "application/json",
            ),
            Some(ProviderErrorKind::Timeout),
            1,
        ),
        (
            "oversized quota error stops without retry",
            error(429, "0").set_body_raw(
                format!(
                    r#"{{"error":{{"message":"{}","code":"insufficient_quota"}}}}"#,
                    "description ".repeat(1024)
                ),
                "application/json",
            ),
            Some(ProviderErrorKind::Http),
            1,
        ),
        (
            "oversized unauthorized response",
            error(401, "0").set_body_raw("a".repeat(9_000), "text/plain"),
            Some(ProviderErrorKind::InvalidKey),
            1,
        ),
        (
            "gateway timeout",
            error(504, "0"),
            Some(ProviderErrorKind::Timeout),
            1,
        ),
        (
            "upstream timeout",
            error(524, "0"),
            Some(ProviderErrorKind::Timeout),
            1,
        ),
        (
            "sent request timed out",
            success().set_delay(Duration::from_secs(2)),
            Some(ProviderErrorKind::Timeout),
            1,
        ),
        (
            "invalid JSON",
            ResponseTemplate::new(200).set_body_raw(b"{broken".to_vec(), "application/json"),
            Some(ProviderErrorKind::Network),
            1,
        ),
        (
            "invalid UTF-8",
            ResponseTemplate::new(200).set_body_raw(
                b"{\"choices\":[{\"message\":{\"content\":\"\xff\"},\"finish_reason\":\"stop\"}]}"
                    .to_vec(),
                "application/json",
            ),
            Some(ProviderErrorKind::Network),
            1,
        ),
        (
            "partial SSE",
            ResponseTemplate::new(200).set_body_raw(
                data(json!({"choices":[{"delta":{"content":"partial"}}]})),
                "text/event-stream",
            ),
            Some(ProviderErrorKind::Network),
            1,
        ),
    ] {
        let server = WiremockMockServer::start().await;
        let observed = Arc::new(AtomicUsize::new(0));
        let attempts = observed.clone();
        let next = success();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(bearer_token(TEST_KEY))
            .respond_with(move |_: &wiremock::Request| {
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    first.clone()
                } else {
                    next.clone()
                }
            })
            .mount(&server)
            .await;
        let provider = OpenAiCompatibleProvider::connect_with_source(
            config(server.uri(), Duration::from_millis(500)),
            &StaticKeySource::new(TEST_KEY),
        )
        .unwrap();
        let permission = DefaultPermissionService::new();
        let agent = Agent::new(&provider, &NoTools, &permission, &NoTools);
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let ctx = ToolCtx {
            session_id: "session".into(),
            task_id: "task".into(),
            workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
            workspace,
            cancel: CancelToken::new(),
            ledger: Arc::new(ReadLedger::default()),
            checkpoints: Arc::new(NoTools),
        };
        let mut history = SessionHistory::default();
        let finish = agent
            .run_task(
                &mut history,
                TaskRequest {
                    model: "fixture".into(),
                    system: "synthetic system".into(),
                    dynamic_environment: String::new(),
                    project_memory: String::new(),
                    user_message: "synthetic prompt".into(),
                    max_output: 40,
                    limits: TaskLimits {
                        max_steps: 1,
                        // The zero-second header permits a retry before the default one-second delay.
                        max_duration: if label == "invalid hint" {
                            Duration::from_secs(3)
                        } else {
                            Duration::from_millis(900)
                        },
                        max_tokens: 100,
                    },
                    include_eval_args: false,
                },
                &ctx,
                |_| {},
            )
            .await;
        assert_eq!(observed.load(Ordering::SeqCst), requests, "{label}");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            requests,
            "{label}"
        );
        assert_eq!(
            finish.kind,
            expected_error.map(TaskEndKind::Error),
            "{label}"
        );
        assert_eq!(
            finish.outcome,
            if expected_error.is_none() {
                TaskOutcome::Completed
            } else {
                TaskOutcome::Error
            },
            "{label}"
        );
        if label == "invalid hint" {
            assert!(finish.duration_ms >= 1000, "fallback delay was skipped");
        }
        if label == "partial SSE" {
            assert!(history.messages()[1].interrupted);
            assert_eq!(history.messages()[1].parts, [Part::Text("partial".into())]);
        }
    }
}

struct NoTools;

#[async_trait]
impl ToolDispatcher for NoTools {
    fn specs(&self, _: &str) -> Vec<ToolSpec> {
        Vec::new()
    }

    async fn dispatch(
        &self,
        _: ToolCall,
        _: &ToolCtx,
        _: &dyn PermissionService,
        _: &ToolEventSink,
    ) -> Dispatch {
        unreachable!("transport fixtures do not propose tools");
    }
}

#[async_trait]
impl Approver for NoTools {
    async fn approve(&self, _: &ApprovalRequest) -> UserAnswer {
        UserAnswer::Refused
    }
}

impl CheckpointStore for NoTools {
    fn checkpoint(&self, _: &str, _: &Path, _: CheckpointOp) -> Result<String, CheckpointError> {
        unreachable!("transport fixtures do not change files");
    }

    fn log_intent(&self, _: &str, _: &Intent) -> Result<(), CheckpointError> {
        unreachable!("transport fixtures do not change files");
    }

    fn log_effect(&self, _: &str, _: &Effect) -> Result<(), CheckpointError> {
        unreachable!("transport fixtures do not change files");
    }

    fn undo_task(&self, _: &str) -> Result<UndoReport, CheckpointError> {
        unreachable!("transport fixtures do not change files");
    }

    fn undo_file(&self, _: &str, _: &Path) -> Result<UndoReport, CheckpointError> {
        unreachable!("transport fixtures do not change files");
    }
}
