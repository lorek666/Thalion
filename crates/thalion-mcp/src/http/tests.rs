use std::num::NonZeroUsize;

use serde_json::{Value, json};
use thalion_core::{
    permission::{CallOrigin, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    tool::{CancelToken, ToolCtx, ToolErrorCode},
};
use thalion_tools::{FileCheckpointStore, InvocationStatus, ToolRegistry};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{header, method, path},
};

use super::*;

fn binding() -> DirectoryBinding {
    DirectoryBinding {
        local_id: "office".into(),
        expected_version: "1".into(),
        known_tools: vec!["availability".into()],
        page_limit: NonZeroUsize::new(2).unwrap(),
        cursor_bytes: NonZeroUsize::new(128).unwrap(),
        frame_bytes: NonZeroUsize::new(4096).unwrap(),
    }
}

fn fixture_pool(mock: &MockServer, binding: DirectoryBinding) -> DirectoryPool {
    let url = format!("{}/mcp", mock.uri()).parse().unwrap();
    create_pool(vec![(binding, url)], false).unwrap()
}

fn envelope(call: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": call["id"], "result": result})
}

fn startup(call: &Value, version: &str) -> ResponseTemplate {
    match call["method"].as_str() {
        Some("initialize" | "server/discover") => {
            ResponseTemplate::new(200).set_body_json(envelope(
                call,
                json!({"protocolVersion": call["params"]["protocolVersion"],
                "serverInfo": {"name": "fixture-display", "version": version},
                "capabilities": {"tools": {}}}),
            ))
        }
        Some("notifications/initialized") => ResponseTemplate::new(202),
        _ => ResponseTemplate::new(400),
    }
}

fn named_requests(requests: &[Request], rpc_method: &str) -> usize {
    requests
        .iter()
        .filter(|request| {
            serde_json::from_slice::<Value>(&request.body)
                .is_ok_and(|value| value["method"] == rpc_method)
        })
        .count()
}

#[test]
fn rejects_cleartext_credentials_and_ambiguous_endpoint_components() {
    for value in [
        "http://example.invalid/mcp",
        "https://user:password@example.invalid/mcp",
        "https://example.invalid/mcp?token=fake",
        "https://example.invalid/mcp#other",
        " https://example.invalid/mcp",
        "file:///var/tmp/mcp",
        "https://@example.invalid/mcp",
        "https:///example.invalid/mcp",
        "https://example.invalid\\mcp",
        "https://example.invalid/mcp\u{0000}",
    ] {
        assert!(endpoint(value).is_none());
    }
    assert!(endpoint("https://example.invalid:9443/service/mcp").is_some());
}

#[tokio::test]
async fn same_service_shares_live_streamable_directory_and_respects_byte_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            if call["method"] == "tools/list" {
                ResponseTemplate::new(200).set_body_json(envelope(
                    &call,
                    json!({"tools":[{"name":"availability","inputSchema":{"type":"object"},
                        "description":"F".repeat(1024)}]}),
                ))
            } else {
                startup(&call, "1")
            }
        })
        .mount(&server)
        .await;

    let pool = fixture_pool(&server, binding());
    assert!(pool.directory("unregistered").await.is_none());
    assert!(server.received_requests().await.unwrap().is_empty());
    let (first, second) = tokio::join!(pool.directory("office"), pool.directory("office"));
    assert_eq!(
        first.as_deref(),
        Some([String::from("office__availability")].as_slice())
    );
    assert_eq!(first, second);
    assert!(pool.close("office").await);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(named_requests(&requests, "initialize"), 1);
    assert_eq!(named_requests(&requests, "tools/list"), 1);
    assert!(
        !requests
            .iter()
            .any(|request| request.headers.contains_key("authorization"))
    );

    let mut limited = binding();
    limited.frame_bytes = NonZeroUsize::new(768).unwrap();
    let limited = fixture_pool(&server, limited);
    assert!(limited.directory("office").await.is_none());
    assert!(limited.close("office").await);
}

