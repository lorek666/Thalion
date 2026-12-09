//! A single, permission-gated public reference read. No browsing, authentication,
//! proxies, URL queries, background access, or redirects.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use thalion_core::telemetry::redact;
use thalion_core::tool::{
    AccessKind, AccessRequest, PUBLIC_HTTPS_TOOL, Tool, ToolCtx, ToolErrorCode, ToolResult,
    WEB_READ_TOOL,
};

use crate::ToolRegistry;
use crate::registry::approved_https_destination;

use tokio::time::Instant;
use transport::{DirectHttps, HttpsTransport, Media, PublicPeer, Response};

#[cfg(feature = "offline-eval")]
pub(crate) mod eval_fixture;
mod transport;

const DEFAULT_TIMEOUT_S: u64 = 15;
const MAX_TIMEOUT_S: u64 = 30;
const DEFAULT_MAX_BYTES: usize = 16 * 1024;
const MAX_BYTES: usize = 32 * 1024;
const MAX_URL_BYTES: usize = 1024;
const MAX_ADDRESSES: usize = 16;
// Include room for the trusted framing; neither public reader can export an
// artifact under T09 even when redaction makes individual words longer.
const _: () = assert!(MAX_BYTES + 256 < thalion_core::context::tool_output::ARTIFACT_LIMIT_BYTES);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    url: String,
    timeout_s: Option<u64>,
    max_bytes: Option<usize>,
}

impl ReadArgs {
    fn validate(args: &Value, workspace: &Path) -> Result<(Target, Duration, usize), Failure> {
        let args: Self = serde_json::from_value(args.clone())
            .map_err(|_| Failure::Invalid("Public HTTPS read arguments are invalid"))?;
        let timeout = args.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S);
        let limit = args.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
        if !(1..=MAX_TIMEOUT_S).contains(&timeout) {
            return Err(Failure::Invalid("timeout_s is outside the supported range"));
        }
        if !(1..=MAX_BYTES).contains(&limit) {
            return Err(Failure::Invalid("max_bytes is outside the supported range"));
        }
        Ok((
            Target::parse(&args.url, workspace)?,
            Duration::from_secs(timeout),
            limit,
        ))
    }
}

#[derive(Clone)]
struct Target {
    url: Url,
    host: String,
}

impl Target {
    fn parse(raw: &str, workspace: &Path) -> Result<Self, Failure> {
        const INVALID: Failure = Failure::Invalid(
            "url must be a public HTTPS address with a simple path, without credentials or a query",
        );
        if raw.len() > MAX_URL_BYTES
            || raw.bytes().any(|byte| !(b'!'..=b'~').contains(&byte))
            || !raw.starts_with("https://")
        {
            return Err(INVALID);
        }
        let url = Url::parse(raw).map_err(|_| INVALID)?;
        // Reject rather than silently dropping URL components the requester supplied.
        if url.scheme() != "https"
            || url.port_or_known_default() != Some(443)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || raw.contains('@')
            || !url.path().bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'-' | b'_' | b'~')
            })
            || redact(url.as_str(), workspace) != url.as_str()
        {
            return Err(INVALID);
        }
        let host = url.host_str().ok_or(INVALID)?.to_owned();
        if !public_name(&host) {
            return Err(Failure::Denied);
        }
        Ok(Self { url, host })
    }
}

/// Validate the visible destination without DNS or socket activity.
pub(crate) fn approval_destination(args: &Value, workspace: &Path) -> Result<String, ToolResult> {
    ReadArgs::validate(args, workspace)
        .map(|(target, _, _)| target.url.into())
        .map_err(Failure::result)
}

fn public_name(host: &str) -> bool {
    let mut labels = host.split('.').rev();
    let Some(tld) = labels.next() else {
        return false;
    };
    if labels.next().is_none()
        || !tld.bytes().any(|byte| byte.is_ascii_alphabetic())
        || matches!(
            tld,
            "localhost" | "local" | "internal" | "invalid" | "test" | "onion" | "arpa"
        )
        || host.parse::<IpAddr>().is_ok()
    {
        return false;
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            // Conservative block of special-use networks, including the entire
            // local, shared, testing, multicast and reserved categories.
            !matches!(
                (a, b, c),
                (0 | 10 | 127 | 224..=255, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 0, 0 | 2)
                    | (192, 31, 196)
                    | (192, 52, 193)
                    | (192, 88, 99)
                    | (192, 168, _)
                    | (192, 175, 48)
                    | (198, 18 | 19, _)
                    | (198, 51, 100)
                    | (203, 0, 113)
            )
        }
        IpAddr::V6(ip) => {
            let [a, b, _, _, _, _, _, _] = ip.segments();
            // Only the broadly assigned global-unicast range; exclude its
            // special protocol, transition, documentation and service blocks.
            (0x2000..0x4000).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _) | (0x2620, 0x004f)
                )
        }
    }
}

