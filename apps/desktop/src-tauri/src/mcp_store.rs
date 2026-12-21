use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    net::IpAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;
use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpPrivateDirectoryCache, mcp_account_partition,
    validate_mcp_account,
};
use thalion_mcp::{
    AuthenticatedHttpBinding, DirectoryBinding, HttpDirectoryBinding, McpRuntime, McpRuntimeError,
    is_public_https_endpoint,
};
use thalion_mcp::{
    OAuthAuthorizationCode, OAuthCodeVerifier, OAuthError, OAuthLoopbackListener, OAuthPkce,
    OAuthTokenResponse, exchange_authorization_code,
};
use thalion_providers::mcp_credentials::McpKeyringCredentialStore;
use thalion_tools::ToolRegistry;

const BUILT_INS: [(&str, &str, &str); 2] = [
    ("mail", "settings.mcp.mail", "oauth"),
    ("calendar", "settings.mcp.calendar", "oauth"),
];
const CUSTOM_LIMIT: usize = 16;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServiceView {
    pub id: String,
    pub name: String,
    pub name_key: Option<String>,
    pub category_key: String,
    pub transport_key: String,
    pub builtin: bool,
    pub enabled: bool,
    pub has_authorization: bool,
    pub auth_mode: String,
    pub connection_status: String,
    pub requires_per_call_approval: bool,
    pub oauth_configured: bool,
}

/// Host-owned OAuth settings; formatting intentionally omits all endpoint and client values.
#[derive(Clone)]
pub struct McpOAuthConfig {
    authorization_endpoint: String,
    token_endpoint: String,
    client_id: String,
    scope: Option<String>,
    resource: Option<String>,
}

impl fmt::Debug for McpOAuthConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpOAuthConfig")
            .field("configured", &true)
            .finish()
    }
}

impl McpOAuthConfig {
    pub fn new(
        authorization_endpoint: String,
        token_endpoint: String,
        client_id: String,
        scope: Option<String>,
        resource: Option<String>,
    ) -> Result<Self, &'static str> {
        if !public_https_endpoint(&authorization_endpoint)
            || !public_https_endpoint(&token_endpoint)
            || client_id.is_empty()
            || client_id.len() > 1024
            || client_id.trim() != client_id
            || client_id.chars().any(char::is_control)
            || scope.as_ref().is_some_and(|value| {
                value.is_empty() || value.len() > 2048 || value.chars().any(char::is_control)
            })
            || resource.as_ref().is_some_and(|value| {
                value.is_empty()
                    || value.len() > 2048
                    || value.chars().any(char::is_control)
                    || !public_https_endpoint(value)
            })
        {
            return Err("invalid_oauth_config");
        }
        Ok(Self {
            authorization_endpoint,
            token_endpoint,
            client_id,
            scope,
            resource,
        })
    }
}

trait OAuthBrowser: Send + Sync {
    fn open(&self, authorization_url: &str) -> Result<(), OAuthError>;
}

#[async_trait::async_trait]
trait OAuthTokenExchanger: Send + Sync {
    async fn exchange(
        &self,
        config: &McpOAuthConfig,
        code: OAuthAuthorizationCode,
        verifier: &OAuthCodeVerifier,
        redirect_uri: &str,
    ) -> Result<OAuthTokenResponse, OAuthError>;
}

struct PlatformOAuthBrowser;

impl OAuthBrowser for PlatformOAuthBrowser {
    fn open(&self, authorization_url: &str) -> Result<(), OAuthError> {
        let mut command = platform_browser_command(authorization_url)?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|_| OAuthError::CallbackUnavailable)
    }
}

fn platform_browser_command(authorization_url: &str) -> Result<Command, OAuthError> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(target_os = "linux")]
    let mut command = Command::new("/usr/bin/xdg-open");
    #[cfg(target_os = "windows")]
    let mut command = Command::new(r"C:\Windows\System32\rundll32.exe");
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    return Err(OAuthError::CallbackUnavailable);

    #[cfg(target_os = "windows")]
    command.arg("url.dll,FileProtocolHandler");
    command.arg(authorization_url);
    Ok(command)
}

#[derive(Default)]
struct OAuthCancellation {
    cancelled: AtomicBool,
    notify: tokio::sync::Notify,
}

struct OAuthLoginRequest<'a> {
    id: &'a str,
    config: &'a McpOAuthConfig,
    success_title: &'a str,
    success_message: &'a str,
    timeout: std::time::Duration,
    cancellation: Arc<OAuthCancellation>,
    generation: u64,
}

impl OAuthCancellation {
    fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }

    async fn cancelled(&self) {
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return;
            }
            let mut notified = std::pin::pin!(self.notify.notified());
            notified.as_mut().enable();
            if self.cancelled.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

struct PinnedOAuthTokenExchanger;