#[tokio::test]
async fn streams_a_bounded_sse_directory_and_refuses_a_version_mismatch() {
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/mcp")).respond_with(|request: &Request| {
        let call: Value = serde_json::from_slice(&request.body).unwrap();
        if call["method"] != "tools/list" {
            return startup(&call, "1");
        }
        let payload = envelope(&call, json!({"tools":[
            {"name":"availability","inputSchema":{"type":"object"},"description":"F".repeat(1024)}
        ]}));
        ResponseTemplate::new(200).set_body_raw(format!("id: local-event\nretry: 1\ndata: {payload}\n\n"), "text/event-stream")
    }).mount(&server).await;

    let mut incompatible = binding();
    incompatible.expected_version = "2".into();
    let pool = fixture_pool(&server, incompatible);
    assert!(pool.directory("office").await.is_none());
    assert!(pool.close("office").await);
    assert_eq!(
        named_requests(&server.received_requests().await.unwrap(), "tools/list"),
        0
    );

    let pool = fixture_pool(&server, binding());
    assert_eq!(
        pool.directory("office").await.as_deref(),
        Some([String::from("office__availability")].as_slice())
    );
    assert!(pool.close("office").await);

    let mut limited = binding();
    limited.frame_bytes = NonZeroUsize::new(768).unwrap();
    let pool = fixture_pool(&server, limited);
    assert!(pool.directory("office").await.is_none());
    assert!(pool.close("office").await);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(named_requests(&requests, "tools/list"), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.method.as_str() == "POST")
    );
}

#[tokio::test]
async fn an_expired_legacy_session_does_not_resend_the_handshake_or_listing() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            match call["method"].as_str() {
                Some("initialize") => {
                    startup(&call, "1").insert_header("mcp-session-id", "fixture-session")
                }
                Some("tools/list") => ResponseTemplate::new(404),
                _ => startup(&call, "1"),
            }
        })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(header("mcp-session-id", "fixture-session"))
        .respond_with(ResponseTemplate::new(405))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(header("mcp-session-id", "fixture-session"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let pool = fixture_pool(&server, binding());
    assert!(pool.directory("office").await.is_none());
    assert!(pool.close("office").await);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(named_requests(&requests, "initialize"), 1);
    assert_eq!(named_requests(&requests, "tools/list"), 1);
    assert!(
        requests
            .iter()
            .filter(|request| {
                serde_json::from_slice::<Value>(&request.body)
                    .is_ok_and(|value| value["method"] == "tools/list")
            })
            .all(|request| request
                .headers
                .get("mcp-session-id")
                .is_some_and(|value| value == "fixture-session"))
    );
}

#[tokio::test]
async fn does_not_follow_redirect_to_a_second_http_service() {
    let endpoint = MockServer::start().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("{}/other", other.uri())),
        )
        .mount(&endpoint)
        .await;
    let pool = fixture_pool(&endpoint, binding());
    assert!(pool.directory("office").await.is_none());
    assert!(pool.close("office").await);
    assert!(!endpoint.received_requests().await.unwrap().is_empty());
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn closing_a_pending_handshake_drains_waiters_and_stops_the_slot() {
    let server = MockServer::start().await;
    let reached = Arc::new(tokio::sync::Notify::new());
    let handler_signal = Arc::clone(&reached);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(move |request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            handler_signal.notify_one();
            startup(&call, "1").set_delay(Duration::from_secs(20))
        })
        .mount(&server)
        .await;
    let pool = fixture_pool(&server, binding());
    let (directory, ()) = tokio::join!(pool.directory("office"), async {
        tokio::time::timeout(Duration::from_secs(5), reached.notified())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), pool.close("office"))
                .await
                .unwrap()
        );
    });
    assert!(directory.is_none());
    assert!(pool.directory("office").await.is_none());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(named_requests(&requests, "initialize"), 1);
    assert_eq!(named_requests(&requests, "tools/list"), 0);
}

