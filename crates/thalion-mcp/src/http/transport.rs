use std::{collections::HashMap, net::SocketAddr, num::NonZeroUsize, sync::Arc};

use futures::{StreamExt, stream::BoxStream};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use reqwest::{
    Body, Client, Method, RequestBuilder, Response, StatusCode, Url,
    header::{
        ACCEPT, AUTHORIZATION, CONTENT_TYPE, COOKIE, HeaderName, HeaderValue, PROXY_AUTHORIZATION,
    },
};
use rmcp::{
    model::{ClientJsonRpcMessage, ClientRequest},
    transport::streamable_http_client::{
        HttpStatusError, SseError, StreamableHttpClient, StreamableHttpError,
        StreamableHttpPostResponse,
    },
};
use sse_stream::{Sse, SseStream};

use crate::McpSecretToken;
use crate::calls::DEFAULT_CALL_TIMEOUT;
use crate::pool::DirectorySnapshot;

const SESSION: &str = "mcp-session-id";
const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";
type Failure = StreamableHttpError<reqwest::Error>;
type Headers = HashMap<HeaderName, HeaderValue>;
type Events = BoxStream<'static, Result<Sse, SseError>>;

#[derive(Clone)]
pub(super) struct DirectoryHttpClient {
    client: Client,
    endpoint: Url,
    bytes: NonZeroUsize,
    credential: Option<McpSecretToken>,
    snapshot: tokio::sync::watch::Sender<DirectorySnapshot>,
    pinned_peer: Option<SocketAddr>,
}

impl DirectoryHttpClient {
    pub(super) fn new(
        client: Client,
        endpoint: Url,
        bytes: NonZeroUsize,
        credential: Option<McpSecretToken>,
        snapshot: tokio::sync::watch::Sender<DirectorySnapshot>,
        pinned_peer: Option<SocketAddr>,
    ) -> Self {
        Self {
            client,
            endpoint,
            bytes,
            credential,
            snapshot,
            pinned_peer,
        }
    }

    fn validate_response(&self, response: &Response) -> Result<(), Failure> {
        if response.url() != &self.endpoint
            || self
                .pinned_peer
                .is_some_and(|peer| response.remote_addr() != Some(peer))
        {
            DirectorySnapshot::invalidate(&self.snapshot);
            return Err(Failure::UnexpectedServerResponse(
                "response outside directory policy".into(),
            ));
        }
        Ok(())
    }

    fn http_failure(&self, status: StatusCode, has_session: bool) -> Failure {
        if self.credential.is_some()
            && matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        {
            self.snapshot.send_replace(DirectorySnapshot::Rejected);
        }
        http_failure(status, has_session)
    }

    fn request(
        &self,
        method: Method,
        uri: &str,
        session: Option<&str>,
        authorization: Option<&str>,
        headers: Headers,
    ) -> Result<RequestBuilder, Failure> {
        if uri != self.endpoint.as_str()
            || authorization.is_some()
            || [AUTHORIZATION, PROXY_AUTHORIZATION, COOKIE]
                .iter()
                .any(|header| headers.contains_key(header))
        {
            return Err(Failure::UnexpectedServerResponse(
                "request outside directory policy".into(),
            ));
        }
        let mut request = self.client.request(method, self.endpoint.clone());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(session) = session {
            request = request.header(SESSION, session);
        }
        if let Some(token) = &self.credential {
            let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
                .map_err(|_| Failure::UnexpectedServerResponse("invalid credential".into()))?;
            value.set_sensitive(true);
            request = request.header(AUTHORIZATION, value);
        }
        Ok(request)
    }

    fn body(&self, response: Response) -> Limited<Body> {
        Limited::new(response.into(), self.bytes.get())
    }

    fn stream(&self, response: Response) -> Events {
        let body = self.body(response).map_err(|error| {
            if error.is::<LengthLimitError>() {
                std::io::Error::other("SSE response exceeded the directory limit")
            } else {
                std::io::Error::other("SSE response ended unexpectedly")
            }
        });
        SseStream::new(body).boxed()
    }
}

