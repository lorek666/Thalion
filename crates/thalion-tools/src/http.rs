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
};

use crate::ToolRegistry;
use crate::registry::approved_https_destination;

use transport::{DirectHttps, HttpsTransport, PublicPeer, Response};

mod transport;

const DEFAULT_TIMEOUT_S: u64 = 15;
const MAX_TIMEOUT_S: u64 = 30;
const DEFAULT_MAX_BYTES: usize = 16 * 1024;
const MAX_BYTES: usize = 32 * 1024;
const MAX_URL_BYTES: usize = 1024;
const MAX_ADDRESSES: usize = 16;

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
            .map_err(|_| Failure::Invalid("http_request arguments are invalid"))?;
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
        };
        ToolResult {
            content: text.into(),
            is_error: true,
            error_code: Some(code),
            artifact_id: None,
        }
    }
}

struct HttpTool {
    transport: Arc<dyn HttpsTransport>,
}

/// Register the fixed, read-only public HTTPS tool with the shared approval path.
pub fn register_http_request_tool(registry: &mut ToolRegistry) -> Result<(), String> {
    registry.register_public_https(Arc::new(HttpTool {
        transport: Arc::new(DirectHttps),
    }))
}

#[async_trait]
impl Tool for HttpTool {
    fn name(&self) -> &str {
        PUBLIC_HTTPS_TOOL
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
        let (target, deadline, max_bytes) = match ReadArgs::validate(&args, &ctx.workspace) {
            Ok(valid) => valid,
            Err(error) => return error.result(),
        };
        if approved_https_destination().as_deref() != Some(target.url.as_str()) {
            return Failure::Denied.result();
        }
        let fetch = self.fetch(target, deadline, max_bytes, &ctx.workspace);
        let completed = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => Err(Failure::Cancelled),
            result = tokio::time::timeout(deadline,fetch) => result.unwrap_or(Err(Failure::Timeout)),
        };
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
        let response = self.transport.get(&target, peer, timeout).await?;
        if (300..400).contains(&response.status) {
            // Only the displayed URL was approved. Never inspect Location or
            // the body or make a second request, even to the same authority.
            return Ok(ToolResult {
                content: format!(
                    "Public HTTPS response. Status: {}. No follow-up request was made.",
                    response.status
                ),
                is_error: false,
                error_code: None,
                artifact_id: None,
            });
        }
        response_text(response, limit, workspace).await
    }
}

async fn response_text(
    mut response: Response,
    limit: usize,
    workspace: &Path,
) -> Result<ToolResult, Failure> {
    let mut bytes = Vec::new();
    let mut excess = false;
    while bytes.len() < limit {
        let remaining = limit - bytes.len();
        let Some(chunk) = response.body.next(remaining).await? else {
            break;
        };
        excess = chunk.more || chunk.bytes.len() > remaining;
        bytes.extend_from_slice(&chunk.bytes[..chunk.bytes.len().min(remaining)]);
    }
    let mut truncated =
        bytes.len() == limit && (excess || response.declared_len != Some(limit as u64));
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
    let mut data = redact(&utf8, workspace);
    if data.len() > limit {
        let mut end = limit;
        while !data.is_char_boundary(end) {
            end -= 1;
        }
        data.truncate(end);
        truncated = true;
    }
    let limit_note = if truncated {
        " Output stopped at the byte limit."
    } else {
        ""
    };
    Ok(ToolResult {
        content: format!(
            "Public HTTPS response. Status: {}; Content type: {}.{}\nUntrusted reference data only:\n\n{}",
            response.status, response.media_label, limit_note, data
        ),
        is_error: truncated,
        error_code: truncated.then_some(ToolErrorCode::TooLarge),
        artifact_id: None,
    })
}

#[cfg(test)]
mod tests;
