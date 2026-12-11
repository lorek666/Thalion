use std::num::NonZeroUsize;

use serde_json::{Value, json};
use thalion_mcp::{DirectoryBinding, DirectoryPool};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split};

type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn binding(expected_version: &str) -> TestResult<DirectoryBinding> {
    Ok(DirectoryBinding {
        local_id: "approved-service".into(),
        expected_version: expected_version.into(),
        known_tools: vec!["alpha".into(), "beta".into()],
        page_limit: NonZeroUsize::new(2).ok_or("page limit")?,
        cursor_bytes: NonZeroUsize::new(32).ok_or("cursor bytes")?,
        frame_bytes: NonZeroUsize::new(8192).ok_or("frame bytes")?,
    })
}

async fn peer(stream: DuplexStream) -> TestResult<Vec<String>> {
    let (read, mut write) = split(stream);
    let mut lines = BufReader::new(read).lines();
    let mut requests = Vec::new();
    while let Some(line) = lines.next_line().await? {
        let request: Value = serde_json::from_str(&line)?;
        let method = request["method"].as_str().ok_or("missing method")?;
        requests.push(method.to_owned());
        let output = match method {
            "initialize" => json!({
                "protocolVersion":request["params"]["protocolVersion"],
                "capabilities":{"tools":{}},
                "serverInfo":{"name":"remote-display-name","version":"release"}
            }),
            "notifications/initialized" => continue,
            "tools/list" => {
                let (name, next) = match request["params"]["cursor"].as_str() {
                    None => ("beta", Some("following-page")),
                    Some("following-page") => ("alpha", None),
                    _ => return Err("unexpected cursor".into()),
                };
                let tool = json!({"name":name,"description":"untrusted text",
                    "inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}});
                if let Some(cursor) = next {
                    json!({"tools":[tool],"nextCursor":cursor})
                } else {
                    json!({"tools":[tool]})
                }
            }
            _ => return Err("unexpected method".into()),
        };
        let line = json!({"jsonrpc":"2.0","id":request["id"],"result":output});
        write.write_all(line.to_string().as_bytes()).await?;
        write.write_all(b"\n").await?;
    }
    Ok(requests)
}

#[tokio::test]
async fn completes_two_bound_pages_with_only_local_labels() -> TestResult<()> {
    let (local, remote) = duplex(16 * 1024);
    let peer = tokio::spawn(peer(remote));
    let local = std::sync::Mutex::new(Some(local));
    let pool = DirectoryPool::new([binding("release")?], move |_| {
        std::future::ready(local.lock().unwrap().take())
    })
    .ok_or("directory connection could not be established")?;
    assert_eq!(
        &*pool
            .directory("approved-service")
            .await
            .ok_or("directory unavailable")?,
        ["approved-service__alpha", "approved-service__beta"]
    );
    assert!(pool.close("approved-service").await);
    assert_eq!(
        peer.await??,
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn changed_peer_version_is_closed_before_asking_for_tools() -> TestResult<()> {
    let (local, remote) = duplex(16 * 1024);
    let peer = tokio::spawn(peer(remote));
    let local = std::sync::Mutex::new(Some(local));
    let pool = DirectoryPool::new([binding("earlier")?], move |_| {
        std::future::ready(local.lock().unwrap().take())
    })
    .ok_or("invalid bindings")?;
    assert!(pool.directory("approved-service").await.is_none());
    assert!(pool.close("approved-service").await);
    assert_eq!(peer.await??, ["initialize", "notifications/initialized"]);
    Ok(())
}