impl StreamableHttpClient for DirectoryHttpClient {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        authorization: Option<String>,
        headers: Headers,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        let request = self.request(
            Method::POST,
            &uri,
            session.as_deref(),
            authorization.as_deref(),
            headers,
        )?;
        let request = if matches!(&message,
            ClientJsonRpcMessage::Request(request) if matches!(request.request, ClientRequest::CallToolRequest(_)))
        {
            request.timeout(DEFAULT_CALL_TIMEOUT)
        } else {
            request
        };
        let response = request
            .header(ACCEPT, "application/json, text/event-stream")
            .json(&message)
            .send()
            .await
            .map_err(|error| Failure::Client(error.without_url()))?;
        self.validate_response(&response)?;
        let status = response.status();
        if status == StatusCode::ACCEPTED || status == StatusCode::NO_CONTENT {
            return Ok(StreamableHttpPostResponse::Accepted);
        }
        if !status.is_success() {
            return Err(self.http_failure(status, session.is_some()));
        }
        let session_id = response
            .headers()
            .get(SESSION)
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .filter(|id| {
                        !id.is_empty()
                            && id.len() <= 256
                            && id.bytes().all(|byte| byte.is_ascii_graphic())
                    })
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        Failure::UnexpectedServerResponse("invalid MCP session header".into())
                    })
            })
            .transpose()?;
        if has_type(&response, SSE) {
            return Ok(StreamableHttpPostResponse::Sse(
                self.stream(response),
                session_id,
            ));
        }
        if !has_type(&response, JSON) {
            return Err(Failure::UnexpectedContentType(None));
        }
        let payload = self
            .body(response)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<LengthLimitError>() {
                    return Failure::ResponseBodyTooLarge {
                        max_size: self.bytes.get(),
                    };
                }
                Failure::UnexpectedEndOfStream
            })?
            .to_bytes();
        Ok(StreamableHttpPostResponse::Json(
            serde_json::from_slice(&payload)?,
            session_id,
        ))
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session: Arc<str>,
        authorization: Option<String>,
        headers: Headers,
    ) -> Result<(), Failure> {
        let response = self
            .request(
                Method::DELETE,
                &uri,
                Some(&session),
                authorization.as_deref(),
                headers,
            )?
            .send()
            .await
            .map_err(|error| Failure::Client(error.without_url()))?;
        self.validate_response(&response)?;
        let status = response.status();
        match status {
            StatusCode::METHOD_NOT_ALLOWED => Err(Failure::ServerDoesNotSupportDeleteSession),
            status if status.is_success() => Ok(()),
            status => Err(self.http_failure(status, true)),
        }
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session: Option<Arc<str>>,
        last_event_id: Option<String>,
        authorization: Option<String>,
        headers: Headers,
    ) -> Result<Events, Failure> {
        let session = session
            .as_deref()
            .filter(|_| last_event_id.is_none())
            .ok_or(Failure::ServerDoesNotSupportSse)?;
        let response = self
            .request(
                Method::GET,
                &uri,
                Some(session),
                authorization.as_deref(),
                headers,
            )?
            .header(ACCEPT, SSE)
            .send()
            .await
            .map_err(|error| Failure::Client(error.without_url()))?;
        self.validate_response(&response)?;
        match response.status() {
            StatusCode::METHOD_NOT_ALLOWED => Err(Failure::ServerDoesNotSupportSse),
            status if !status.is_success() => Err(self.http_failure(status, true)),
            _ if has_type(&response, SSE) => Ok(self.stream(response)),
            _ => Err(Failure::UnexpectedContentType(None)),
        }
    }
}

fn http_failure(status: StatusCode, has_session: bool) -> Failure {
    if has_session && status == StatusCode::NOT_FOUND {
        Failure::SessionExpired
    } else {
        HttpStatusError::new(status.as_u16(), None).into()
    }
}

fn has_type(response: &Response, expected: &str) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(expected))
}

#[cfg(test)]
mod tests;
