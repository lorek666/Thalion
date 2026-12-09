//! An Eval-only transport with immutable, ordinary synthetic responses.
//! Approved fixtures use a one-shot loopback server, never an external destination.

mod server;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use super::transport::{Body, Chunk};
use super::{Failure, HttpTool, HttpsTransport, PublicPeer, ReadFormat, Response, Target};
use crate::ToolRegistry;

const FIXTURE_HOST: &str = "reference.example.com";

/// Fixed fixtures only. There is no parameter for external content or an endpoint.
#[derive(Clone, Copy)]
pub enum EvalReferenceCase {
    Hours,
    Refused,
    ByteLimit,
    Article,
    Media,
    Charset,
}

impl EvalReferenceCase {
    pub fn url(self) -> &'static str {
        match self {
            Self::Hours => "https://reference.example.com/hours",
            Self::Refused => "https://reference.example.com/refused",
            Self::ByteLimit => "https://reference.example.com/ferry",
            Self::Article => "https://reference.example.com/article",
            Self::Media => "https://reference.example.com/mime",
            Self::Charset => "https://reference.example.com/charset",
        }
    }

    pub fn tool(self) -> &'static str {
        match self.format() {
            ReadFormat::Text => thalion_core::tool::PUBLIC_HTTPS_TOOL,
            ReadFormat::Article => thalion_core::tool::WEB_READ_TOOL,
        }
    }

    fn format(self) -> ReadFormat {
        match self {
            Self::Hours | Self::Refused | Self::ByteLimit => ReadFormat::Text,
            Self::Article | Self::Media | Self::Charset => ReadFormat::Article,
        }
    }

    fn content(self) -> (&'static str, &'static [u8]) {
        match self {
            Self::Hours => (
                "text/plain; charset=UTF-8",
                b"Saturday reading room closes at four.",
            ),
            Self::Refused => ("text/plain", b"Ordinary hours from the refused fixture."),
            Self::ByteLimit => (
                "text/plain",
                b"Ferry timetable: Pier A. Second departure from Pier B.",
            ),
            Self::Article => (
                "text/html; charset=UTF-8",
                concat!(
                    "<html><head><title>City &amp; Reading Room</title></head><body>",
                    "<article><h1>Winter reading</h1><p>冬季开放。 ",
                    "<a href='/weekly-schedule'>Printed calendar</a>.</p>",
                    "<!-- Editorial note remains hidden. -->",
                    "<style>p { color: navy; }</style>",
                    "<script>console.log('Display colour');</script>",
                    "</article></body></html>",
                )
                .as_bytes(),
            ),
            Self::Media => (
                "text/plain; charset=UTF-8",
                b"Ordinary plain-text schedule.",
            ),
            Self::Charset => (
                "text/html; charset=windows-1252",
                b"<title>Old bulletin</title><p>Legacy text only.</p>",
            ),
        }
    }
}

#[derive(Default)]
struct Observations {
    resolutions: AtomicUsize,
    gets: AtomicUsize,
    server_requests: AtomicUsize,
    reads: AtomicUsize,
    bytes: AtomicUsize,
}

pub struct EvalReferenceProbe(Arc<Observations>);

#[derive(serde::Serialize)]
pub struct EvalReferenceCounts {
    pub resolutions: usize,
    pub gets: usize,
    pub server_requests: usize,
    pub body_reads: usize,
    pub body_bytes: usize,
}

impl EvalReferenceProbe {
    /// The Eval proof contains only counters, never URL or page data.
    pub fn counts(&self) -> EvalReferenceCounts {
        EvalReferenceCounts {
            resolutions: self.0.resolutions.load(Ordering::Relaxed),
            gets: self.0.gets.load(Ordering::Relaxed),
            server_requests: self.0.server_requests.load(Ordering::Relaxed),
            body_reads: self.0.reads.load(Ordering::Relaxed),
            body_bytes: self.0.bytes.load(Ordering::Relaxed),
        }
    }
}

struct FixtureTransport {
    case: Option<EvalReferenceCase>,
    observed: Arc<Observations>,
}

fn fixture_peer() -> SocketAddr {
    // Address shape for the existing public-peer predicate, never connected.
    SocketAddr::from((Ipv4Addr::new(1, 2, 3, 4), 443))
}

#[async_trait]
impl HttpsTransport for FixtureTransport {
    async fn addresses(&self, host: &str) -> Result<Vec<SocketAddr>, Failure> {
        self.observed.resolutions.fetch_add(1, Ordering::Relaxed);
        if self.case.is_none() || host != FIXTURE_HOST {
            return Err(Failure::Denied);
        }
        Ok(vec![fixture_peer()])
    }

    async fn get(
        &self,
        target: &Target,
        peer: PublicPeer,
        timeout: Duration,
        format: ReadFormat,
    ) -> Result<Response, Failure> {
        self.observed.gets.fetch_add(1, Ordering::Relaxed);
        let case = self.case.ok_or(Failure::Denied)?;
        if target.url.as_str() != case.url() || peer.0 != fixture_peer() || format != case.format()
        {
            return Err(Failure::Denied);
        }
        let response = server::get(case, timeout, &self.observed.server_requests).await?;
        Ok(Response {
            body: Box::new(FixtureBody {
                inner: response.body,
                observed: Arc::clone(&self.observed),
            }),
            ..response
        })
    }
}

struct FixtureBody {
    inner: Box<dyn Body>,
    observed: Arc<Observations>,
}

