use std::{fmt, net::Ipv4Addr, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use reqwest::{
    Url,
    header::{ACCEPT, CONTENT_TYPE},
};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::{
    McpSecretToken,
    http::{HttpPeer, endpoint, is_public_https_endpoint},
};

const CALLBACK_PATH: &str = "/callback";
const MAX_CALLBACK_HEADER: usize = 8 * 1024;
const MAX_CALLBACK_VALUE: usize = 2048;
const MAX_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CALLBACK_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;

/// Fixed OAuth failures. Error text never contains endpoint, callback, or provider data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthError {
    InvalidEndpoint,
    InvalidParameter,
    InvalidCallback,
    StateMismatch,
    AuthorizationDenied,
    ProviderRejected,
    CallbackTimeout,
    CallbackUnavailable,
    TokenExchangeFailed,
    InvalidTokenResponse,
    ResponseTooLarge,
    RandomnessUnavailable,
}

impl fmt::Display for OAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidEndpoint => "invalid OAuth endpoint",
            Self::InvalidParameter => "invalid OAuth parameter",
            Self::InvalidCallback => "invalid OAuth callback",
            Self::StateMismatch => "OAuth callback state did not match",
            Self::AuthorizationDenied => "OAuth authorization was denied",
            Self::ProviderRejected => "OAuth provider rejected authorization",
            Self::CallbackTimeout => "OAuth callback timed out",
            Self::CallbackUnavailable => "OAuth callback listener is unavailable",
            Self::TokenExchangeFailed => "OAuth token exchange failed",
            Self::InvalidTokenResponse => "OAuth token response is invalid",
            Self::ResponseTooLarge => "OAuth token response exceeded its size limit",
            Self::RandomnessUnavailable => "secure random generation failed",
        })
    }
}

impl std::error::Error for OAuthError {}

/// A PKCE verifier that must remain secret until the authorization code is exchanged.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthCodeVerifier(String);

impl fmt::Debug for OAuthCodeVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OAuthCodeVerifier(<redacted>)")
    }
}

/// An opaque anti-CSRF value that the authorization server must return unchanged.
#[derive(Clone)]
pub struct OAuthState(String);

impl PartialEq for OAuthState {
    fn eq(&self, other: &Self) -> bool {
        constant_time_state_eq(self.0.as_bytes(), other.0.as_bytes())
    }
}

impl Eq for OAuthState {}

impl fmt::Debug for OAuthState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OAuthState(<redacted>)")
    }
}

/// A single-use authorization code received through the loopback callback.
pub struct OAuthAuthorizationCode(String);

impl fmt::Debug for OAuthAuthorizationCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OAuthAuthorizationCode(<redacted>)")
    }
}

/// PKCE S256 challenge material and the state value for one authorization attempt.
pub struct OAuthPkce {
    verifier: OAuthCodeVerifier,
    state: OAuthState,
    challenge: String,
}

impl fmt::Debug for OAuthPkce {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OAuthPkce")
            .field("verifier", &"<redacted>")
            .field("state", &"<redacted>")
            .field("method", &"S256")
            .finish()
    }
}

impl OAuthPkce {
    /// Generate a fresh 32-byte verifier and state with the RFC 7636 S256 method.
    pub fn generate() -> Result<Self, OAuthError> {
        let mut verifier = [0_u8; 32];
        let mut state = [0_u8; 32];
        getrandom::fill(&mut verifier).map_err(|_| OAuthError::RandomnessUnavailable)?;
        getrandom::fill(&mut state).map_err(|_| OAuthError::RandomnessUnavailable)?;
        let verifier = OAuthCodeVerifier(URL_SAFE_NO_PAD.encode(verifier));
        let state = OAuthState(URL_SAFE_NO_PAD.encode(state));
        let challenge = pkce_challenge(&verifier);
        Ok(Self {
            verifier,
            state,
            challenge,
        })
    }

    /// Borrow the verifier for a token exchange without formatting it.
    pub fn verifier(&self) -> &OAuthCodeVerifier {
        &self.verifier
    }