#[async_trait::async_trait]
impl OAuthTokenExchanger for PinnedOAuthTokenExchanger {
    async fn exchange(
        &self,
        config: &McpOAuthConfig,
        code: OAuthAuthorizationCode,
        verifier: &OAuthCodeVerifier,
        redirect_uri: &str,
    ) -> Result<OAuthTokenResponse, OAuthError> {
        exchange_authorization_code(
            &config.token_endpoint,
            &config.client_id,
            code,
            verifier,
            redirect_uri,
            config.resource.as_deref(),
        )
        .await
    }
}

struct CustomService {
    name: String,
    endpoint: String,
    requires_auth: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CustomMcpOAuthInput {
    authorization_endpoint: String,
    token_endpoint: String,
    client_id: String,
    scope: Option<String>,
}
#[derive(Default)]
struct CatalogState {
    custom: BTreeMap<String, CustomService>,
    enabled: BTreeSet<String>,
    accounts: BTreeMap<String, String>,
    busy: BTreeSet<String>,
    runtime_registered: BTreeSet<String>,
    oauth: BTreeMap<String, McpOAuthConfig>,
    document_generation: u64,
}

/// Host-owned authorization state. No service URL, account, or credential is projected to the WebView.
#[derive(Clone)]
pub struct McpStoreHost {
    home: PathBuf,
    credentials: Arc<dyn McpCredentialStore>,
    state: Arc<Mutex<CatalogState>>,
    idle: Arc<tokio::sync::Notify>,
    revoke_gate: Arc<tokio::sync::Mutex<()>>,
    runtime: Arc<McpRuntime>,
    closed: Arc<AtomicBool>,
    oauth_cancellations: Arc<Mutex<BTreeMap<String, Arc<OAuthCancellation>>>>,
    oauth_browser: Arc<dyn OAuthBrowser>,
    oauth_exchanger: Arc<dyn OAuthTokenExchanger>,
}

impl McpStoreHost {
    pub fn new(home: PathBuf) -> Self {
        Self::with_credentials(home, Arc::new(McpKeyringCredentialStore))
    }

    pub fn with_credentials(home: PathBuf, credentials: Arc<dyn McpCredentialStore>) -> Self {
        Self::with_oauth_services(
            home,
            credentials,
            Arc::new(PlatformOAuthBrowser),
            Arc::new(PinnedOAuthTokenExchanger),
        )
    }

    fn with_oauth_services(
        home: PathBuf,
        credentials: Arc<dyn McpCredentialStore>,
        oauth_browser: Arc<dyn OAuthBrowser>,
        oauth_exchanger: Arc<dyn OAuthTokenExchanger>,
    ) -> Self {
        Self {
            home,
            credentials,
            state: Arc::default(),
            idle: Arc::new(tokio::sync::Notify::new()),
            revoke_gate: Arc::default(),
            runtime: Arc::new(McpRuntime::default()),
            closed: Arc::new(AtomicBool::new(false)),
            oauth_cancellations: Arc::default(),
            oauth_browser,
            oauth_exchanger,
        }
    }

    pub fn list(&self) -> Result<Vec<McpServiceView>, &'static str> {
        let state = self.state.lock().map_err(|_| "unavailable")?;
        let mut rows = Vec::with_capacity(BUILT_INS.len() + state.custom.len());
        for (id, name_key, auth_mode) in BUILT_INS {
            rows.push(project(
                id,
                "",
                Some(name_key),
                "settings.mcp.productivity",
                true,
                auth_mode,
                &state,
            ));
        }
        for (id, service) in &state.custom {
            rows.push(project(
                id,
                &service.name,
                None,
                "settings.mcp.custom",
                false,
                if service.requires_auth {
                    "oauth"
                } else {
                    "public"
                },
                &state,
            ));
        }
        rows.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(rows)
    }

