use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::tempdir;
use thalion_core::permission::{
    CallOrigin, DefaultPermissionService, PermissionService, UserAnswer,
};
use thalion_core::provider::ToolCall;
use tokio::sync::Notify;

use super::transport::{Body, Chunk};
use super::*;
use crate::InvocationStatus;
use crate::tests::{call, context};

const PUBLIC_URL: &str = "https://example.com/reference";

// Address shapes only. No fixture performs a lookup, opens a socket or uses
// the production transport.
fn public_fixture_address() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::new(1, 2, 3, 4), 443))
}

struct FixtureBody {
    bytes: Option<Vec<u8>>,
    reads: Arc<AtomicUsize>,
}

#[async_trait]
impl Body for FixtureBody {
    async fn next(&mut self, remaining: usize) -> Result<Option<Chunk>, Failure> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.bytes.take().map(|mut bytes| {
            let more = bytes.len() > remaining;
            bytes.truncate(remaining);
            Chunk { bytes, more }
        }))
    }
}

struct FixtureTransport {
    resolves: AtomicUsize,
    requested: Mutex<Vec<String>>,
    accept: Mutex<Vec<&'static str>>,
    reads: Arc<AtomicUsize>,
    started: Notify,
    suspend: bool,
    addresses: Vec<SocketAddr>,
    status: u16,
    media: Media,
    identity_encoded: bool,
    declared_len: Option<u64>,
    bytes: Vec<u8>,
}

impl FixtureTransport {
    fn text(bytes: impl Into<Vec<u8>>) -> Self {
        let bytes = bytes.into();
        Self {
            resolves: AtomicUsize::default(),
            requested: Mutex::default(),
            accept: Mutex::default(),
            reads: Arc::new(AtomicUsize::default()),
            started: Notify::new(),
            suspend: false,
            addresses: vec![public_fixture_address()],
            status: 200,
            media: Media::Plain,
            identity_encoded: true,
            declared_len: Some(bytes.len() as u64),
            bytes,
        }
    }
}

#[async_trait]
impl HttpsTransport for FixtureTransport {
    async fn addresses(&self, _: &str) -> Result<Vec<SocketAddr>, Failure> {
        self.resolves.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        if self.suspend {
            std::future::pending::<()>().await;
        }
        Ok(self.addresses.clone())
    }

    async fn get(
        &self,
        target: &Target,
        peer: PublicPeer,
        _: Duration,
        format: ReadFormat,
    ) -> Result<Response, Failure> {
        assert_eq!(peer.0, public_fixture_address());
        self.accept.lock().unwrap().push(format.accept());
        self.requested
            .lock()
            .unwrap()
            .push(target.url.as_str().to_owned());
        Ok(Response {
            status: self.status,
            media: self.media,
            identity_encoded: self.identity_encoded,
            declared_len: self.declared_len,
            body: Box::new(FixtureBody {
                bytes: Some(self.bytes.clone()),
                reads: self.reads.clone(),
            }),
        })
    }
}

fn registered(fixture: &Arc<FixtureTransport>) -> ToolRegistry {
    registered_format(fixture, ReadFormat::Text)
}

fn registered_format(fixture: &Arc<FixtureTransport>, format: ReadFormat) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register_public_https(Arc::new(HttpTool {
            transport: fixture.clone(),
            format,
        }))
        .unwrap();
    registry
}

fn request(id: &str, args: Value) -> ToolCall {
    call(id, PUBLIC_HTTPS_TOOL, args)
}

fn origin(ctx: &ToolCtx) -> CallOrigin<'_> {
    CallOrigin {
        session_id: &ctx.session_id,
        task_id: &ctx.task_id,
        workspace: &ctx.workspace,
    }
}

fn approval(status: InvocationStatus) -> (String, String) {
    match status {
        InvocationStatus::NeedsApproval {
            approval_digest,
            network_destination: Some(destination),
            ..
        } => Ok((approval_digest, destination)),
        other => Err(other),
    }
    .expect("the invocation should wait for approval of a public HTTPS destination")
}

fn complete(status: InvocationStatus) -> ToolResult {
    match status {
        InvocationStatus::Completed(result) => Ok(result),
        other => Err(other),
    }
    .expect("the public HTTPS invocation should be completed")
}

async fn approve(
    registry: &ToolRegistry,
    call: &ToolCall,
    ctx: &ToolCtx,
    permissions: &DefaultPermissionService,
) {
    let (digest, _) = approval(registry.invoke(call.clone(), ctx, permissions).await);
    permissions.record_answer(&origin(ctx), &call.id, &digest, UserAnswer::Approved);
}