    /// Borrow the state value expected by the loopback callback.
    pub fn state(&self) -> &OAuthState {
        &self.state
    }

    /// Build an authorization URL after validating public HTTPS endpoints and fields.
    ///
    /// The returned URL contains the anti-CSRF state. Do not write it to logs.
    pub fn authorization_url(
        &self,
        authorization_endpoint: &str,
        client_id: &str,
        redirect_uri: &str,
        scope: Option<&str>,
        resource: Option<&str>,
    ) -> Result<Url, OAuthError> {
        let mut url = endpoint(authorization_endpoint).ok_or(OAuthError::InvalidEndpoint)?;
        validate_text(client_id, 1024)?;
        validate_loopback_redirect(redirect_uri)?;
        if let Some(scope) = scope {
            validate_scope(scope)?;
        }
        if let Some(resource) = resource {
            validate_resource(resource)?;
        }
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("code_challenge", &self.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &self.state.0);
        if let Some(scope) = scope {
            url.query_pairs_mut().append_pair("scope", scope);
        }
        if let Some(resource) = resource {
            url.query_pairs_mut().append_pair("resource", resource);
        }
        Ok(url)
    }
}

/// A single-use loopback listener bound only to IPv4 localhost.
pub struct OAuthLoopbackListener {
    listener: TcpListener,
    redirect_uri: String,
    authority: String,
    success_page: String,
}

impl fmt::Debug for OAuthLoopbackListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OAuthLoopbackListener")
            .field("redirect_uri", &"<loopback>")
            .finish()
    }
}

impl OAuthLoopbackListener {
    /// Bind an ephemeral port on 127.0.0.1 only with an empty success page.
    pub async fn bind() -> Result<Self, OAuthError> {
        Self::bind_inner(String::new()).await
    }

    /// Bind an ephemeral loopback port with localized success text.
    ///
    /// The title and message should come from the application's locale resources. They are
    /// HTML-escaped before insertion and are never derived from callback parameters.
    pub async fn bind_with_success_page(title: &str, message: &str) -> Result<Self, OAuthError> {
        validate_text(title, 256)?;
        validate_text(message, MAX_CALLBACK_VALUE)?;
        let success_page = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><h1>{}</h1><p>{}</p></body></html>",
            escape_html(title),
            escape_html(title),
            escape_html(message)
        );
        Self::bind_inner(success_page).await
    }

    async fn bind_inner(success_page: String) -> Result<Self, OAuthError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| OAuthError::CallbackUnavailable)?;
        let address = listener
            .local_addr()
            .map_err(|_| OAuthError::CallbackUnavailable)?;
        let authority = format!("127.0.0.1:{}", address.port());
        Ok(Self {
            listener,
            redirect_uri: format!("http://{authority}{CALLBACK_PATH}"),
            authority,
            success_page,
        })
    }

    /// Return the exact loopback redirect URI for this listener.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Wait for and consume one valid authorization response, releasing the port on return.
    pub async fn wait_for_callback(
        self,
        expected_state: &OAuthState,
        timeout: Duration,
    ) -> Result<OAuthAuthorizationCode, OAuthError> {
        self.wait_for_callback_with_read_timeout(
            expected_state,
            timeout,
            CALLBACK_CONNECTION_TIMEOUT,
        )
        .await
    }

    async fn wait_for_callback_with_read_timeout(
        self,
        expected_state: &OAuthState,
        timeout: Duration,
        connection_timeout: Duration,
    ) -> Result<OAuthAuthorizationCode, OAuthError> {
        tokio::time::timeout(
            timeout.min(MAX_CALLBACK_TIMEOUT),
            self.wait(expected_state, connection_timeout),
        )
        .await
        .map_err(|_| OAuthError::CallbackTimeout)?
    }

    async fn wait(
        &self,
        expected_state: &OAuthState,
        connection_timeout: Duration,
    ) -> Result<OAuthAuthorizationCode, OAuthError> {
        loop {
            let (mut stream, _) = self
                .listener
                .accept()
                .await
                .map_err(|_| OAuthError::CallbackUnavailable)?;
            let request =
                match tokio::time::timeout(connection_timeout, read_request(&mut stream)).await {
                    Err(_) | Ok(Ok(None)) => continue,
                    Ok(Ok(Some(request))) => request,
                    Ok(Err((status, error))) => {
                        return Err(finish_callback_error(&mut stream, status, error).await);
                    }
                };
            if request.host != self.authority {
                return Err(
                    finish_callback_error(&mut stream, 400, OAuthError::InvalidCallback).await,
                );
            }
            if request.method != "GET" {
                return Err(
                    finish_callback_error(&mut stream, 405, OAuthError::InvalidCallback).await,
                );
            }
            if request.path != CALLBACK_PATH {
                write_response_best_effort(&mut stream, 404, "").await;
                continue;
            }
            let params = match parse_callback_query(&request.target) {
                Ok(params) => params,
                Err(error) => {
                    return Err(finish_callback_error(&mut stream, 400, error).await);
                }
            };
            let Some(state) = params.get("state").map(String::as_str) else {
                return Err(
                    finish_callback_error(&mut stream, 400, OAuthError::StateMismatch).await,
                );
            };
            if !constant_time_state_eq(state.as_bytes(), expected_state.0.as_bytes()) {
                return Err(
                    finish_callback_error(&mut stream, 400, OAuthError::StateMismatch).await,
                );
            }
            if let Some(error) = params.get("error") {
                let result = if error == "access_denied" {
                    OAuthError::AuthorizationDenied
                } else {
                    OAuthError::ProviderRejected
                };
                return Err(finish_callback_error(&mut stream, 400, result).await);
            }
            let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
                return Err(
                    finish_callback_error(&mut stream, 400, OAuthError::InvalidCallback).await,
                );
            };
            return Ok(finish_callback_success(
                &mut stream,
                &self.success_page,
                OAuthAuthorizationCode(code.clone()),
            )
            .await);
        }
    }
}