    /// Synchronous compatibility API. Disabling a registered route returns `busy`;
    /// callers that need a completed transport shutdown must use `set_enabled`.
    pub fn toggle(&self, id: &str, enabled: bool) -> Result<(), &'static str> {
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        if !known_service(id, &state) {
            return Err("not_found");
        }
        if !enabled && state.runtime_registered.contains(id) {
            return Err("busy");
        }
        if enabled {
            state.enabled.insert(id.to_owned());
        } else {
            state.enabled.remove(id);
        }
        Ok(())
    }

    /// Change enablement and wait for an active HTTPS connection to disconnect when disabling.
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), &'static str> {
        if !enabled && self.cancel_oauth_for_service(id) {
            self.wait_for_service_idle(id).await?;
        }
        self.ensure_open()?;
        let registered = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.busy.contains(id) {
                return Err("busy");
            }
            if !known_service(id, &state) {
                return Err("not_found");
            }
            if enabled {
                state.enabled.insert(id.to_owned());
                return Ok(());
            }
            if !state.runtime_registered.contains(id) {
                state.enabled.remove(id);
                return Ok(());
            }
            state.busy.insert(id.to_owned());
            true
        };
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        if registered {
            self.runtime.disconnect(id).await.map_err(runtime_error)?;
        }
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        state.enabled.remove(id);
        Ok(())
    }

    /// Called only by a future host-owned OAuth completion path, never by the WebView.
    pub fn bind_account(&self, id: &str, account: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        validate_mcp_account(account).map_err(|_| "invalid_account")?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        let oauth = BUILT_INS.iter().any(|(service, _, _)| *service == id)
            || state
                .custom
                .get(id)
                .is_some_and(|service| service.requires_auth);
        if !oauth || !known_service(id, &state) {
            return Err("not_found");
        }
        if state.accounts.get(id).is_some_and(|bound| bound != account) {
            return Err("busy");
        }
        state.accounts.insert(id.to_owned(), account.to_owned());
        Ok(())
    }

    pub fn add_custom(
        &self,
        id: &str,
        name: &str,
        endpoint: &str,
        requires_auth: bool,
    ) -> Result<(), &'static str> {
        self.add_custom_inner(id, name, endpoint, requires_auth, None)
    }

    /// Add a custom OAuth service using configuration owned by trusted Rust code.
    pub fn add_custom_with_oauth(
        &self,
        id: &str,
        name: &str,
        endpoint: &str,
        config: McpOAuthConfig,
    ) -> Result<(), &'static str> {
        self.add_custom_inner(id, name, endpoint, true, Some(config))
    }

    /// Configure OAuth for a built-in or custom OAuth service from trusted host code.
    pub fn set_oauth_config(&self, id: &str, config: McpOAuthConfig) -> Result<(), &'static str> {
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        let requires_oauth = BUILT_INS.iter().any(|(service, _, _)| *service == id)
            || state
                .custom
                .get(id)
                .is_some_and(|service| service.requires_auth);
        if !requires_oauth || !known_service(id, &state) {
            return Err("not_found");
        }
        state.oauth.insert(id.to_owned(), config);
        Ok(())
    }

    fn add_custom_inner(
        &self,
        id: &str,
        name: &str,
        endpoint: &str,
        requires_auth: bool,
        oauth: Option<McpOAuthConfig>,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if !valid_id(id) {
            return Err("invalid_id");
        }
        if name.is_empty()
            || name.trim() != name
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
        {
            return Err("invalid_name");
        }
        if !public_https_endpoint(endpoint) {
            return Err("invalid_url");
        }
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if known_service(id, &state) {
            return Err("duplicate");
        }
        if state.custom.len() >= CUSTOM_LIMIT {
            return Err("limit_reached");
        }
        state.custom.insert(
            id.to_owned(),
            CustomService {
                name: name.to_owned(),
                endpoint: endpoint.to_owned(),
                requires_auth,
            },
        );
        if let Some(config) = oauth {
            state.oauth.insert(id.to_owned(), config);
        }
        Ok(())
    }

    /// Run a host-owned authorization code flow and return only a fixed result code.
    pub async fn start_oauth_login(
        &self,
        id: &str,
        success_title: &str,
        success_message: &str,
    ) -> Result<(), &'static str> {
        self.start_oauth_login_with_timeout(
            id,
            success_title,
            success_message,
            std::time::Duration::from_secs(5 * 60),
        )
        .await
    }

    async fn start_oauth_login_with_timeout(
        &self,
        id: &str,
        success_title: &str,
        success_message: &str,
        timeout: std::time::Duration,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        let (config, generation) = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.busy.contains(id) {
                return Err("busy");
            }
            let is_oauth = BUILT_INS.iter().any(|(service, _, _)| *service == id)
                || state
                    .custom
                    .get(id)
                    .is_some_and(|service| service.requires_auth);
            if !is_oauth || !known_service(id, &state) {
                return Err("not_found");
            }
            if !state.enabled.contains(id) {
                return Err("not_enabled");
            }
            let config = state.oauth.get(id).cloned().ok_or("oauth_not_configured")?;
            state.busy.insert(id.to_owned());
            (config, state.document_generation)
        };
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let cancellation = Arc::new(OAuthCancellation::default());
        {
            let mut active = self.oauth_cancellations.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                cancellation.cancel();
                return Err("unavailable");
            }
            active.insert(id.to_owned(), cancellation.clone());
        }
        let still_current = self
            .state
            .lock()
            .map(|state| {
                !self.closed.load(Ordering::Acquire)
                    && state.document_generation == generation
                    && state.enabled.contains(id)
            })
            .unwrap_or(false);
        if !still_current {
            cancellation.cancel();
            if let Ok(mut active) = self.oauth_cancellations.lock() {
                active.remove(id);
            }
            return Err("cancelled");
        }
        let result = self
            .run_oauth_login(OAuthLoginRequest {
                id,
                config: &config,
                success_title,
                success_message,
                timeout,
                cancellation: cancellation.clone(),
                generation,
            })
            .await;
        if let Ok(mut active) = self.oauth_cancellations.lock()
            && active
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, &cancellation))
        {
            active.remove(id);
        }
        result
    }

    async fn run_oauth_login(&self, request: OAuthLoginRequest<'_>) -> Result<(), &'static str> {
        let OAuthLoginRequest {
            id,
            config,
            success_title,
            success_message,
            timeout,
            cancellation,
            generation,
        } = request;
        if cancellation.cancelled.load(Ordering::Acquire) {
            return Err("cancelled");
        }
        let pkce = OAuthPkce::generate().map_err(oauth_error)?;
        let listener =
            OAuthLoopbackListener::bind_with_success_page(success_title, success_message)
                .await
                .map_err(oauth_error)?;
        let redirect_uri = listener.redirect_uri().to_owned();
        let authorization_url = pkce
            .authorization_url(
                &config.authorization_endpoint,
                &config.client_id,
                &redirect_uri,
                config.scope.as_deref(),
                config.resource.as_deref(),
            )
            .map_err(oauth_error)?;
        let browser = self.oauth_browser.clone();
        let url = authorization_url.to_string();
        let open_browser = tokio::task::spawn_blocking(move || browser.open(&url));
        tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err("cancelled"),
            result = open_browser => result.map_err(|_| "unavailable")?.map_err(oauth_error)?,
        }
        let code = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err("cancelled"),
            result = listener.wait_for_callback(pkce.state(), timeout) => result.map_err(oauth_error)?,
        };
        let token = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err("cancelled"),
            result = self.oauth_exchanger.exchange(config, code, pkce.verifier(), &redirect_uri) => result.map_err(oauth_error)?,
        };
        if cancellation.cancelled.load(Ordering::Acquire) {
            return Err("cancelled");
        }
        self.store_oauth_token(
            id,
            generation,
            token.access_token,
            token.refresh_token,
            cancellation,
        )
        .await
    }

    /// Cancel an in-flight host-owned login without exposing its callback data.
    pub fn cancel_oauth_login(&self, id: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        self.cancel_oauth_for_service(id);
        Ok(())
    }

    fn cancel_oauth_for_service(&self, id: &str) -> bool {
        self.oauth_cancellations
            .lock()
            .ok()
            .and_then(|active| active.get(id).cloned())
            .is_some_and(|cancellation| {
                cancellation.cancel();
                true
            })
    }

    fn cancel_all_oauth_logins(&self) {
        if let Ok(active) = self.oauth_cancellations.lock() {
            for cancellation in active.values() {
                cancellation.cancel();
            }
        }
    }

    async fn wait_for_service_idle(&self, id: &str) -> Result<(), &'static str> {
        loop {
            let mut notified = std::pin::pin!(self.idle.notified());
            notified.as_mut().enable();
            let busy = self
                .state
                .lock()
                .map_err(|_| "unavailable")?
                .busy
                .contains(id);
            if !busy {
                return Ok(());
            }
            notified.await;
        }
    }

    async fn store_oauth_token(
        &self,
        id: &str,
        generation: u64,
        token: thalion_core::store::McpSecretToken,
        refresh_token: Option<thalion_core::store::McpSecretToken>,
        cancellation: Arc<OAuthCancellation>,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if cancellation.cancelled.load(Ordering::Acquire) {
            return Err("cancelled");
        }
        let (old_account, registered) = {
            let state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.document_generation != generation || !state.enabled.contains(id) {
                return Err("cancelled");
            }
            (
                state.accounts.get(id).cloned(),
                state.runtime_registered.contains(id),
            )
        };
        let account = format!("oauth-{}", thalion_core::tool::new_tool_id());
        validate_mcp_account(&account).map_err(|_| "unavailable")?;
        let credentials = self.credentials.clone();
        let service = id.to_owned();
        let saved_account = account.clone();
        let refresh_service = oauth_refresh_service(id);
        tokio::task::spawn_blocking(move || {
            credentials.save(&service, &saved_account, &token)?;
            if let Some(refresh_token) = refresh_token
                && credentials
                    .save(&refresh_service, &saved_account, &refresh_token)
                    .is_err()
            {
                let _ = credentials.delete(&service, &saved_account);
                let _ = credentials.delete(&refresh_service, &saved_account);
                return Err(McpCredentialError::Unavailable);
            }
            Ok(())
        })
        .await
        .map_err(|_| "unavailable")?
        .map_err(|_| "unavailable")?;
        if cancellation.cancelled.load(Ordering::Acquire) {
            self.delete_oauth_credentials(id, &account).await?;
            return Err("cancelled");
        }
        let current = {
            let state = self.state.lock().map_err(|_| "unavailable")?;
            !self.closed.load(Ordering::Acquire)
                && state.document_generation == generation
                && state.enabled.contains(id)
        };
        if !current {
            self.delete_oauth_credentials(id, &account).await?;
            return if self.closed.load(Ordering::Acquire) {
                Err("unavailable")
            } else {
                Err("cancelled")
            };
        }
        if let Err(error) = self.switch_account_inner(id, &account, true).await {
            self.delete_oauth_credentials(id, &account).await?;
            return Err(error);
        }
        if let Some(old_account) = old_account.as_deref()
            && let Err(error) = self.delete_oauth_credentials(id, old_account).await
        {
            if registered {
                let _ = self.runtime.revoke(id).await;
                if let Ok(mut state) = self.state.lock() {
                    state.runtime_registered.remove(id);
                    state.accounts.remove(id);
                }
            } else if let Ok(mut state) = self.state.lock()
                && state
                    .accounts
                    .get(id)
                    .is_some_and(|bound| bound == &account)
            {
                state.accounts.remove(id);
            }
            self.delete_oauth_credentials(id, &account).await?;
            return Err(error);
        }
        let final_state = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                Err("unavailable")
            } else if cancellation.cancelled.load(Ordering::Acquire)
                || state.document_generation != generation
                || !state.enabled.contains(id)
            {
                Err("cancelled")
            } else {
                state.accounts.insert(id.to_owned(), account.clone());
                Ok(())
            }
        };
        if let Err(error) = final_state {
            if registered {
                let _ = self.runtime.revoke(id).await;
                if let Ok(mut state) = self.state.lock() {
                    state.runtime_registered.remove(id);
                    state.accounts.remove(id);
                }
            } else if let Ok(mut state) = self.state.lock()
                && state
                    .accounts
                    .get(id)
                    .is_some_and(|bound| bound == &account)
            {
                state.accounts.remove(id);
            }
            self.delete_oauth_credentials(id, &account).await?;
            return Err(error);
        }
        Ok(())
    }

    async fn delete_oauth_credentials(&self, id: &str, account: &str) -> Result<(), &'static str> {
        validate_mcp_account(account).map_err(|_| "unavailable")?;
        let credentials = self.credentials.clone();
        let service = id.to_owned();
        let account = account.to_owned();
        let refresh_service = oauth_refresh_service(id);
        tokio::task::spawn_blocking(move || {
            let access_result = credentials.delete(&service, &account);
            let refresh_result = credentials.delete(&refresh_service, &account);
            access_result.and(refresh_result)
        })
        .await
        .map_err(|_| "unavailable")?
        .map_err(|_| "unavailable")
    }

    pub async fn revoke(&self, id: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        self.retire(id, false).await
    }

    pub async fn remove_custom(&self, id: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        self.retire(id, true).await
    }

    async fn retire(&self, id: &str, remove: bool) -> Result<(), &'static str> {
        if self.cancel_oauth_for_service(id) {
            self.wait_for_service_idle(id).await?;
        }
        self.ensure_open()?;
        let gate = self.revoke_gate.clone().lock_owned().await;
        let (account, runtime_registered) = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            let exists = if remove {
                state.custom.contains_key(id)
            } else {
                known_service(id, &state)
            };
            if !exists {
                return Err("not_found");
            }
            if !state.busy.insert(id.to_owned()) {
                return Err("busy");
            }
            state.enabled.remove(id);
            (
                state.accounts.get(id).cloned(),
                state.runtime_registered.contains(id),
            )
        };
        let state = self.state.clone();
        let home = canonical_home_if_present(&self.home)?;
        let credentials = self.credentials.clone();
        let refresh_credentials = self.credentials.clone();
        let refresh_account = account.clone();
        let refresh_service = oauth_refresh_service(id);
        let runtime = self.runtime.clone();
        let operation_id = id.to_owned();
        let worker_id = operation_id.clone();
        let busy = BusyGuard {
            state: state.clone(),
            idle: self.idle.clone(),
            id: operation_id.clone(),
        };
        tauri::async_runtime::spawn(async move {
            let _gate = gate;
            let result = if runtime_registered {
                runtime.revoke(&worker_id).await.map_err(runtime_error)
            } else if let Some(account) = account {
                tauri::async_runtime::spawn_blocking(move || {
                    validate_mcp_account(&account).map_err(|_| "unavailable")?;
                    let partition = mcp_account_partition(&account).map_err(|_| "unavailable")?;
                    if let Some(home) = home {
                        McpPrivateDirectoryCache::open_at(&home)
                            .and_then(|cache| cache.clear_partition(&worker_id, &partition))
                            .map_err(|_| "unavailable")?;
                    }
                    credentials
                        .delete(&worker_id, &account)
                        .map_err(|_| "unavailable")
                })
                .await
                .map_err(|_| "unavailable")?
            } else {
                Ok(())
            };
            let result = if result.is_ok() {
                if let Some(account) = refresh_account {
                    tauri::async_runtime::spawn_blocking(move || {
                        refresh_credentials
                            .delete(&refresh_service, &account)
                            .map_err(|_| "unavailable")
                    })
                    .await
                    .map_err(|_| "unavailable")?
                } else {
                    result
                }
            } else {
                result
            };
            if result.is_ok() {
                let mut state = match state.lock() {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
                state.accounts.remove(&operation_id);
                state.runtime_registered.remove(&operation_id);
                if remove {
                    state.custom.remove(&operation_id);
                    state.enabled.remove(&operation_id);
                    state.oauth.remove(&operation_id);
                }
            }
            drop(busy);
            result
        })
        .await
        .map_err(|_| "unavailable")?
    }

    /// Clear document-scoped enablement while preserving host-owned services and account bindings.
    pub fn reset_document(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.cancel_all_oauth_logins();
        let busy_state = self.state.clone();
        let ids = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            state.document_generation = state.document_generation.wrapping_add(1);
            state.enabled.clear();
            let registered = state.runtime_registered.iter().cloned().collect::<Vec<_>>();
            let mut disconnect = Vec::new();
            for id in registered {
                let acquired_busy = state.busy.insert(id.clone());
                let busy = acquired_busy.then(|| BusyGuard {
                    state: busy_state.clone(),
                    idle: self.idle.clone(),
                    id: id.clone(),
                });
                disconnect.push((id, busy));
            }
            disconnect
        };
        if ids.is_empty() {
            return;
        }
        let runtime = self.runtime.clone();
        tauri::async_runtime::spawn(async move {
            for (id, busy) in ids {
                let Some(_busy) = busy else {
                    continue;
                };
                let _ = runtime.disconnect(&id).await;
            }
        });
    }

    /// Register a runtime route using a directory policy supplied by trusted host code.
    pub async fn register_public_runtime(
        &self,
        id: &str,
        directory: DirectoryBinding,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if directory.local_id != id {
            return Err("invalid_binding");
        }
        let (endpoint, generation) = self.begin_registration(id, false)?;
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let result = self
            .runtime
            .register_public_https(HttpDirectoryBinding {
                directory,
                endpoint,
            })
            .await;
        self.finish_registration(id, result, generation).await
    }

    /// Register an account-bound runtime route using a host-approved directory policy.
    pub async fn register_authenticated_runtime(
        &self,
        id: &str,
        directory: DirectoryBinding,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if directory.local_id != id {
            return Err("invalid_binding");
        }
        let (endpoint, generation) = self.begin_registration(id, true)?;
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let account = self
            .state
            .lock()
            .map_err(|_| "unavailable")?
            .accounts
            .get(id)
            .cloned()
            .ok_or("not_authenticated")?;
        let home = canonical_home(&self.home)?;
        let partition = mcp_account_partition(&account).map_err(|_| "unavailable")?;
        let result = self
            .runtime
            .register_authenticated_https(AuthenticatedHttpBinding {
                directory,
                endpoint,
                account,
                account_partition: partition,
                credentials: self.credentials.clone(),
                private_cache_home: Some(home),
            })
            .await;
        self.finish_registration(id, result, generation).await
    }

    fn begin_registration(
        &self,
        id: &str,
        requires_auth: bool,
    ) -> Result<(String, u64), &'static str> {
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        let endpoint = state
            .custom
            .get(id)
            .filter(|service| service.requires_auth == requires_auth)
            .map(|service| service.endpoint.clone())
            .ok_or("not_found")?;
        if requires_auth && !state.accounts.contains_key(id) {
            return Err("not_authenticated");
        }
        if state.runtime_registered.contains(id) {
            return Err("duplicate");
        }
        state.busy.insert(id.to_owned());
        Ok((endpoint, state.document_generation))
    }

    async fn finish_registration(
        &self,
        id: &str,
        result: Result<(), McpRuntimeError>,
        generation: u64,
    ) -> Result<(), &'static str> {
        result.map_err(runtime_error)?;
        let reset_during_registration = {
            self.ensure_open()?;
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            state.runtime_registered.insert(id.to_owned());
            state.document_generation != generation
        };
        if reset_during_registration {
            self.runtime.disconnect(id).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    /// Switch an OAuth account, removing the previous account's private directory partition.
    pub async fn switch_account(&self, id: &str, account: &str) -> Result<(), &'static str> {
        self.switch_account_inner(id, account, false).await
    }

    async fn switch_account_inner(
        &self,
        id: &str,
        account: &str,
        already_busy: bool,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        validate_mcp_account(account).map_err(|_| "invalid_account")?;
        let (old_account, registered, generation) = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if already_busy && !state.busy.contains(id) {
                return Err("unavailable");
            }
            if !already_busy && state.busy.contains(id) {
                return Err("busy");
            }
            let oauth = BUILT_INS.iter().any(|(service, _, _)| *service == id)
                || state
                    .custom
                    .get(id)
                    .is_some_and(|service| service.requires_auth);
            if !oauth || !known_service(id, &state) {
                return Err("not_found");
            }
            let old = state.accounts.get(id).cloned();
            if old.as_deref() == Some(account) {
                return Ok(());
            }
            if !already_busy {
                state.busy.insert(id.to_owned());
            }
            (
                old,
                state.runtime_registered.contains(id),
                state.document_generation,
            )
        };
        let _busy = (!already_busy).then(|| BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        });
        let partition = mcp_account_partition(account).map_err(|_| "unavailable")?;
        if registered {
            self.runtime
                .switch_account(id, account.to_owned(), partition)
                .await
                .map_err(runtime_error)?;
        } else if let Some(old_account) = old_account {
            let old_partition = mcp_account_partition(&old_account).map_err(|_| "unavailable")?;
            if let Some(home) = canonical_home_if_present(&self.home)? {
                let service = id.to_owned();
                tokio::task::spawn_blocking(move || {
                    McpPrivateDirectoryCache::open_at(&home)
                        .and_then(|cache| cache.clear_partition(&service, &old_partition))
                        .map_err(|_| "unavailable")
                })
                .await
                .map_err(|_| "unavailable")??;
            }
        }
        self.ensure_open()?;
        let reset_during_switch = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            state.accounts.insert(id.to_owned(), account.to_owned());
            state.document_generation != generation
        };
        if reset_during_switch && registered {
            self.runtime.disconnect(id).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    /// Register a discovered tool only for a service enabled by the host.
    pub async fn register_enabled_tool(
        &self,
        registry: &mut ToolRegistry,
        id: &str,
        name: &str,
        schema: Value,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        let generation = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.busy.contains(id) {
                return Err("busy");
            }
            if !state.enabled.contains(id) {
                return Err("not_enabled");
            }
            if !state.busy.insert(id.to_owned()) {
                return Err("busy");
            }
            state.document_generation
        };
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        self.runtime
            .register_tool(registry, id, name, schema)
            .await
            .map_err(|error| match error.as_str() {
                "mcp_unavailable" => "unavailable",
                "mcp_not_found" => "not_found",
                "mcp_tool_not_discovered" => "mcp_tool_not_discovered",
                _ => "unavailable",
            })?;
        let state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire)
            || state.document_generation != generation
            || !state.enabled.contains(id)
        {
            return Err("unavailable");
        }
        Ok(())
    }

    pub async fn runtime_contains(&self, id: &str) -> bool {
        self.runtime.contains(id).await
    }

    pub async fn shutdown(&self) -> Result<(), &'static str> {
        self.closed.store(true, Ordering::Release);
        self.cancel_all_oauth_logins();
        loop {
            let mut notified = std::pin::pin!(self.idle.notified());
            notified.as_mut().enable();
            let busy = {
                let state = self.state.lock().map_err(|_| "unavailable")?;
                !state.busy.is_empty()
            };
            if !busy {
                break;
            }
            notified.await;
        }
        if let Ok(mut state) = self.state.lock() {
            state.enabled.clear();
            state.runtime_registered.clear();
        }
        self.runtime.shutdown().await.map_err(runtime_error)
    }

    fn ensure_open(&self) -> Result<(), &'static str> {
        if self.closed.load(Ordering::Acquire) {
            Err("unavailable")
        } else {
            Ok(())
        }
    }
}

