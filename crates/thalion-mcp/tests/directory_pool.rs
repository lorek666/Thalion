use std::{
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use thalion_mcp::{DirectoryBinding, DirectoryPool};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, DuplexStream, duplex, split},
    sync::oneshot,
    time::timeout,
};
use tracing::{Event, Metadata, Subscriber, span};

type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const TEST_TIMEOUT: Duration = Duration::from_secs(5);
static SDK_EVENTS: AtomicUsize = AtomicUsize::new(0);
static LOCAL_EVENTS: AtomicUsize = AtomicUsize::new(0);

struct CountEvents;

impl Subscriber for CountEvents {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        if event.metadata().target().starts_with("rmcp") {
            SDK_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        if event.metadata().target() == "local_test" {
            LOCAL_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

fn binding(local_id: &str) -> TestResult<DirectoryBinding> {
    Ok(DirectoryBinding {
        local_id: local_id.into(),
        expected_version: "release".into(),
        known_tools: vec!["alpha".into()],
        page_limit: NonZeroUsize::MIN,
        cursor_bytes: NonZeroUsize::new(32).ok_or("cursor bytes")?,
        frame_bytes: NonZeroUsize::new(8192).ok_or("frame bytes")?,
    })
}

enum Behavior {
    Slow {
        requested: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
        attempted: oneshot::Sender<bool>,
    },
    Quick,
    Empty(oneshot::Receiver<()>),
    Disconnect,
}

async fn peer(stream: DuplexStream, behavior: Behavior) -> TestResult<Vec<String>> {
    let (read, mut write) = split(stream);
    let mut lines = tokio::io::BufReader::new(read).lines();
    let mut methods = Vec::new();
    let mut behavior = Some(behavior);
    let mut list_request = None;
    while let Some(line) = lines.next_line().await? {
        let request: Value = serde_json::from_str(&line)?;
        let method = request["method"].as_str().ok_or("missing method")?;
        if method == "notifications/cancelled" {
            let pending = list_request.take().ok_or("unexpected cancellation")?;
            assert_eq!(Some(&pending), request["params"].get("requestId"));
            continue;
        }
        methods.push(method.into());
        let (output, after_reply) = match method {
            "initialize" => (
                json!({
                    "protocolVersion":request["params"]["protocolVersion"],
                    "instructions":"synthetic-private-handshake",
                    "capabilities":{"tools":{}},
                    "serverInfo":{"name":"same-remote-name","version":"release"}
                }),
                None,
            ),
            "notifications/initialized" => continue,
            "tools/list" => {
                list_request = Some(request["id"].clone());
                match behavior.take().ok_or("listed twice")? {
                    Behavior::Slow {
                        requested,
                        release,
                        attempted,
                    } => {
                        requested.send(()).map_err(|_| "observer gone")?;
                        release.await?;
                        (
                            json!({"tools":[{"name":"alpha","inputSchema":{"type":"object"}}]}),
                            Some(AfterReply::ReportLateWrite(attempted)),
                        )
                    }
                    Behavior::Quick => (
                        json!({"tools":[{"name":"alpha",
                            "description":"synthetic-private-description","inputSchema":{"type":"object"}}]}),
                        None,
                    ),
                    Behavior::Empty(close) => (json!({"tools":[]}), Some(AfterReply::Close(close))),
                    Behavior::Disconnect => return Ok(methods),
                }
            }
            _ => return Err(format!("unexpected client request: {method}").into()),
        };
        let line = json!({"jsonrpc":"2.0","id":request["id"],"result":output});
        let result = write.write_all(format!("{line}\n").as_bytes()).await;
        match after_reply {
            Some(AfterReply::ReportLateWrite(attempted)) => attempted
                .send(result.is_ok())
                .map_err(|_| "observer gone")?,
            Some(AfterReply::Close(close)) => {
                result?;
                close.await?;
                write.shutdown().await?;
            }
            None => result?,
        }
    }
    Ok(methods)
}

enum AfterReply {
    ReportLateWrite(oneshot::Sender<bool>),
    Close(oneshot::Receiver<()>),
}

#[test]
fn colliding_qualified_labels_are_rejected_before_connecting() -> TestResult<()> {
    let mut first = binding("notes")?;
    first.known_tools = vec!["shared__find".into()];
    let mut second = binding("notes__shared")?;
    second.known_tools = vec!["find".into()];
    let pool = DirectoryPool::new([first, second], |_| {
        std::future::ready(None::<DuplexStream>)
    });
    assert!(pool.is_none());
    Ok(())
}

#[tokio::test]
async fn lazy_slots_share_requests_isolate_logs_and_do_not_publish_after_close_or_eof()
-> TestResult<()> {
    tracing::subscriber::set_global_default(CountEvents)?;
    tracing::trace!(target: "local_test", "collector sees local events");
    timeout(TEST_TIMEOUT, async {
        let (unscoped, remote) = duplex(8192);
        let unscoped_peer = tokio::spawn(peer(remote, Behavior::Quick));
        let unscoped_client = rmcp::service::serve_client((), unscoped).await?;
        assert_eq!(unscoped_client.list_tools(None).await?.tools.len(), 1);
        unscoped_client.cancel().await?;
        unscoped_peer.await??;
        assert!(SDK_EVENTS.swap(0, Ordering::Relaxed) > 0);

        let (requested, received) = oneshot::channel();
        let (release, held) = oneshot::channel();
        let (attempted, attempt) = oneshot::channel();
        let (slow, slow_remote) = duplex(8192);
        let (fast, fast_remote) = duplex(8192);
        let (eof, eof_remote) = duplex(8192);
        let pending = std::sync::Mutex::new(std::collections::BTreeMap::from([
            ("slow".to_owned(), slow),
            ("fast".to_owned(), fast),
            ("eof".to_owned(), eof),
        ]));
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let slot_calls = calls.clone();
        let pool = DirectoryPool::new(
            [
                binding("slow")?,
                binding("fast")?,
                binding("eof")?,
                binding("unused")?,
            ],
            move |id| {
                slot_calls.fetch_add(1, Ordering::SeqCst);
                std::future::ready(pending.lock().unwrap().remove(&id))
            },
        )
        .ok_or("invalid pool")?;
        assert!(pool.close("unused").await);
        assert!(pool.directory("unused").await.is_none());
        assert!(pool.directory("missing").await.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let slow_peer = tokio::spawn(peer(
            slow_remote,
            Behavior::Slow {
                requested,
                release: held,
                attempted,
            },
        ));
        let fast_peer = tokio::spawn(peer(fast_remote, Behavior::Quick));
        let eof_peer = tokio::spawn(peer(eof_remote, Behavior::Disconnect));
        let first = pool.directory("slow");
        let second = pool.directory("slow");
        let observe = async {
            received.await?;
            let (fast_first, fast_second, disconnected) = tokio::join!(
                pool.directory("fast"),
                pool.directory("fast"),
                pool.directory("eof")
            );
            assert_eq!(&*fast_first.ok_or("fast service blocked")?, ["fast__alpha"]);
            assert_eq!(
                fast_second.as_deref(),
                Some(&["fast__alpha".to_owned()][..])
            );
            assert!(disconnected.is_none());
            assert!(pool.directory("eof").await.is_none());
            assert!(pool.close("slow").await);
            release
                .send(())
                .map_err(|_| "peer already stopped waiting")?;
            assert!(!attempt.await?);
            assert!(pool.close("fast").await);
            assert!(pool.directory("slow").await.is_none());
            assert!(pool.directory("fast").await.is_none());
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        };
        let (first, second, observed) = tokio::join!(first, second, observe);
        observed?;
        assert!(first.is_none() && second.is_none());
        for methods in [slow_peer.await??, fast_peer.await??, eof_peer.await??] {
            assert_eq!(
                methods,
                ["initialize", "notifications/initialized", "tools/list"]
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(LOCAL_EVENTS.load(Ordering::Relaxed), 1);
        assert_eq!(SDK_EVENTS.load(Ordering::Relaxed), 0);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn an_empty_directory_is_available_until_the_transport_observes_eof() -> TestResult<()> {
    timeout(TEST_TIMEOUT, async {
        let (local, remote) = duplex(8192);
        let (stop, close) = oneshot::channel();
        let service = tokio::spawn(peer(remote, Behavior::Empty(close)));
        let local = std::sync::Mutex::new(Some(local));
        let pool = DirectoryPool::new([binding("empty")?], move |_| {
            std::future::ready(local.lock().unwrap().take())
        })
        .ok_or("invalid binding")?;
        assert!(
            pool.directory("empty")
                .await
                .ok_or("empty directory unavailable")?
                .is_empty()
        );
        stop.send(()).map_err(|_| "peer is gone")?;
        assert_eq!(
            service.await??,
            ["initialize", "notifications/initialized", "tools/list"]
        );
        assert!(pool.directory("empty").await.is_none());
        assert!(pool.close("empty").await);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })
    .await??;
    Ok(())
}