#[test]
fn t15_defensive_address_and_url_categories_fail_closed() {
    let workspace = Path::new(".");
    assert!(Target::parse(PUBLIC_URL, workspace).is_ok());
    for url in [
        "http://example.com/reference",
        "https://example.com/reference?topic=public",
        "https://example.com:444/reference",
        "https://example.com/reference#chapter",
        "https://localhost/reference",
        "https://host.local/reference",
    ] {
        assert!(
            Target::parse(url, workspace).is_err(),
            "a disallowed input category is closed"
        );
    }
    for ip in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::BROADCAST),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    ] {
        assert!(!public_address(ip));
    }
    assert!(public_address(public_fixture_address().ip()));
    assert!(checked_peer(&[]).is_err());
    assert!(
        checked_peer(&[
            public_fixture_address(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 443))
        ])
        .is_err()
    );
}

#[tokio::test]
async fn t15_only_the_displayed_invocation_is_allowed_and_network_approval_is_not_reusable() {
    let home = tempdir().unwrap();
    let ctx = context(&home, "fixture-session", "single-use");
    let fixture = Arc::new(FixtureTransport::text(b"Library public opening hours."));
    let registry = registered(&fixture);
    let perm = DefaultPermissionService::new();
    let unscoped = HttpTool {
        transport: fixture.clone(),
        format: ReadFormat::Text,
    }
    .run(json!({"url":PUBLIC_URL}), &ctx)
    .await;
    assert_eq!(unscoped.error_code, Some(ToolErrorCode::PermissionDenied));
    let call = request(
        "first",
        json!({"url":"https://example.com:443/reference","max_bytes":120}),
    );
    let (digest, destination) = approval(registry.invoke(call.clone(), &ctx, &perm).await);
    assert_eq!(destination, PUBLIC_URL);
    assert_eq!(fixture.resolves.load(Ordering::SeqCst), 0);
    assert!(fixture.requested.lock().unwrap().is_empty());
    perm.record_answer(&origin(&ctx), &call.id, &digest, UserAnswer::Approved);
    let altered = request("first", json!({"url":PUBLIC_URL,"max_bytes":128}));
    let (next_digest, next_destination) =
        approval(registry.invoke(altered.clone(), &ctx, &perm).await);
    assert_eq!(next_destination, PUBLIC_URL);
    assert_ne!(next_digest, digest);
    assert_eq!(fixture.resolves.load(Ordering::SeqCst), 0);

    // A session-style answer from a client still grants only the shown call.
    perm.record_answer(
        &origin(&ctx),
        &altered.id,
        &next_digest,
        UserAnswer::ApprovedForSession,
    );
    let returned = complete(registry.invoke(altered, &ctx, &perm).await);
    assert!(!returned.is_error);
    assert!(returned.content.contains("Untrusted reference data only"));
    assert!(returned.content.contains("Library public opening hours."));
    assert_eq!(*fixture.requested.lock().unwrap(), [PUBLIC_URL]);

    let next = request("next", json!({"url":PUBLIC_URL}));
    let (digest, _) = approval(registry.invoke(next.clone(), &ctx, &perm).await);
    perm.record_answer(&origin(&ctx), &next.id, &digest, UserAnswer::Refused);
    assert!(matches!(
        registry.invoke(next, &ctx, &perm).await,
        InvocationStatus::Denied(_)
    ));
    assert_eq!(fixture.resolves.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.requested.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn t15_nonpublic_resolution_stops_before_any_transport_and_redirect_is_inert() {
    let home = tempdir().unwrap();
    let ctx = context(&home, "fixture-session", "fixture-read");
    let mut local = FixtureTransport::text(b"unused ordinary data");
    local.addresses = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 443))];
    let rejected = Arc::new(local);
    let registry = registered(&rejected);
    let perm = DefaultPermissionService::new();
    let call = request("local-classification", json!({"url":PUBLIC_URL}));
    approve(&registry, &call, &ctx, &perm).await;
    let denied = complete(registry.invoke(call, &ctx, &perm).await);
    assert_eq!(denied.error_code, Some(ToolErrorCode::PermissionDenied));
    assert!(rejected.requested.lock().unwrap().is_empty());
    assert_eq!(rejected.reads.load(Ordering::SeqCst), 0);

    let mut response = FixtureTransport::text(b"ordinary synthetic redirect response body");
    response.status = 302;
    let one = Arc::new(response);
    let registry = registered(&one);
    let perm = DefaultPermissionService::new();
    let call = request("one-status", json!({"url":PUBLIC_URL}));
    approve(&registry, &call, &ctx, &perm).await;
    let returned = complete(registry.invoke(call, &ctx, &perm).await);
    assert!(returned.content.contains("302"));
    assert!(returned.content.contains("No follow-up"));
    assert!(
        !returned
            .content
            .contains("synthetic redirect response body")
    );
    assert_eq!(one.resolves.load(Ordering::SeqCst), 1);
    assert_eq!(one.requested.lock().unwrap().len(), 1);
    assert_eq!(one.reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn t15_bounded_text_stays_transient_without_losing_a_middle_section() {
    let home = tempdir().unwrap();
    let ctx = context(&home, "fixture-session", "bounded-reference");
    let fixture = Arc::new(FixtureTransport::text(vec![b'x'; MAX_BYTES + 128]));
    let registry = registered(&fixture);
    let perm = DefaultPermissionService::new();
    let call = request("bounded", json!({"url":PUBLIC_URL,"max_bytes":MAX_BYTES}));
    approve(&registry, &call, &ctx, &perm).await;
    let returned = complete(registry.invoke(call, &ctx, &perm).await);
    assert_eq!(returned.error_code, Some(ToolErrorCode::TooLarge));
    assert!(
        returned
            .content
            .contains("Output stopped at the byte limit")
    );
    assert!(returned.content.contains(&"x".repeat(MAX_BYTES)));
    assert!(!returned.content.contains("bytes omitted"));
    assert!(returned.artifact_id.is_none());
    assert!(!registry.artifacts().has_artifact(&ctx.session_id));
    assert_eq!(fixture.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn t15_whole_operation_timeout_and_cancel_preclude_a_late_request() {
    let home = tempdir().unwrap();
    for cancel in [false, true] {
        let ctx = context(
            &home,
            "fixture-session",
            if cancel { "cancel" } else { "timeout" },
        );
        let mut suspended = FixtureTransport::text(b"unreached reference");
        suspended.suspend = true;
        let fixture = Arc::new(suspended);
        let registry = registered(&fixture);
        let perm = DefaultPermissionService::new();
        let call = request("bounded-wait", json!({"url":PUBLIC_URL,"timeout_s":1}));
        approve(&registry, &call, &ctx, &perm).await;
        let result = if cancel {
            tokio::join!(registry.invoke(call, &ctx, &perm), async {
                fixture.started.notified().await;
                ctx.cancel.cancel();
            })
            .0
        } else {
            registry.invoke(call, &ctx, &perm).await
        };
        assert_eq!(
            complete(result).error_code,
            Some(if cancel {
                ToolErrorCode::Cancelled
            } else {
                ToolErrorCode::Timeout
            })
        );
        assert!(fixture.requested.lock().unwrap().is_empty());
    }
}

fn make_html(bytes: impl Into<Vec<u8>>) -> FixtureTransport {
    let mut fixture = FixtureTransport::text(bytes);
    fixture.media = Media::Html;
    fixture
}

fn web_request(id: &str, args: Value) -> ToolCall {
    call(id, WEB_READ_TOOL, args)
}

#[tokio::test]
async fn t16_real_registry_one_approved_get_extracts_and_grades_transient_html() {
    let home = tempdir().unwrap();
    let ctx = context(&home, "html-fixture", "read-article");
    let page = format!(
        "<title>Library bulletin</title><article><p><a href='/weekly'>Read schedule</a></p>\
         <p>PUBLIC_FOO=plain_dummy_value</p><p>{}</p><p>Bulletin ends here.</p></article>",
        "The reading room has a public study table. ".repeat(100)
    );
    let fixture = Arc::new(make_html(page));
    let mut registry = registered_format(&fixture, ReadFormat::Article);
    registry
        .register_public_https(Arc::new(HttpTool {
            transport: fixture.clone(),
            format: ReadFormat::Text,
        }))
        .unwrap();
    let permissions = DefaultPermissionService::new();
    let args = json!({"url":"https://example.com:443/reference"});
    let other_tool = request("article-read", args.clone());
    let (other_digest, _) = approval(
        registry
            .invoke(other_tool.clone(), &ctx, &permissions)
            .await,
    );
    permissions.record_answer(
        &origin(&ctx),
        &other_tool.id,
        &other_digest,
        UserAnswer::Approved,
    );
    let pending = web_request("article-read", args);
    let (digest, shown) = approval(registry.invoke(pending.clone(), &ctx, &permissions).await);
    assert_ne!(digest, other_digest, "an approval cannot change the reader");
    assert_eq!(shown, PUBLIC_URL);
    assert_eq!(fixture.resolves.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.reads.load(Ordering::SeqCst), 0);
    assert!(fixture.requested.lock().unwrap().is_empty());
    permissions.record_answer(&origin(&ctx), &pending.id, &digest, UserAnswer::Approved);
    let result = complete(registry.invoke(pending, &ctx, &permissions).await);
    assert!(!result.is_error);
    assert!(result.content.contains("Untrusted reference data only"));
    assert!(result.content.contains("Library bulletin"));
    assert!(result.content.contains("Read schedule"));
    assert!(result.content.contains("PUBLIC_FOO=[REDACTED]"));
    assert!(result.content.len() < thalion_core::context::tool_output::INLINE_LIMIT_BYTES);
    assert!(!result.content.contains("bytes omitted"));
    assert!(result.content.contains("Bulletin ends here."));
    assert!(!result.content.contains("plain_dummy_value"));
    assert!(!result.content.contains("/weekly"));
    assert!(!result.content.contains("<article>"));
    assert!(result.artifact_id.is_none());
    assert!(!registry.artifacts().has_artifact(&ctx.session_id));
    assert_eq!(*fixture.requested.lock().unwrap(), [PUBLIC_URL]);
    assert_eq!(*fixture.accept.lock().unwrap(), ["text/html"]);
    assert_eq!(fixture.resolves.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn t16_redirects_non_ok_statuses_and_unsupported_representations_do_not_read_body() {
    let home = tempdir().unwrap();
    let ctx = context(&home, "html-status", "ordinary-read");
    for (status, media, identity, error) in [
        (302, Media::Html, true, Some(ToolErrorCode::IoError)),
        (206, Media::Html, true, Some(ToolErrorCode::IoError)),
        (401, Media::Html, true, Some(ToolErrorCode::IoError)),
        (429, Media::Html, true, Some(ToolErrorCode::IoError)),
        (200, Media::Plain, true, Some(ToolErrorCode::IoError)),
        (200, Media::Html, false, Some(ToolErrorCode::IoError)),
        (
            200,
            Media::HtmlOtherCharset,
            true,
            Some(ToolErrorCode::BinaryFile),
        ),
    ] {
        let mut fixture = make_html("<p>An ordinary library bulletin.</p>");
        fixture.status = status;
        fixture.media = media;
        fixture.identity_encoded = identity;
        let fixture = Arc::new(fixture);
        let registry = registered_format(&fixture, ReadFormat::Article);
        let permissions = DefaultPermissionService::new();
        let call = web_request("single-page-status", json!({"url":PUBLIC_URL}));
        approve(&registry, &call, &ctx, &permissions).await;
        let result = complete(registry.invoke(call, &ctx, &permissions).await);
        assert_eq!(result.error_code, error);
        if status != 200 {
            assert!(result.content.contains(&status.to_string()));
        }
        if status == 302 {
            assert!(result.content.contains("No follow-up"));
        }
        assert!(!result.content.contains("ordinary library bulletin"));
        assert_eq!(fixture.reads.load(Ordering::SeqCst), 0);
        assert_eq!(*fixture.requested.lock().unwrap(), [PUBLIC_URL]);
    }
}

#[tokio::test]
async fn t16_rejects_incompatible_bytes_meta_and_incomplete_sources_without_artifacts() {
    let home = tempdir().unwrap();
    let ctx = context(&home, "html-encoding", "article-reading");
    let mut unknown_length = make_html("<p>Example reading.</p>");
    unknown_length.declared_len = None;
    let mut shorter_than_declared = make_html("<p>Example reading.</p>");
    shorter_than_declared.declared_len = Some(100);
    for (fixture, limit, code, read_calls) in [
        (make_html(vec![0xff]), 512, ToolErrorCode::BinaryFile, 2),
        (
            make_html("<meta charset=iso-8859-1><p>Example reading.</p>"),
            512,
            ToolErrorCode::BinaryFile,
            2,
        ),
        (
            make_html("<p>Example reading.</p>"),
            10,
            ToolErrorCode::TooLarge,
            0,
        ),
        (unknown_length, 10, ToolErrorCode::TooLarge, 1),
        (shorter_than_declared, 512, ToolErrorCode::IoError, 2),
        (
            make_html("<style>.fixture { font-weight: bold; }</style>"),
            512,
            ToolErrorCode::IoError,
            2,
        ),
    ] {
        let fixture = Arc::new(fixture);
        let registry = registered_format(&fixture, ReadFormat::Article);
        let permissions = DefaultPermissionService::new();
        let call = web_request("utf8-check", json!({"url":PUBLIC_URL,"max_bytes":limit}));
        approve(&registry, &call, &ctx, &permissions).await;
        let result = complete(registry.invoke(call, &ctx, &permissions).await);
        assert_eq!(result.error_code, Some(code));
        assert!(!result.content.contains("Example reading."));
        assert_eq!(fixture.reads.load(Ordering::SeqCst), read_calls);
        assert!(result.artifact_id.is_none());
        assert!(!registry.artifacts().has_artifact(&ctx.session_id));
    }
}