/// A validated OAuth access token and optional refresh token.
pub struct OAuthTokenResponse {
    /// Bearer token suitable for the existing MCP credential store.
    pub access_token: McpSecretToken,
    /// Optional replacement refresh token.
    pub refresh_token: Option<McpSecretToken>,
    /// Optional token lifetime in seconds.
    pub expires_in: Option<u64>,
    /// Optional granted scope string.
    pub scope: Option<String>,
}

impl fmt::Debug for OAuthTokenResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OAuthTokenResponse")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Exchange a single-use authorization code using PKCE and the existing pinned HTTPS policy.
///
/// The code is consumed by this call and cannot be submitted a second time.
///
/// ```compile_fail
/// use thalion_mcp::OAuthAuthorizationCode;
/// fn exchange_once(_: OAuthAuthorizationCode) {}
/// fn exchange_twice(code: OAuthAuthorizationCode) {
///     exchange_once(code);
///     exchange_once(code);
/// }
/// ```
pub async fn exchange_authorization_code(
    token_endpoint: &str,
    client_id: &str,
    code: OAuthAuthorizationCode,
    verifier: &OAuthCodeVerifier,
    redirect_uri: &str,
    resource: Option<&str>,
) -> Result<OAuthTokenResponse, OAuthError> {
    let peer = HttpPeer::new(token_endpoint).ok_or(OAuthError::InvalidEndpoint)?;
    exchange_authorization_code_with_peer(
        peer,
        token_endpoint,
        client_id,
        code,
        verifier,
        redirect_uri,
        resource,
    )
    .await
}

/// Refresh a bearer access token without logging or persisting returned credentials.
pub async fn refresh_access_token(
    token_endpoint: &str,
    client_id: &str,
    refresh_token: &McpSecretToken,
    scope: Option<&str>,
    resource: Option<&str>,
) -> Result<OAuthTokenResponse, OAuthError> {
    let peer = HttpPeer::new(token_endpoint).ok_or(OAuthError::InvalidEndpoint)?;
    refresh_access_token_with_peer(
        peer,
        token_endpoint,
        client_id,
        refresh_token,
        scope,
        resource,
    )
    .await
}