struct BusyGuard {
    state: Arc<Mutex<CatalogState>>,
    idle: Arc<tokio::sync::Notify>,
    id: String,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.busy.remove(&self.id);
        drop(state);
        self.idle.notify_waiters();
    }
}

fn project(
    id: &str,
    name: &str,
    name_key: Option<&str>,
    category_key: &str,
    builtin: bool,
    auth_mode: &str,
    state: &CatalogState,
) -> McpServiceView {
    let enabled = state.enabled.contains(id);
    let has_authorization = state.accounts.contains_key(id);
    let connection_status = if !enabled {
        "disabled"
    } else if auth_mode == "oauth" && !state.accounts.contains_key(id) {
        "needs_authorization"
    } else {
        "allowed"
    };
    McpServiceView {
        id: id.to_owned(),
        name: name.to_owned(),
        name_key: name_key.map(str::to_owned),
        category_key: category_key.to_owned(),
        transport_key: "settings.mcp.transportHttp".to_owned(),
        builtin,
        enabled,
        has_authorization,
        auth_mode: auth_mode.to_owned(),
        connection_status: connection_status.to_owned(),
        requires_per_call_approval: true,
        oauth_configured: state.oauth.contains_key(id),
    }
}

fn oauth_error(error: OAuthError) -> &'static str {
    match error {
        OAuthError::AuthorizationDenied | OAuthError::ProviderRejected => "oauth_denied",
        OAuthError::CallbackTimeout => "oauth_timeout",
        OAuthError::RandomnessUnavailable => "unavailable",
        OAuthError::InvalidEndpoint
        | OAuthError::InvalidParameter
        | OAuthError::InvalidCallback
        | OAuthError::StateMismatch
        | OAuthError::CallbackUnavailable
        | OAuthError::TokenExchangeFailed
        | OAuthError::InvalidTokenResponse
        | OAuthError::ResponseTooLarge => "oauth_failed",
    }
}