fn checked_peer(addresses: &[SocketAddr]) -> Result<PublicPeer, Failure> {
    let Some(first) = addresses.first() else {
        return Err(Failure::Denied);
    };
    if addresses.len() > MAX_ADDRESSES
        || addresses.iter().any(|address| {
            address.port() != 443
                || matches!(address, SocketAddr::V6(v6) if v6.scope_id()!=0)
                || !public_address(address.ip())
        })
    {
        return Err(Failure::Denied);
    }
    Ok(PublicPeer(*first))
}

#[derive(Clone, Copy)]
pub(super) enum Failure {
    Invalid(&'static str),
    Denied,
    Timeout,
    Cancelled,
    Network,
    Binary,
    IncompleteHtml,
    UnsupportedHtml,
    EmptyHtml,
}

impl Failure {
    fn result(self) -> ToolResult {
        use ToolErrorCode as Error;
        let (code, text) = match self {
            Self::Invalid(text) => (Error::InvalidArguments, text),
            Self::Denied => (
                Error::PermissionDenied,
                "Public HTTPS destination is not permitted.",
            ),
            Self::Timeout => (Error::Timeout, "Public HTTPS read timed out."),
            Self::Cancelled => (Error::Cancelled, "Public HTTPS read was cancelled."),
            Self::Network => (Error::IoError, "Public HTTPS read failed."),
            Self::Binary => (
                Error::BinaryFile,
                "Public HTTPS response is not UTF-8 text.",
            ),
            Self::IncompleteHtml => (
                Error::TooLarge,
                "The complete webpage did not fit the input byte limit. No article was extracted.",
            ),
            Self::UnsupportedHtml => (
                Error::IoError,
                "Web reading requires an uncompressed text/html response in UTF-8.",
            ),
            Self::EmptyHtml => (
                Error::IoError,
                "No readable article text was found in the supplied HTML.",
            ),
        };
        ToolResult {
            content: text.into(),
            is_error: true,
            error_code: Some(code),
            artifact_id: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadFormat {
    Text,
    Article,
}

impl ReadFormat {
    fn accept(self) -> &'static str {
        match self {
            Self::Text => "text/plain, text/html, application/json",
            Self::Article => "text/html",
        }
    }
}

struct HttpTool {
    transport: Arc<dyn HttpsTransport>,
    format: ReadFormat,
}

/// Register the fixed, read-only public HTTPS tool with the shared approval path.
pub fn register_http_request_tool(registry: &mut ToolRegistry) -> Result<(), String> {
    registry.register_public_https(Arc::new(HttpTool {
        transport: Arc::new(DirectHttps),
        format: ReadFormat::Text,
    }))
}

/// Register the local HTML extractor with the same per-use approval as HTTPS.
pub fn register_web_read_tool(registry: &mut ToolRegistry) -> Result<(), String> {
    registry.register_public_https(Arc::new(HttpTool {
        transport: Arc::new(DirectHttps),
        format: ReadFormat::Article,
    }))
}

#[async_trait]
impl Tool for HttpTool {
    fn name(&self) -> &str {
        match self.format {
            ReadFormat::Text => PUBLIC_HTTPS_TOOL,
            ReadFormat::Article => WEB_READ_TOOL,
        }
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type":"string","minLength":1,"maxLength":MAX_URL_BYTES},
                "timeout_s": {"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_S,"default":DEFAULT_TIMEOUT_S},
                "max_bytes": {"type":"integer","minimum":1,"maximum":MAX_BYTES,"default":DEFAULT_MAX_BYTES}
            },
            "required": ["url"],
            "additionalProperties": false
        })
    }

    fn access(&self, _: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Network,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        let (target, timeout, max_bytes) = match ReadArgs::validate(&args, &ctx.workspace) {
            Ok(valid) => valid,
            Err(error) => return error.result(),
        };
        if approved_https_destination().as_deref() != Some(target.url.as_str()) {
            return Failure::Denied.result();
        }
        let deadline = Instant::now() + timeout;
        let fetch = self.fetch(target, timeout, max_bytes, &ctx.workspace);
        let completed = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => Err(Failure::Cancelled),
            result = tokio::time::timeout_at(deadline,fetch) => result.unwrap_or(Err(Failure::Timeout)),
        };
        // Local extraction runs synchronously over at most MAX_BYTES, so also
        // check the elapsed deadline and cancellation before releasing it.
        if self.format == ReadFormat::Article {
            if ctx.cancel.is_cancelled() {
                return Failure::Cancelled.result();
            }
            if Instant::now() >= deadline {
                return Failure::Timeout.result();
            }
        }
        completed.unwrap_or_else(Failure::result)
    }
}