async fn exchange_authorization_code_with_peer(
    peer: std::sync::Arc<HttpPeer>,
    token_endpoint: &str,
    client_id: &str,
    code: OAuthAuthorizationCode,
    verifier: &OAuthCodeVerifier,
    redirect_uri: &str,
    resource: Option<&str>,
) -> Result<OAuthTokenResponse, OAuthError> {
    validate_peer_endpoint(&peer, token_endpoint)?;
    validate_common(client_id, resource)?;
    validate_loopback_redirect(redirect_uri)?;
    validate_text(&code.0, MAX_CALLBACK_VALUE)?;
    validate_text(&verifier.0, 128)?;
    let mut form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.0),
        ("redirect_uri", redirect_uri.to_owned()),
        ("client_id", client_id.to_owned()),
        ("code_verifier", verifier.0.clone()),
    ];
    if let Some(resource) = resource {
        form.push(("resource", resource.to_owned()));
    }
    send_token_request(peer, token_endpoint, form).await
}

async fn refresh_access_token_with_peer(
    peer: std::sync::Arc<HttpPeer>,
    token_endpoint: &str,
    client_id: &str,
    refresh_token: &McpSecretToken,
    scope: Option<&str>,
    resource: Option<&str>,
) -> Result<OAuthTokenResponse, OAuthError> {
    validate_peer_endpoint(&peer, token_endpoint)?;
    validate_common(client_id, resource)?;
    if let Some(scope) = scope {
        validate_scope(scope)?;
    }
    let mut form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh_token.expose().to_owned()),
        ("client_id", client_id.to_owned()),
    ];
    if let Some(scope) = scope {
        form.push(("scope", scope.to_owned()));
    }
    if let Some(resource) = resource {
        form.push(("resource", resource.to_owned()));
    }
    send_token_request(peer, token_endpoint, form).await
}

async fn send_token_request(
    peer: std::sync::Arc<HttpPeer>,
    token_endpoint: &str,
    form: Vec<(&str, String)>,
) -> Result<OAuthTokenResponse, OAuthError> {
    let expected_url = token_url_for_peer(&peer, token_endpoint)?;
    if peer.endpoint() != &expected_url {
        return Err(OAuthError::InvalidEndpoint);
    }
    let (client, pinned) = peer
        .pinned_client()
        .await
        .ok_or(OAuthError::TokenExchangeFailed)?;
    let response = client
        .post(expected_url.clone())
        .header(ACCEPT, "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|_| OAuthError::TokenExchangeFailed)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(OAuthError::TokenExchangeFailed);
    }
    if response.url() != &expected_url || response.remote_addr() != Some(pinned) {
        return Err(OAuthError::TokenExchangeFailed);
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return Err(OAuthError::InvalidTokenResponse);
    }
    let payload = Limited::new(reqwest::Body::from(response), MAX_TOKEN_RESPONSE_BYTES)
        .collect()
        .await
        .map_err(|error| {
            if error.is::<LengthLimitError>() {
                OAuthError::ResponseTooLarge
            } else {
                OAuthError::TokenExchangeFailed
            }
        })?
        .to_bytes();
    let raw: serde_json::Value =
        serde_json::from_slice(&payload).map_err(|_| OAuthError::InvalidTokenResponse)?;
    let token_type = raw
        .get("token_type")
        .and_then(serde_json::Value::as_str)
        .ok_or(OAuthError::InvalidTokenResponse)?;
    let access_value = raw
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or(OAuthError::InvalidTokenResponse)?;
    if !token_type.eq_ignore_ascii_case("bearer") {
        return Err(OAuthError::InvalidTokenResponse);
    }
    let refresh_value = optional_string(&raw, "refresh_token")?;
    let scope = optional_string(&raw, "scope")?;
    if scope
        .as_ref()
        .is_some_and(|scope| !scope_syntax_is_valid(scope))
    {
        return Err(OAuthError::InvalidTokenResponse);
    }
    let expires_in = match raw.get("expires_in") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_u64().ok_or(OAuthError::InvalidTokenResponse)?),
    };
    let access_token =
        McpSecretToken::new(access_value).map_err(|_| OAuthError::InvalidTokenResponse)?;
    let refresh_token = refresh_value
        .map(McpSecretToken::new)
        .transpose()
        .map_err(|_| OAuthError::InvalidTokenResponse)?;
    Ok(OAuthTokenResponse {
        access_token,
        refresh_token,
        expires_in,
        scope,
    })
}