fn oauth_refresh_service(id: &str) -> String {
    format!("__thalion_refresh__{id}")
}

fn known_service(id: &str, state: &CatalogState) -> bool {
    BUILT_INS.iter().any(|(builtin, _, _)| *builtin == id) || state.custom.contains_key(id)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && !value.contains("__")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
}

fn public_https_endpoint(raw: &str) -> bool {
    if !is_public_https_endpoint(raw) {
        return false;
    }
    let Ok(url) = tauri::Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    // Keep the legacy desktop block on all of 192.0.0.0/16 while using the
    // shared MCP endpoint policy for every other scheme, host, and address rule.
    let address = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => Some(address),
        Ok(IpAddr::V6(address)) => address.to_ipv4_mapped(),
        Err(_) => None,
    };
    !address.is_some_and(|address| address.octets()[0] == 192 && address.octets()[1] == 0)
}

fn runtime_error(error: McpRuntimeError) -> &'static str {
    match error {
        McpRuntimeError::AlreadyRegistered => "duplicate",
        McpRuntimeError::NotFound => "not_found",
        McpRuntimeError::NotAuthenticated => "not_authenticated",
        McpRuntimeError::InvalidBinding => "invalid_binding",
        McpRuntimeError::Closed | McpRuntimeError::Unavailable => "unavailable",
    }
}

