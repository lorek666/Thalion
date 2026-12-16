use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener},
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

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
use crate::{McpCredentialError, McpSecretToken};

#[derive(Default)]
struct CountingCredentials(AtomicUsize);

impl McpCredentialStore for CountingCredentials {
    fn load(&self, _: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        McpSecretToken::new("synthetic-mcp-token-value")
            .map_err(|_| McpCredentialError::Unavailable)
    }

    fn save(&self, _: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
        Ok(())
    }

    fn delete(&self, _: &str, _: &str) -> Result<(), McpCredentialError> {
        Ok(())
    }
}

fn resolver(result: Result<Vec<SocketAddr>, ()>, calls: Arc<AtomicUsize>) -> DnsResolver {
    Arc::new(move |_, _| {
        calls.fetch_add(1, Ordering::Relaxed);
        let result = result.clone();
        Box::pin(async move { result })
    })
}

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
    let peer = HttpPeer::fixture(&format!("{}/mcp", mock.uri()), false, None).unwrap();
    create_pool(vec![(binding, peer)], None).unwrap()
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
        "https:///example.com/mcp",
        "https:////example.com/mcp",
        "https://example.invalid\\mcp",
        "https://example.invalid/mcp\u{0000}",
    ] {
        assert!(endpoint(value).is_none());
    }
    assert!(endpoint("https://example.com:9443/service/mcp").is_some());
}

#[test]
fn accepts_only_public_https_literals_and_well_formed_public_names() {
    for value in [
        "https://example.com:9443/mcp",
        "https://93.184.216.34/mcp",
        "https://192.0.1.1/mcp",
        "https://[2606:4700:4700::1111]/mcp",
        "https://[::ffff:93.184.216.34]/mcp",
    ] {
        assert!(
            endpoint(value).is_some(),
            "expected public endpoint: {value}"
        );
    }

    for value in [
        "https://example.com:0/mcp",
        "https://localhost/mcp",
        "https://foo.localhost/mcp",
        "https://foo.local/mcp",
        "https://foo.internal/mcp",
        "https://foo.invalid/mcp",
        "https://foo.test/mcp",
        "https://foo.onion/mcp",
        "https://foo.arpa/mcp",
        "https://127.1/mcp",
        "https://2130706433/mcp",
        "https://0x7f.0.0.1/mcp",
        "https://foo..example.com/mcp",
        "https://foo-.example.com/mcp",
        "https://-foo.example.com/mcp",
        "https://example.com./mcp",
        "https://example.com../mcp",
        "https://127.0.0.1/mcp",
        "https://0.0.0.0/mcp",
        "https://10.0.0.1/mcp",
        "https://172.16.0.1/mcp",
        "https://192.168.0.1/mcp",
        "https://169.254.169.254/mcp",
        "https://100.64.0.1/mcp",
        "https://192.0.0.1/mcp",
        "https://192.0.2.1/mcp",
        "https://192.88.99.1/mcp",
        "https://198.18.0.1/mcp",
        "https://198.51.100.1/mcp",
        "https://203.0.113.1/mcp",
        "https://224.0.0.1/mcp",
        "https://255.255.255.255/mcp",
        "https://[::]/mcp",
        "https://[::1]/mcp",
        "https://[fc00::1]/mcp",
        "https://[fe80::1]/mcp",
        "https://[ff02::1]/mcp",
        "https://[2001::1]/mcp",
        "https://[2001:db8::1]/mcp",
        "https://[2002::1]/mcp",
        "https://[3fff::1]/mcp",
        "https://[::ffff:127.0.0.1]/mcp",
        "https://[::ffff:169.254.169.254]/mcp",
    ] {
        assert!(
            endpoint(value).is_none(),
            "unexpected public endpoint: {value}"
        );
    }
}

#[test]
fn path_at_sign_is_allowed_while_userinfo_is_rejected() {
    assert!(endpoint("https://mcp.example.com/@org/server").is_some());
    assert!(endpoint("https://user@mcp.example.com/server").is_none());
    assert!(endpoint("https://user:pass@mcp.example.com/server").is_none());
}

#[test]
fn dns_override_is_registered_for_names_but_not_ip_literals() {
    assert_eq!(
        dns_override_host(&Url::parse("https://mcp.example.com/mcp").unwrap()),
        Some("mcp.example.com")
    );
    assert_eq!(
        dns_override_host(&Url::parse("https://93.184.216.34/mcp").unwrap()),
        None
    );
    assert_eq!(
        dns_override_host(&Url::parse("https://[2606:4700:4700::1111]/mcp").unwrap()),
        None
    );
}