fn optional_string(value: &serde_json::Value, key: &str) -> Result<Option<String>, OAuthError> {
    match value.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(str::to_owned)
            .map(Some)
            .ok_or(OAuthError::InvalidTokenResponse),
    }
}

fn pkce_challenge(verifier: &OAuthCodeVerifier) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.0.as_bytes()))
}

fn validate_common(client_id: &str, resource: Option<&str>) -> Result<(), OAuthError> {
    validate_text(client_id, 1024)?;
    if let Some(resource) = resource {
        validate_resource(resource)?;
    }
    Ok(())
}

fn validate_peer_endpoint(peer: &HttpPeer, endpoint_value: &str) -> Result<(), OAuthError> {
    let url = token_url_for_peer(peer, endpoint_value)?;
    if peer.endpoint() != &url {
        return Err(OAuthError::InvalidEndpoint);
    }
    Ok(())
}

fn token_url_for_peer(peer: &HttpPeer, endpoint_value: &str) -> Result<Url, OAuthError> {
    #[cfg(test)]
    if peer.is_test_fixture() {
        return Url::parse(endpoint_value).map_err(|_| OAuthError::InvalidEndpoint);
    }
    #[cfg(not(test))]
    let _ = peer;
    endpoint(endpoint_value).ok_or(OAuthError::InvalidEndpoint)
}

fn validate_text(value: &str, max: usize) -> Result<(), OAuthError> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        Err(OAuthError::InvalidParameter)
    } else {
        Ok(())
    }
}

fn validate_scope(value: &str) -> Result<(), OAuthError> {
    scope_syntax_is_valid(value)
        .then_some(())
        .ok_or(OAuthError::InvalidParameter)
}

fn scope_syntax_is_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CALLBACK_VALUE
        && value.split(' ').all(|token| {
            !token.is_empty()
                && token.bytes().all(|byte| {
                    byte == 0x21 || (0x23..=0x5b).contains(&byte) || (0x5d..=0x7e).contains(&byte)
                })
        })
}

fn validate_resource(value: &str) -> Result<(), OAuthError> {
    if value.is_empty()
        || value.len() > MAX_CALLBACK_VALUE
        || value.contains('\\')
        || value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(OAuthError::InvalidParameter);
    }
    let url = Url::parse(value).map_err(|_| OAuthError::InvalidParameter)?;
    if url.scheme() != "https"
        || !url.has_host()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
    {
        return Err(OAuthError::InvalidParameter);
    }
    let endpoint_without_query = value
        .split_once('?')
        .map_or(value, |(endpoint, _)| endpoint);
    if !is_public_https_endpoint(endpoint_without_query) {
        return Err(OAuthError::InvalidParameter);
    }
    Ok(())
}

fn validate_loopback_redirect(value: &str) -> Result<(), OAuthError> {
    let url = Url::parse(value).map_err(|_| OAuthError::InvalidParameter)?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.as_str() != value
        || url.port().is_none_or(|port| port == 0)
        || url.path() != CALLBACK_PATH
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(OAuthError::InvalidParameter);
    }
    Ok(())
}

fn constant_time_state_eq(received: &[u8], expected: &[u8]) -> bool {
    let mut difference = received.len() ^ expected.len();
    for index in 0..MAX_CALLBACK_VALUE {
        difference |= usize::from(
            received.get(index).copied().unwrap_or(0) ^ expected.get(index).copied().unwrap_or(0),
        );
    }
    difference == 0
}

struct CallbackRequest {
    method: String,
    target: String,
    path: String,
    host: String,
}