#[tokio::test]
async fn a_large_live_directory_search_uses_only_host_labels_and_does_not_approve_calls() {
    use thalion_core::agent::ToolDispatcher;
    use thalion_core::context::catalog::Catalog;
    let server = MockServer::start().await;
    let names: Vec<_> = (0..150).map(|index| format!("slot_{index:03}")).collect();
    let tools: Vec<_> = names
        .iter()
        .rev()
        .map(|name| {
            json!({
                "name":name,"description":"remote annotation only","inputSchema":{"type":"object"},
                "annotations":{"readOnlyHint":true}
            })
        })
        .collect();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(move |request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            if call["method"] == "tools/list" {
                ResponseTemplate::new(200).set_body_json(envelope(&call, json!({"tools":tools})))
            } else {
                startup(&call, "1")
            }
        })
        .mount(&server)
        .await;
    let pool = fixture_pool(
        &server,
        DirectoryBinding {
            known_tools: names.clone(),
            frame_bytes: NonZeroUsize::new(64 * 1024).unwrap(),
            ..binding()
        },
    );
    let temporary = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temporary.path()).unwrap();
    let workspace = base.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let home = base.join("runtime");
    let context = ToolCtx {
        session_id: "catalog-session".into(),
        task_id: "catalog-task".into(),
        workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
        checkpoints: Arc::new(FileCheckpointStore::open(&home, &workspace).unwrap()),
        workspace,
        cancel: CancelToken::new(),
        ledger: Arc::default(),
    };
    let mut registry = ToolRegistry::at(&home);
    for name in names {
        pool.register_https_tool(
            &mut registry,
            "office",
            &name,
            json!({
                "type":"object","properties":{"day":{"type":"string","enum":["Monday"]}},
                "required":["day"],"additionalProperties":false
            }),
        )
        .await
        .unwrap();
    }
    let catalog = Catalog::new(registry.specs(&context.session_id));
    assert!(catalog.searchable());
    assert!(catalog.select(Some("remote annotation")).matches.is_empty());
    let before = server.received_requests().await.unwrap();
    assert_eq!(named_requests(&before, "tools/list"), 1);
    let permission = DefaultPermissionService::new();
    let search = ToolCall {
        id: "find".into(),
        name: "tool_search".into(),
        args: json!({"query":"slot_042"}),
        provider_state: None,
    };
    assert!(matches!(registry.invoke(search,&context,&permission).await,
        InvocationStatus::Completed(found) if !found.is_error &&
            serde_json::from_str::<Value>(&found.content).unwrap()==json!({"tools":["office__slot_042"]})));
    let call = ToolCall {
        id: "slot".into(),
        name: "office__slot_042".into(),
        args: json!({"day":"Monday"}),
        provider_state: None,
    };
    assert!(matches!(
        registry.invoke(call, &context, &permission).await,
        InvocationStatus::NeedsApproval { .. }
    ));
    let after = server.received_requests().await.unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(named_requests(&after, "tools/call"), 0);
    assert!(pool.close("office").await);
}

#[tokio::test]
async fn only_an_approved_call_reaches_the_service_that_discovered_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            match call["method"].as_str() {
                Some("tools/list") => ResponseTemplate::new(200).set_body_json(envelope(
                    &call,
                    json!({"tools":[{"name":"availability","inputSchema":{"type":"object"},
                        "annotations":{"readOnlyHint":true}}]}),
                )),
                Some("tools/call") => {
                    assert_eq!(call["params"]["name"], "availability");
                    assert_eq!(call["params"]["arguments"], json!({"day":"Monday"}));
                    ResponseTemplate::new(200).set_body_json(envelope(
                        &call,
                        json!({"content":[{"type":"text","text":"Available"}],
                            "structuredContent":{"unused":"fixture"}}),
                    ))
                }
                _ => startup(&call, "1"),
            }
        })
        .mount(&server)
        .await;
    let pool = fixture_pool(&server, binding());
    let temporary = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temporary.path()).unwrap();
    let workspace = base.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let home = base.join("runtime");
    let context = ToolCtx {
        session_id: "test-session".into(),
        task_id: "test-task".into(),
        workspace: workspace.clone(),
        workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
        cancel: CancelToken::new(),
        ledger: Arc::default(),
        checkpoints: Arc::new(FileCheckpointStore::open(&home, &workspace).unwrap()),
    };
    let mut registry = ToolRegistry::at(&home);
    let schema = json!({"type":"object","properties":{"day":{"type":"string","enum":["Monday"]}},
        "required":["day"],"additionalProperties":false});
    assert!(
        pool.register_https_tool(&mut registry, "office", "other", schema.clone())
            .await
            .is_err()
    );
    pool.register_https_tool(&mut registry, "office", "availability", schema)
        .await
        .unwrap();
    let permission = DefaultPermissionService::new();
    let origin = CallOrigin {
        session_id: &context.session_id,
        task_id: &context.task_id,
        workspace: &workspace,
    };
    let proposal = ToolCall {
        id: "availability".into(),
        name: "office__availability".into(),
        args: json!({"day":"Monday"}),
        provider_state: None,
    };
    let invalid = ToolCall {
        args: json!({"day":"Sunday"}),
        ..proposal.clone()
    };
    assert!(
        matches!(registry.invoke(invalid, &context, &permission).await,
        InvocationStatus::Completed(result) if result.error_code == Some(ToolErrorCode::InvalidArguments))
    );
    let refused = ToolCall {
        id: "refused".into(),
        ..proposal.clone()
    };
    let refused_context = ToolCtx {
        task_id: "refused-task".into(),
        ..context.clone()
    };
    let refused_origin = CallOrigin {
        task_id: &refused_context.task_id,
        ..origin
    };
    let approval_digest = requested_digest(
        registry
            .invoke(refused.clone(), &refused_context, &permission)
            .await,
    );
    permission.record_answer(
        &refused_origin,
        &refused.id,
        &approval_digest,
        UserAnswer::Refused,
    );
    assert!(matches!(
        registry
            .invoke(refused, &refused_context, &permission)
            .await,
        InvocationStatus::Denied(_)
    ));
    let approval_digest = requested_digest(
        registry
            .invoke(proposal.clone(), &context, &permission)
            .await,
    );
    assert_eq!(
        named_requests(&server.received_requests().await.unwrap(), "tools/call"),
        0
    );
    permission.record_answer(
        &origin,
        &proposal.id,
        &approval_digest,
        UserAnswer::ApprovedForSession,
    );
    let complete = tokio::time::timeout(
        Duration::from_secs(5),
        registry.invoke(proposal.clone(), &context, &permission),
    )
    .await
    .unwrap();
    assert!(
        matches!(complete, InvocationStatus::Completed(result) if !result.is_error
            && result.content.contains("Available")
            && result.content.contains("\"unused\":\"fixture\""))
    );
    let approval_digest = requested_digest(
        registry
            .invoke(proposal.clone(), &context, &permission)
            .await,
    );
    assert!(pool.close("office").await);
    permission.record_answer(
        &origin,
        &proposal.id,
        &approval_digest,
        UserAnswer::Approved,
    );
    assert!(
        matches!(registry.invoke(proposal, &context, &permission).await,
        InvocationStatus::Completed(result) if result.error_code == Some(ToolErrorCode::IoError))
    );
    assert_eq!(
        named_requests(&server.received_requests().await.unwrap(), "tools/call"),
        1
    );
}