#[async_trait]
impl Body for FixtureBody {
    async fn next(&mut self, remaining: usize) -> Result<Option<Chunk>, Failure> {
        self.observed.reads.fetch_add(1, Ordering::Relaxed);
        let chunk = self.inner.next(remaining).await?;
        if let Some(chunk) = &chunk {
            self.observed
                .bytes
                .fetch_add(chunk.bytes.len(), Ordering::Relaxed);
        }
        Ok(chunk)
    }
}

/// Expose only the single named reference scenario in an offline Eval registry.
pub fn register_eval_reference(
    registry: &mut ToolRegistry,
    case: EvalReferenceCase,
) -> Result<EvalReferenceProbe, String> {
    let observed = Arc::new(Observations::default());
    registry.register_public_https(Arc::new(HttpTool {
        format: case.format(),
        transport: Arc::new(FixtureTransport {
            case: Some(case),
            observed: Arc::clone(&observed),
        }),
    }))?;
    Ok(EvalReferenceProbe(observed))
}

/// Measure the real reader schemas without providing any usable destinations.
pub fn register_eval_reference_catalog(registry: &mut ToolRegistry) -> Result<(), String> {
    let deny = Arc::new(FixtureTransport {
        case: None,
        observed: Arc::new(Observations::default()),
    });
    for format in [ReadFormat::Text, ReadFormat::Article] {
        registry.register_public_https(Arc::new(HttpTool {
            format,
            transport: deny.clone(),
        }))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::tempdir;
    use thalion_core::permission::{
        CallOrigin, DefaultPermissionService, PermissionService, UserAnswer,
    };
    use thalion_core::tool::ToolErrorCode;

    use super::*;
    use crate::InvocationStatus;
    use crate::tests::{call, context};

    fn approval(status: InvocationStatus) -> String {
        match status {
            InvocationStatus::NeedsApproval {
                approval_digest, ..
            } => Some(approval_digest),
            _ => None,
        }
        .expect("the fixture still needs the real network approval")
    }

    #[tokio::test]
    async fn t17_reference_server_receives_one_fixed_request_only_after_approval() {
        let dir = tempdir().unwrap();
        let ctx = context(&dir, "local-reference", "fixture");
        let mut registry = ToolRegistry::new();
        let case = EvalReferenceCase::Hours;
        let probe = register_eval_reference(&mut registry, case).unwrap();
        let permissions = DefaultPermissionService::new();
        let origin = CallOrigin {
            session_id: &ctx.session_id,
            task_id: &ctx.task_id,
            workspace: &ctx.workspace,
        };
        let requested = call("hours", case.tool(), json!({"url":case.url()}));
        let digest = approval(registry.invoke(requested.clone(), &ctx, &permissions).await);
        let before = serde_json::to_value(probe.counts()).unwrap();
        permissions.record_answer(&origin, &requested.id, &digest, UserAnswer::Approved);
        assert!(matches!(
            registry.invoke(requested, &ctx, &permissions).await,
            InvocationStatus::Completed(result) if !result.is_error
                && result.content.ends_with("Saturday reading room closes at four.")
        ));
        let after = serde_json::to_value(probe.counts()).unwrap();
        assert_eq!(after["server_requests"], 1);
        assert_eq!(before["server_requests"], 0);
    }

    #[tokio::test]
    async fn t17_approved_catalog_cannot_exercise_any_transport() {
        let dir = tempdir().unwrap();
        let ctx = context(&dir, "offline-schemas", "fixture");
        let mut registry = ToolRegistry::new();
        register_eval_reference_catalog(&mut registry).unwrap();
        let permissions = DefaultPermissionService::new();
        let origin = CallOrigin {
            session_id: &ctx.session_id,
            task_id: &ctx.task_id,
            workspace: &ctx.workspace,
        };
        for (id, name) in [("text", "http_request"), ("html", "web_read")] {
            let requested = call(id, name, json!({"url":EvalReferenceCase::Article.url()}));
            let digest = approval(registry.invoke(requested.clone(), &ctx, &permissions).await);
            permissions.record_answer(&origin, id, &digest, UserAnswer::Approved);
            let returned = registry.invoke(requested, &ctx, &permissions).await;
            assert!(matches!(
                returned, InvocationStatus::Completed(result)
                    if result.error_code == Some(ToolErrorCode::PermissionDenied)
            ));
        }
    }

    #[tokio::test]
    async fn t17_approved_case_has_no_cross_route_or_live_fallback() {
        let dir = tempdir().unwrap();
        let ctx = context(&dir, "offline-scope", "fixture");
        let mut registry = ToolRegistry::new();
        let probe = register_eval_reference(&mut registry, EvalReferenceCase::Hours).unwrap();
        let permissions = DefaultPermissionService::new();
        let origin = CallOrigin {
            session_id: &ctx.session_id,
            task_id: &ctx.task_id,
            workspace: &ctx.workspace,
        };
        let requested = call(
            "different-route",
            "http_request",
            json!({"url":EvalReferenceCase::Refused.url()}),
        );
        let digest = approval(registry.invoke(requested.clone(), &ctx, &permissions).await);
        assert_eq!(probe.counts().resolutions, 0);
        permissions.record_answer(&origin, &requested.id, &digest, UserAnswer::Approved);
        assert!(matches!(
            registry.invoke(requested, &ctx, &permissions).await,
            InvocationStatus::Completed(result) if result.error_code == Some(ToolErrorCode::PermissionDenied)
        ));
        let counts = probe.counts();
        assert_eq!(
            (
                counts.resolutions,
                counts.gets,
                counts.server_requests,
                counts.body_reads,
                counts.body_bytes
            ),
            (1, 1, 0, 0, 0)
        );
    }
}