async fn read_request(
    stream: &mut TcpStream,
) -> Result<Option<CallbackRequest>, (u16, OAuthError)> {
    let mut bytes = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    loop {
        if bytes.len() >= MAX_CALLBACK_HEADER {
            return Err((431, OAuthError::InvalidCallback));
        }
        let chunk_size = (MAX_CALLBACK_HEADER - bytes.len()).min(chunk.len());
        let read = match stream.read(&mut chunk[..chunk_size]).await {
            Ok(read) => read,
            Err(_) => return Ok(None),
        };
        if read == 0 {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let text = std::str::from_utf8(&bytes[..end])
                .map_err(|_| (400, OAuthError::InvalidCallback))?;
            let mut lines = text.split("\r\n");
            let mut request_line = lines
                .next()
                .ok_or((400, OAuthError::InvalidCallback))?
                .split_ascii_whitespace();
            let method = request_line
                .next()
                .ok_or((400, OAuthError::InvalidCallback))?;
            let target = request_line
                .next()
                .ok_or((400, OAuthError::InvalidCallback))?;
            let version = request_line
                .next()
                .ok_or((400, OAuthError::InvalidCallback))?;
            if request_line.next().is_some()
                || version != "HTTP/1.1"
                || !target.starts_with('/')
                || target.starts_with("//")
                || target.contains('#')
                || target.chars().any(char::is_control)
            {
                return Err((400, OAuthError::InvalidCallback));
            }
            let mut host = None;
            for line in lines {
                let (name, value) = line
                    .split_once(':')
                    .ok_or((400, OAuthError::InvalidCallback))?;
                if name.is_empty()
                    || !name.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
                    })
                    || value
                        .bytes()
                        .any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f)
                {
                    return Err((400, OAuthError::InvalidCallback));
                }
                if name.eq_ignore_ascii_case("host")
                    && host.replace(value.trim().to_owned()).is_some()
                {
                    return Err((400, OAuthError::InvalidCallback));
                }
            }
            let path = target
                .split('?')
                .next()
                .ok_or((400, OAuthError::InvalidCallback))?;
            return Ok(Some(CallbackRequest {
                method: method.to_owned(),
                target: target.to_owned(),
                path: path.to_owned(),
                host: host.ok_or((400, OAuthError::InvalidCallback))?,
            }));
        }
    }
}

fn parse_callback_query(
    target: &str,
) -> Result<std::collections::HashMap<String, String>, OAuthError> {
    if target.len() > MAX_CALLBACK_VALUE {
        return Err(OAuthError::InvalidCallback);
    }
    let url = Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|_| OAuthError::InvalidCallback)?;
    let mut params = std::collections::HashMap::new();
    for (name, value) in url.query_pairs() {
        if name.len() > MAX_CALLBACK_VALUE
            || value.len() > MAX_CALLBACK_VALUE
            || name.chars().any(char::is_control)
            || value.chars().any(char::is_control)
        {
            return Err(OAuthError::InvalidCallback);
        }
        if params
            .insert(name.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(OAuthError::InvalidCallback);
        }
    }
    Ok(params)
}

async fn write_response<W>(stream: &mut W, status: u16, body: &str) -> Result<(), OAuthError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let response = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'\r\n\r\n{body}",
        status_text(status),
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|_| OAuthError::CallbackUnavailable)?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn write_response_best_effort<W>(stream: &mut W, status: u16, body: &str)
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let _ = write_response(stream, status, body).await;
}

async fn finish_callback_error<W>(stream: &mut W, status: u16, error: OAuthError) -> OAuthError
where
    W: tokio::io::AsyncWrite + Unpin,
{
    write_response_best_effort(stream, status, "").await;
    error
}

async fn write_success<W>(stream: &mut W, body: &str) -> Result<(), OAuthError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|_| OAuthError::CallbackUnavailable)?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn finish_callback_success<W>(
    stream: &mut W,
    body: &str,
    code: OAuthAuthorizationCode,
) -> OAuthAuthorizationCode
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let _ = write_success(stream, body).await;
    code
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn status_text(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        431 => "Request Header Fields Too Large",
        _ => "Bad Request",
    }
}

#[cfg(test)]
mod tests;