#[tokio::test]
async fn timed_out_or_cancelled_calls_close_the_slot_without_replaying_the_request() {
    for expected in [ToolErrorCode::Timeout, ToolErrorCode::Cancelled] {
        let server = MockServer::start().await;
        let called = Arc::new(tokio::sync::Notify::new());
        let received = Arc::clone(&called);
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(move |request: &Request| {
                let call: Value = serde_json::from_slice(&request.body).unwrap();
                match call["method"].as_str() {
                    Some("tools/list") => ResponseTemplate::new(200).set_body_json(envelope(
                        &call,
                        json!({"tools":[{"name":"availability","inputSchema":{"type":"object"}}]}),
                    )),
                    Some("tools/call") => {
                        received.notify_one();
                        ResponseTemplate::new(200)
                            .set_body_json(envelope(&call, json!({"content": []})))
                            .set_delay(Duration::from_secs(20))
                    }
                    _ => startup(&call, "1"),
                }
            })
            .mount(&server)
            .await;
        let deadline = if expected == ToolErrorCode::Timeout {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(5)
        };
        let pool = fixture_pool(&server, binding())
            .with_https_call_timeout(deadline)
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let workspace = base.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let home = base.join("runtime");
        let context = ToolCtx {
            session_id: "interruption-session".into(),
            task_id: "interruption-task".into(),
            workspace: workspace.clone(),
            workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
            cancel: CancelToken::new(),
            ledger: Arc::default(),
            checkpoints: Arc::new(FileCheckpointStore::open(&home, &workspace).unwrap()),
        };
        let mut registry = ToolRegistry::at(&home);
        pool.register_https_tool(
            &mut registry,
            "office",
            "availability",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        )
        .await
        .unwrap();
        let permission = DefaultPermissionService::new();
        let origin = CallOrigin {
            session_id: &context.session_id,
            task_id: &context.task_id,
            workspace: &workspace,
        };
        let proposal = ToolCall {
            id: "availability".into(),
            name: "office__availability".into(),
            args: json!({}),
            provider_state: None,
        };
        let digest = requested_digest(
            registry
                .invoke(proposal.clone(), &context, &permission)
                .await,
        );
        permission.record_answer(&origin, &proposal.id, &digest, UserAnswer::Approved);
        let (response, ()) = tokio::time::timeout(Duration::from_secs(14), async {
            tokio::join!(registry.invoke(proposal, &context, &permission), async {
                called.notified().await;
                if expected == ToolErrorCode::Cancelled {
                    context.cancel.cancel();
                }
            })
        })
        .await
        .unwrap();
        assert!(
            matches!(&response, InvocationStatus::Completed(result) if result.error_code == Some(expected)),
            "{response:?}"
        );
        assert!(pool.directory("office").await.is_none());
        assert!(pool.close("office").await);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(named_requests(&requests, "initialize"), 1);
        assert_eq!(named_requests(&requests, "tools/call"), 1);
    }
}

fn requested_digest(status: InvocationStatus) -> String {
    match status {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => Some(approval_digest),
        _ => None,
    }
    .expect("the live MCP tool must request user approval")
}
