use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::time::{Duration, Instant};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

#[tokio::test]
async fn authentication_rejections_retire_all_http_operations_without_exposing_credentials() {
    let secret = "sk-test-mcp-oauth-t";
    for authenticated in [false, true] {
        for status in [401, 403] {
            for operation in ["POST", "GET", "DELETE"] {
                let server = MockServer::start().await;
                Mock::given(method(operation))
                    .respond_with(ResponseTemplate::new(status).set_body_string(secret))
                    .expect(1)
                    .mount(&server)
                    .await;
                let (snapshot, _) = tokio::sync::watch::channel(DirectorySnapshot::Ready(
                    vec!["office__availability".into()].into(),
                ));
                let endpoint = Url::parse(&format!("{}/mcp", server.uri())).unwrap();
                let adapter = DirectoryHttpClient::new(
                    super::super::safe_builder().build().unwrap(),
                    endpoint.clone(),
                    NonZeroUsize::new(4096).unwrap(),
                    authenticated.then(|| McpSecretToken::new(secret).unwrap()),
                    snapshot.clone(),
                    None,
                );
                let uri: Arc<str> = endpoint.as_str().into();
                let session: Arc<str> = "account-session".into();
                let error = match operation {
                    "POST" => adapter
                        .post_message(
                            uri,
                            serde_json::from_value(json!({
                                "jsonrpc":"2.0","method":"notifications/initialized"
                            }))
                            .unwrap(),
                            Some(session.clone()),
                            None,
                            Headers::new(),
                        )
                        .await
                        .expect_err("POST must fail closed"),
                    "GET" => adapter
                        .get_stream(uri, Some(session.clone()), None, None, Headers::new())
                        .await
                        .err()
                        .expect("GET must fail closed"),
                    _ => adapter
                        .delete_session(uri, session.clone(), None, Headers::new())
                        .await
                        .expect_err("DELETE must fail closed"),
                };
                assert_eq!(snapshot.borrow().unavailable(), authenticated);
                assert!(!format!("{error:?} {error}").contains(secret));
                let requests = server.received_requests().await.unwrap();
                assert_eq!(requests.len(), 1);
                assert_eq!(
                    requests[0].headers.get(AUTHORIZATION).is_some(),
                    authenticated
                );
            }
        }
    }
}

fn slow_http_server() -> (Url, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = Url::parse(&format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4\r\nConnection: close\r\n\r\n")
            .unwrap();
        stream.flush().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let _ = stream.write_all(b"body");
    });
    (endpoint, worker)
}

async fn call_operation(
    adapter: &DirectoryHttpClient,
    endpoint: &Url,
    operation: &str,
) -> Result<(), Failure> {
    let uri: Arc<str> = endpoint.as_str().into();
    let session: Arc<str> = "fixture-session".into();
    match operation {
        "POST" => adapter
            .post_message(
                uri,
                serde_json::from_value(json!({
                    "jsonrpc":"2.0","method":"notifications/initialized"
                }))
                .unwrap(),
                Some(session),
                None,
                Headers::new(),
            )
            .await
            .map(|_| ()),
        "GET" => adapter
            .get_stream(uri, Some(session), None, None, Headers::new())
            .await
            .map(|_| ()),
        _ => {
            adapter
                .delete_session(uri, session, None, Headers::new())
                .await
        }
    }
}

#[tokio::test]
async fn mismatched_remote_peer_rejects_post_get_and_delete_before_reading_body() {
    let mut workers = Vec::new();
    let mut checks = Vec::new();
    for operation in ["POST", "GET", "DELETE"] {
        let (endpoint, worker) = slow_http_server();
        let (snapshot, _) = tokio::sync::watch::channel(DirectorySnapshot::Ready(
            vec!["office__availability".into()].into(),
        ));
        let wrong_peer = SocketAddr::from(([93, 184, 216, 34], endpoint.port().unwrap()));
        let adapter = DirectoryHttpClient::new(
            super::super::safe_builder().build().unwrap(),
            endpoint.clone(),
            NonZeroUsize::new(4096).unwrap(),
            Some(McpSecretToken::new("synthetic-mcp-token-value").unwrap()),
            snapshot.clone(),
            Some(wrong_peer),
        );
        checks.push((adapter, endpoint, snapshot, operation));
        workers.push(worker);
    }
    let started = Instant::now();
    let (post, get, delete) = tokio::join!(
        call_operation(&checks[0].0, &checks[0].1, checks[0].3),
        call_operation(&checks[1].0, &checks[1].1, checks[1].3),
        call_operation(&checks[2].0, &checks[2].1, checks[2].3),
    );
    for result in [post, get, delete] {
        let error = result.expect_err("an unpinned response must be rejected");
        let text = format!("{error:?} {error}");
        assert!(!text.contains("synthetic-mcp-token-value"));
        assert!(!text.contains("93.184.216.34"));
    }
    assert!(started.elapsed() < Duration::from_millis(750));
    assert!(
        checks
            .iter()
            .all(|(_, _, snapshot, _)| snapshot.borrow().unavailable())
    );
    for worker in workers {
        tokio::task::spawn_blocking(move || worker.join().unwrap())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn redirected_response_url_is_rejected_before_body_reading() {
    for operation in ["POST", "GET", "DELETE"] {
        let (redirected, second) = slow_http_server();
        let redirect_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redirect_url = Url::parse(&format!(
            "http://{}/mcp",
            redirect_listener.local_addr().unwrap()
        ))
        .unwrap();
        let location = redirected.to_string();
        let redirect = std::thread::spawn(move || {
            let (mut stream, _) = redirect_listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            stream.flush().unwrap();
        });
        let (snapshot, _) = tokio::sync::watch::channel(DirectorySnapshot::Ready(
            vec!["office__availability".into()].into(),
        ));
        let client = super::super::safe_builder()
            .redirect(reqwest::redirect::Policy::limited(1))
            .build()
            .unwrap();
        let adapter = DirectoryHttpClient::new(
            client,
            redirect_url.clone(),
            NonZeroUsize::new(4096).unwrap(),
            None,
            snapshot.clone(),
            None,
        );
        let started = Instant::now();
        let error = call_operation(&adapter, &redirect_url, operation)
            .await
            .expect_err("the final URL must match the enrolled endpoint");
        let text = format!("{error:?} {error}");
        assert!(!text.contains(redirect_url.as_str()));
        assert!(!text.contains(redirected.as_str()));
        assert!(started.elapsed() < Duration::from_millis(750));
        assert!(snapshot.borrow().unavailable());
        redirect.join().unwrap();
        tokio::task::spawn_blocking(move || second.join().unwrap())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn matching_pinned_peer_is_accepted() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let peer = listener.local_addr().unwrap();
    let endpoint = Url::parse(&format!("http://{peer}/mcp")).unwrap();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
        }
        let mut rest = [0; 1024];
        let _ = reader.read(&mut rest);
        stream
            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        stream.flush().unwrap();
    });
    let (snapshot, _) = tokio::sync::watch::channel(DirectorySnapshot::Ready(
        vec!["office__availability".into()].into(),
    ));
    let adapter = DirectoryHttpClient::new(
        super::super::safe_builder().build().unwrap(),
        endpoint.clone(),
        NonZeroUsize::new(4096).unwrap(),
        None,
        snapshot,
        Some(peer),
    );
    assert!(call_operation(&adapter, &endpoint, "POST").await.is_ok());
    tokio::task::spawn_blocking(move || worker.join().unwrap())
        .await
        .unwrap();
}