#[tokio::test]
async fn dns_answer_policy_rejects_private_mixed_empty_oversized_and_mismatched_results() {
    let url = Url::parse("https://mcp.example.com/mcp").unwrap();
    let private = [
        "127.0.0.1",
        "::1",
        "10.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "fc00::1",
        "::ffff:127.0.0.1",
    ];
    for address in private {
        let ip = address.parse::<IpAddr>().unwrap();
        assert!(
            resolve_public_peer(
                &url,
                &resolver(Ok(vec![SocketAddr::new(ip, 443)]), Arc::default())
            )
            .await
            .is_none(),
            "unexpectedly accepted DNS answer {address}"
        );
    }

    let public = "93.184.216.34:443".parse().unwrap();
    let private = "10.0.0.5:443".parse().unwrap();
    for addresses in [
        vec![public, private],
        Vec::new(),
        (0..17).map(|_| public).collect(),
        vec!["93.184.216.34:444".parse().unwrap()],
    ] {
        assert!(
            resolve_public_peer(&url, &resolver(Ok(addresses), Arc::default()))
                .await
                .is_none()
        );
    }
    assert!(
        resolve_public_peer(&url, &resolver(Err(()), Arc::default()))
            .await
            .is_none()
    );

    let calls = Arc::new(AtomicUsize::default());
    let selected = resolve_public_peer(
        &url,
        &resolver(
            Ok(vec![public, "8.8.8.8:443".parse().unwrap()]),
            calls.clone(),
        ),
    )
    .await;
    assert_eq!(selected, Some(public));
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let literal = Url::parse("https://93.184.216.34/mcp").unwrap();
    let calls = Arc::new(AtomicUsize::default());
    assert_eq!(
        resolve_public_peer(&literal, &resolver(Err(()), calls.clone())).await,
        Some(public)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn http_peer_retries_after_a_transient_dns_failure() {
    let url = Url::parse("https://mcp.example.com/mcp").unwrap();
    let calls = Arc::new(AtomicUsize::default());
    let attempts = calls.clone();
    let resolver: DnsResolver = Arc::new(move |_, port| {
        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if attempt == 0 {
                Err(())
            } else {
                Ok(vec![SocketAddr::from(([93, 184, 216, 34], port))])
            }
        })
    });
    let peer = HttpPeer::with_resolver(url, resolver);

    assert_eq!(peer.checked().await, None);
    assert_eq!(
        peer.checked().await,
        Some("93.184.216.34:443".parse().unwrap())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn detached_dns_timeout_does_not_hold_the_callers_runtime_open() {
    use std::{sync::mpsc, thread, time::Instant};

    let (started, started_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let resolver = detached_resolver(Arc::new(move |_, port| {
        started.send(()).unwrap();
        release_rx.lock().unwrap().recv().unwrap();
        Ok(vec![SocketAddr::from(([93, 184, 216, 34], port))])
    }));
    let (finished, finished_rx) = mpsc::channel();
    let caller = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_millis(50),
                resolver("mcp.example.com".into(), 443),
            )
            .await
        });
        assert!(result.is_err(), "the blocked lookup should time out");
        let start = Instant::now();
        runtime.shutdown_timeout(Duration::from_millis(100));
        finished.send(start.elapsed()).unwrap();
    });

    started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(
        finished_rx.recv_timeout(Duration::from_millis(500)).is_ok(),
        "DNS worker must not keep the caller's runtime alive"
    );
    release.send(()).unwrap();
    caller.join().unwrap();
}

#[tokio::test]
async fn dns_denial_happens_before_credentials_or_tcp_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = Url::parse(&format!("https://mcp.example.com:{port}/mcp")).unwrap();
    let credentials = Arc::new(CountingCredentials::default());
    let calls = Arc::new(AtomicUsize::default());
    let guard = HttpPeer::with_resolver(
        endpoint,
        resolver(
            Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)]),
            calls.clone(),
        ),
    );
    let pool = create_pool(
        vec![(binding(), guard)],
        Some((credentials.clone(), "account".into())),
    )
    .unwrap();

    assert!(pool.directory("office").await.is_none());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(credentials.0.load(Ordering::Relaxed), 0);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn dns_lookup_timeout_fails_closed_without_reading_credentials() {
    let url = Url::parse("https://mcp.example.com/mcp").unwrap();
    let resolver: DnsResolver = Arc::new(|_, _| Box::pin(std::future::pending()));
    assert!(
        tokio::time::timeout(Duration::from_secs(6), resolve_public_peer(&url, &resolver))
            .await
            .unwrap()
            .is_none()
    );
    let credentials = Arc::new(CountingCredentials::default());
    let pool = create_pool(
        vec![(binding(), HttpPeer::with_resolver(url, resolver))],
        Some((credentials.clone(), "account".into())),
    )
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(6), pool.directory("office"))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(credentials.0.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn blocking_dns_timeout_does_not_hold_the_directory_worker_open() {
    let (release, blocked) = std::sync::mpsc::channel::<()>();
    let blocked = Arc::new(std::sync::Mutex::new(blocked));
    let resolver: DnsResolver = Arc::new(move |_, _| {
        let blocked = blocked.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _ = blocked.lock().unwrap().recv();
                Ok(vec!["93.184.216.34:443".parse().unwrap()])
            })
            .await
            .unwrap()
        })
    });
    let credentials = Arc::new(CountingCredentials::default());
    let peer =
        HttpPeer::with_resolver(Url::parse("https://mcp.example.com/mcp").unwrap(), resolver);
    let pool = create_pool(
        vec![(binding(), peer)],
        Some((credentials.clone(), "account".into())),
    )
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(6), pool.directory("office")).await;
    release.send(()).unwrap();
    assert!(result.unwrap().is_none());
    assert_eq!(credentials.0.load(Ordering::Relaxed), 0);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), pool.close("office"))
            .await
            .unwrap()
    );
}

#[test]
fn both_public_pool_constructors_reject_non_public_endpoints() {
    for endpoint in [
        "http://example.com/mcp",
        "https://localhost/mcp",
        "https://10.0.0.1/mcp",
        "https:///example.com/mcp",
    ] {
        assert!(
            DirectoryPool::https([HttpDirectoryBinding {
                directory: binding(),
                endpoint: endpoint.into()
            }])
            .is_none()
        );
        assert!(
            DirectoryPool::authenticated_https(AuthenticatedHttpBinding {
                directory: binding(),
                endpoint: endpoint.into(),
                account: "account".into(),
                account_partition: crate::mcp_account_partition("account").unwrap(),
                credentials: Arc::new(CountingCredentials::default()),
                private_cache_home: None,
            })
            .is_none()
        );
    }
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
        matches!(complete, InvocationStatus::Completed(result) if !result.is_error && result.content == "Available")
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
