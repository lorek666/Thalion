use std::num::NonZeroUsize;

use serde_json::{Value, json};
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