fn canonical_home(home: &Path) -> Result<PathBuf, &'static str> {
    if !home.is_absolute() {
        return Err("unavailable");
    }
    std::fs::canonicalize(home).map_err(|_| "unavailable")
}

fn canonical_home_if_present(home: &Path) -> Result<Option<PathBuf>, &'static str> {
    if !home.is_absolute() {
        return Err("unavailable");
    }
    match std::fs::canonicalize(home) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("unavailable"),
    }
}

#[tauri::command]
pub(crate) fn list_mcp_store(
    host: State<'_, McpStoreHost>,
) -> Result<Vec<McpServiceView>, &'static str> {
    host.list()
}

#[tauri::command]
pub(crate) async fn toggle_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
    enabled: bool,
) -> Result<(), &'static str> {
    host.set_enabled(&id, enabled).await
}

#[tauri::command]
pub(crate) async fn revoke_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
) -> Result<(), &'static str> {
    host.revoke(&id).await
}

#[tauri::command]
pub(crate) fn add_custom_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
    name: String,
    endpoint_url: String,
    requires_auth: bool,
    oauth: Option<CustomMcpOAuthInput>,
) -> Result<(), &'static str> {
    if requires_auth {
        let oauth = oauth.ok_or("invalid_oauth_config")?;
        let config = McpOAuthConfig::new(
            oauth.authorization_endpoint,
            oauth.token_endpoint,
            oauth.client_id,
            oauth.scope.filter(|value| !value.is_empty()),
            None,
        )?;
        host.add_custom_with_oauth(&id, &name, &endpoint_url, config)
    } else {
        host.add_custom(&id, &name, &endpoint_url, false)
    }
}

#[tauri::command]
pub(crate) async fn remove_custom_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
) -> Result<(), &'static str> {
    host.remove_custom(&id).await
}

#[tauri::command]
pub(crate) async fn start_mcp_oauth_login(
    host: State<'_, McpStoreHost>,
    id: String,
    success_title: String,
    success_message: String,
) -> Result<(), &'static str> {
    host.start_oauth_login(&id, &success_title, &success_message)
        .await
}

#[tauri::command]
pub(crate) fn cancel_mcp_oauth_login(
    host: State<'_, McpStoreHost>,
    id: String,
) -> Result<(), &'static str> {
    host.cancel_oauth_login(&id)
}

#[cfg(test)]
#[path = "mcp_store/oauth_tests.rs"]
mod oauth_tests;