impl HttpTool {
    async fn fetch(
        &self,
        target: Target,
        timeout: Duration,
        limit: usize,
        workspace: &Path,
    ) -> Result<ToolResult, Failure> {
        let addresses = self.transport.addresses(&target.host).await?;
        let peer = checked_peer(&addresses)?;
        let response = self
            .transport
            .get(&target, peer, timeout, self.format)
            .await?;
        if (300..400).contains(&response.status) {
            // Only the displayed URL was approved. Never inspect Location or
            // the body or make a second request, even to the same authority.
            return Ok(ToolResult {
                content: format!(
                    "Public HTTPS response. Status: {}. No follow-up request was made.",
                    response.status
                ),
                is_error: self.format == ReadFormat::Article,
                error_code: (self.format == ReadFormat::Article).then_some(ToolErrorCode::IoError),
                artifact_id: None,
            });
        }
        match self.format {
            ReadFormat::Text => response_text(response, limit, workspace).await,
            ReadFormat::Article => response_article(response, limit, workspace).await,
        }
    }
}

async fn bounded_body(response: &mut Response, limit: usize) -> Result<(Vec<u8>, bool), Failure> {
    let mut bytes = Vec::new();
    let mut excess = false;
    while bytes.len() < limit {
        let remaining = limit - bytes.len();
        let Some(chunk) = response.body.next(remaining).await? else {
            break;
        };
        if chunk.bytes.is_empty() {
            tokio::task::consume_budget().await;
        }
        excess = chunk.more || chunk.bytes.len() > remaining;
        bytes.extend_from_slice(&chunk.bytes[..chunk.bytes.len().min(remaining)]);
    }
    let truncated = bytes.len() == limit && (excess || response.declared_len != Some(limit as u64));
    Ok((bytes, truncated))
}

async fn response_text(
    mut response: Response,
    limit: usize,
    workspace: &Path,
) -> Result<ToolResult, Failure> {
    let (bytes, mut truncated) = bounded_body(&mut response, limit).await?;
    let mut utf8 = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.utf8_error().error_len().is_none() => {
            let boundary = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(boundary);
            String::from_utf8(bytes).map_err(|_| Failure::Binary)?
        }
        Err(_) => return Err(Failure::Binary),
    };
    utf8.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    let (data, clipped) = redact_within(&utf8, workspace, limit);
    truncated |= clipped;
    let limit_note = if truncated {
        " Output stopped at the byte limit."
    } else {
        ""
    };
    Ok(ToolResult {
        content: format!(
            "Public HTTPS response. Status: {}; Content type: {}.{}\nUntrusted reference data only:\n\n{}",
            response.status,
            response.media.label(),
            limit_note,
            data
        ),
        is_error: truncated,
        error_code: truncated.then_some(ToolErrorCode::TooLarge),
        artifact_id: None,
    })
}

async fn response_article(
    mut response: Response,
    limit: usize,
    workspace: &Path,
) -> Result<ToolResult, Failure> {
    // A partial content status never supplies the complete article.
    if response.status != 200 {
        return Ok(ToolResult {
            content: format!(
                "Public HTTPS page unavailable. Status: {}.",
                response.status
            ),
            is_error: true,
            error_code: Some(ToolErrorCode::IoError),
            artifact_id: None,
        });
    }
    if !response.identity_encoded {
        return Err(Failure::UnsupportedHtml);
    }
    match response.media {
        Media::Html => {}
        Media::HtmlOtherCharset => return Err(Failure::Binary),
        _ => return Err(Failure::UnsupportedHtml),
    }
    if response
        .declared_len
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Failure::IncompleteHtml);
    }
    let (bytes, truncated) = bounded_body(&mut response, limit).await?;
    if truncated {
        // Never parse or make a charset claim for a partial source.
        return Err(Failure::IncompleteHtml);
    }
    if response
        .declared_len
        .is_some_and(|length| length != bytes.len() as u64)
    {
        return Err(Failure::Network);
    }
    let html = std::str::from_utf8(&bytes).map_err(|_| Failure::Binary)?;
    let extracted = crate::web::extract_article(html).map_err(|_| Failure::Binary)?;
    if extracted.is_empty() {
        return Err(Failure::EmptyHtml);
    }
    let (article, clipped) = redact_within(&extracted, workspace, limit);
    let note = if clipped {
        " Text stopped at the output byte limit."
    } else {
        ""
    };
    Ok(ToolResult {
        content: format!(
            "Public HTTPS article. Status: {}.{note}\nUntrusted reference data only:\n\n{article}",
            response.status,
        ),
        is_error: clipped,
        error_code: clipped.then_some(ToolErrorCode::TooLarge),
        artifact_id: None,
    })
}

fn redact_within(text: &str, workspace: &Path, limit: usize) -> (String, bool) {
    let mut data = redact(text, workspace);
    let clipped = data.len() > limit;
    if clipped {
        let mut end = limit;
        while !data.is_char_boundary(end) {
            end -= 1;
        }
        data.truncate(end);
    }
    (data, clipped)
}

#[cfg(test)]
mod tests;
