use super::*;
use serde_json::{Value, json};
use std::{
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn selected_socket_is_pinned_for_discovery_and_repeated_directory_reads() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            let result = match call["method"].as_str() {
                Some("initialize" | "server/discover") => json!({
                    "protocolVersion": call["params"]["protocolVersion"],
                    "serverInfo": {"name": "pin-fixture", "version": "1"},
                    "capabilities": {"tools": {}}
                }),
                Some("tools/list") => json!({"tools": [{
                    "name": "availability", "inputSchema": {"type": "object"}
                }]}),
                Some("notifications/initialized") => return ResponseTemplate::new(202),
                _ => return ResponseTemplate::new(400),
            };
            ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0", "id": call["id"], "result": result
            }))
        })
        .mount(&server)
        .await;

    let selected: SocketAddr = server.uri().trim_start_matches("http://").parse().unwrap();
    let endpoint = Url::parse(&format!("http://mcp.example.com:{}/mcp", selected.port())).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = calls.clone();
    let resolver: DnsResolver = Arc::new(move |host, port| {
        assert_eq!(host, "mcp.example.com");
        assert_eq!(port, selected.port());
        let attempt = resolver_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(vec![if attempt == 0 {
                selected
            } else {
                SocketAddr::from(([10, 0, 0, 5], port))
            }])
        })
    });
    let mut peer = HttpPeer::with_resolver(endpoint, resolver);
    Arc::get_mut(&mut peer).unwrap().fixture = Some((false, None));
    let pool = create_pool(
        vec![(
            DirectoryBinding {
                local_id: "office".into(),
                expected_version: "1".into(),
                known_tools: vec!["availability".into()],
                page_limit: NonZeroUsize::new(2).unwrap(),
                cursor_bytes: NonZeroUsize::new(128).unwrap(),
                frame_bytes: NonZeroUsize::new(4096).unwrap(),
            },
            peer,
        )],
        None,
    )
    .unwrap();

    let first = pool.directory("office").await.unwrap();
    assert_eq!(&*first, &[String::from("office__availability")]);
    for _ in 0..3 {
        assert_eq!(pool.directory("office").await.unwrap(), first);
    }
    assert!(pool.close("office").await);
    assert!(pool.directory("office").await.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let requests = server.received_requests().await.unwrap();
    assert!(requests.len() >= 3);
    let expected_host = format!("mcp.example.com:{}", selected.port());
    assert!(requests.iter().all(|request| {
        request.url.path() == "/mcp"
            && request
                .headers
                .get("host")
                .is_some_and(|host| host == &expected_host)
    }));
    for rpc in ["initialize", "notifications/initialized", "tools/list"] {
        assert_eq!(
            requests
                .iter()
                .filter(|request| {
                    serde_json::from_slice::<Value>(&request.body)
                        .is_ok_and(|call| call["method"] == rpc)
                })
                .count(),
            1,
            "unexpected request count for {rpc}"
        );
    }
}
