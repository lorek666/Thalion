use std::{
    collections::HashMap,
    error::Error,
    io,
    net::TcpStream,
    num::NonZeroUsize,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpPrivateDirectoryCache, McpSecretToken,
    mcp_account_partition,
};
use thalion_mcp::{
    DirectoryBinding, OAuthAuthorizationCode, OAuthCodeVerifier, OAuthError, OAuthTokenResponse,
};

use super::{
    McpOAuthConfig, McpStoreHost, OAuthBrowser, OAuthTokenExchanger, oauth_refresh_service,
};

#[derive(Default)]
struct Credentials(Mutex<HashMap<(String, String), McpSecretToken>>);

impl McpCredentialStore for Credentials {
    fn load(&self, service: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .ok_or(McpCredentialError::Missing)
    }

    fn save(
        &self,
        service: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .insert((service.to_owned(), account.to_owned()), token.clone());
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}

struct CallbackBrowser {
    code: String,
    wrong_state: bool,
    opened: mpsc::Sender<()>,
}

impl OAuthBrowser for CallbackBrowser {
    fn open(&self, authorization_url: &str) -> Result<(), OAuthError> {
        let authorization =
            tauri::Url::parse(authorization_url).map_err(|_| OAuthError::InvalidEndpoint)?;
        let query = authorization
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        let redirect = query
            .get("redirect_uri")
            .ok_or(OAuthError::InvalidParameter)?
            .to_string();
        let state = if self.wrong_state {
            "fixture-wrong-state".to_owned()
        } else {
            query
                .get("state")
                .ok_or(OAuthError::InvalidParameter)?
                .to_string()
        };
        let code = self.code.clone();
        let opened = self.opened.clone();
        thread::spawn(move || {
            let callback =
                tauri::Url::parse(&redirect).map_err(|_| OAuthError::InvalidParameter)?;
            let address = format!(
                "{}:{}",
                callback.host_str().ok_or(OAuthError::InvalidParameter)?,
                callback.port().ok_or(OAuthError::InvalidParameter)?
            );
            let mut stream =
                TcpStream::connect(address).map_err(|_| OAuthError::CallbackUnavailable)?;
            use std::io::Write;
            write!(stream, "GET /callback?code={code}&state={state} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", callback.authority()).map_err(|_| OAuthError::CallbackUnavailable)?;
            opened
                .send(())
                .map_err(|_| OAuthError::CallbackUnavailable)?;
            let mut response = Vec::new();
            std::io::Read::read_to_end(&mut stream, &mut response)
                .map_err(|_| OAuthError::CallbackUnavailable)?;
            if response
                .windows(code.len())
                .any(|window| window == code.as_bytes())
            {
                return Err(OAuthError::InvalidCallback);
            }
            Ok(())
        });
        Ok(())
    }
}

struct NoCallbackBrowser(mpsc::Sender<()>);

impl OAuthBrowser for NoCallbackBrowser {
    fn open(&self, _authorization_url: &str) -> Result<(), OAuthError> {
        self.0.send(()).map_err(|_| OAuthError::CallbackUnavailable)
    }
}

struct StaticTokenExchanger {
    token: String,
    refresh_token: Option<String>,
    exchanges: Arc<Mutex<usize>>,
}

#[async_trait::async_trait]
impl OAuthTokenExchanger for StaticTokenExchanger {
    async fn exchange(
        &self,
        _config: &McpOAuthConfig,
        _code: OAuthAuthorizationCode,
        _verifier: &OAuthCodeVerifier,
        _redirect_uri: &str,
    ) -> Result<OAuthTokenResponse, OAuthError> {
        *self
            .exchanges
            .lock()
            .map_err(|_| OAuthError::TokenExchangeFailed)? += 1;
        Ok(OAuthTokenResponse {
            access_token: McpSecretToken::new(&self.token)
                .map_err(|_| OAuthError::InvalidTokenResponse)?,
            refresh_token: self
                .refresh_token
                .as_deref()
                .map(McpSecretToken::new)
                .transpose()
                .map_err(|_| OAuthError::InvalidTokenResponse)?,
            expires_in: Some(3600),
            scope: None,
        })
    }
}

fn isolated_profile() -> Result<tempfile::TempDir, io::Error> {
    tempfile::Builder::new()
        .prefix(".mcp-oauth-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
}

fn config() -> Result<McpOAuthConfig, &'static str> {
    McpOAuthConfig::new(
        "https://auth.fixture-example.org/authorize".to_owned(),
        "https://auth.fixture-example.org/token".to_owned(),
        "fixture-client".to_owned(),
        Some("mcp tools".to_owned()),
        None,
    )
}

fn approved_directory(local_id: &str) -> DirectoryBinding {
    DirectoryBinding {
        local_id: local_id.to_owned(),
        expected_version: "1".to_owned(),
        known_tools: vec!["availability".to_owned()],
        page_limit: NonZeroUsize::new(2).unwrap_or(NonZeroUsize::MIN),
        cursor_bytes: NonZeroUsize::new(128).unwrap_or(NonZeroUsize::MIN),
        frame_bytes: NonZeroUsize::new(4096).unwrap_or(NonZeroUsize::MIN),
    }
}

fn host_with_oauth(
    home: &std::path::Path,
    credentials: Arc<dyn McpCredentialStore>,
    browser: Arc<dyn OAuthBrowser>,
    exchanger: Arc<dyn OAuthTokenExchanger>,
) -> McpStoreHost {
    McpStoreHost::with_oauth_services(home.to_owned(), credentials, browser, exchanger)
}

struct PausedAccountCleanup {
    credentials: Credentials,
    started: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

#[derive(Default)]
struct FailedAccountCleanup(Credentials);

impl McpCredentialStore for FailedAccountCleanup {
    fn load(&self, service: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.0.load(service, account)
    }

    fn save(
        &self,
        service: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.0.save(service, account, token)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), McpCredentialError> {
        if service == "office" && account == "existing-user" {
            return Err(McpCredentialError::Unavailable);
        }
        self.0.delete(service, account)
    }
}

#[tokio::test]
async fn failed_old_credential_cleanup_never_leaves_a_new_authorized_binding()
-> Result<(), Box<dyn Error>> {
    for registered in [false, true] {
        let home = isolated_profile()?;
        let credentials = Arc::new(FailedAccountCleanup::default());
        let (opened, _opened_rx) = mpsc::channel();
        let host = host_with_oauth(
            home.path(),
            credentials.clone(),
            Arc::new(CallbackBrowser {
                code: "fixture-auth-code".to_owned(),
                wrong_state: false,
                opened,
            }),
            Arc::new(StaticTokenExchanger {
                token: "fixture-access-token".to_owned(),
                refresh_token: Some("fixture-refresh-token".to_owned()),
                exchanges: Arc::new(Mutex::new(0)),
            }),
        );
        host.add_custom_with_oauth(
            "office",
            "Office",
            "https://mcp.fixture-example.org/rpc",
            config()?,
        )?;
        host.toggle("office", true)?;
        host.bind_account("office", "existing-user")?;
        credentials.save(
            "office",
            "existing-user",
            &McpSecretToken::new("fixture-old-token")?,
        )?;
        if registered {
            host.register_authenticated_runtime("office", approved_directory("office"))
                .await?;
        }
        assert_eq!(
            host.start_oauth_login("office", "Signed in", "Return to Thalion.")
                .await,
            Err("unavailable")
        );
        assert!(!host.runtime_contains("office").await);
        let row = host
            .list()?
            .into_iter()
            .find(|row| row.id == "office")
            .ok_or_else(|| io::Error::other("service row missing"))?;
        assert!(!row.has_authorization);
        {
            let saved = credentials
                .0
                .0
                .lock()
                .map_err(|_| io::Error::other("credential fixture lock poisoned"))?;
            assert_eq!(saved.len(), 1);
            assert!(saved.contains_key(&("office".to_owned(), "existing-user".to_owned())));
        }
        host.shutdown().await?;
    }
    Ok(())
}

impl McpCredentialStore for PausedAccountCleanup {
    fn load(&self, service: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.credentials.load(service, account)
    }

    fn save(
        &self,
        service: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.credentials.save(service, account, token)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), McpCredentialError> {
        if service == "office" && account == "existing-user" {
            self.started
                .send(())
                .map_err(|_| McpCredentialError::Unavailable)?;
            self.release
                .lock()
                .map_err(|_| McpCredentialError::Unavailable)?
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| McpCredentialError::Unavailable)?;
        }
        self.credentials.delete(service, account)
    }
}

#[tokio::test]
async fn cancelling_after_account_switch_does_not_commit_the_new_authorization()
-> Result<(), Box<dyn Error>> {
    for registered in [false, true] {
        let home = isolated_profile()?;
        let (started, cleanup_started) = mpsc::channel();
        let (release, cleanup_release) = mpsc::channel();
        let credentials = Arc::new(PausedAccountCleanup {
            credentials: Credentials::default(),
            started,
            release: Mutex::new(cleanup_release),
        });
        let (opened, _opened_rx) = mpsc::channel();
        let host = host_with_oauth(
            home.path(),
            credentials.clone(),
            Arc::new(CallbackBrowser {
                code: "fixture-auth-code".to_owned(),
                wrong_state: false,
                opened,
            }),
            Arc::new(StaticTokenExchanger {
                token: "fixture-access-token".to_owned(),
                refresh_token: Some("fixture-refresh-token".to_owned()),
                exchanges: Arc::new(Mutex::new(0)),
            }),
        );
        host.add_custom_with_oauth(
            "office",
            "Office",
            "https://mcp.fixture-example.org/rpc",
            config()?,
        )?;
        host.toggle("office", true)?;
        host.bind_account("office", "existing-user")?;
        credentials.save(
            "office",
            "existing-user",
            &McpSecretToken::new("fixture-old-token")?,
        )?;
        if registered {
            host.register_authenticated_runtime("office", approved_directory("office"))
                .await?;
        }
        let login_host = host.clone();
        let login = tokio::spawn(async move {
            login_host
                .start_oauth_login("office", "Signed in", "Return to Thalion.")
                .await
        });
        tokio::task::spawn_blocking(move || cleanup_started.recv_timeout(Duration::from_secs(3)))
            .await??;
        host.cancel_oauth_login("office")?;
        release.send(())?;
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), login).await??,
            Err("cancelled")
        );
        assert!(!host.runtime_contains("office").await);
        let row = host
            .list()?
            .into_iter()
            .find(|row| row.id == "office")
            .ok_or_else(|| io::Error::other("service row missing"))?;
        assert!(!row.has_authorization);
        assert!(
            credentials
                .credentials
                .0
                .lock()
                .map_err(|_| io::Error::other("credential fixture lock poisoned"))?
                .is_empty()
        );
        host.shutdown().await?;
    }
    Ok(())
}

#[test]
fn oauth_configuration_and_debug_never_reveal_provider_settings() -> Result<(), Box<dyn Error>> {
    let config = config()?;
    let debug = format!("{config:?}");
    for secret in ["auth.fixture-example.org", "fixture-client", "mcp tools"] {
        assert!(!debug.contains(secret));
    }
    assert!(matches!(
        McpOAuthConfig::new(
            "http://auth.fixture-example.org".to_owned(),
            "https://auth.fixture-example.org/token".to_owned(),
            "fixture-client".to_owned(),
            None,
            None
        ),
        Err("invalid_oauth_config")
    ));
    Ok(())
}

#[tokio::test]
async fn oauth_login_uses_loopback_pkce_and_replaces_the_old_account_partition()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let exchanges = Arc::new(Mutex::new(0));
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(CallbackBrowser {
            code: "fixture-auth-code".to_owned(),
            wrong_state: false,
            opened: opened_tx,
        }),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: Some("fixture-refresh-token".to_owned()),
            exchanges: exchanges.clone(),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    host.bind_account("office", "existing-user")?;
    credentials.save(
        "office",
        "existing-user",
        &McpSecretToken::new("fixture-old-token")?,
    )?;
    credentials.save(
        &oauth_refresh_service("office"),
        "existing-user",
        &McpSecretToken::new("fixture-old-refresh-token")?,
    )?;
    host.register_authenticated_runtime("office", approved_directory("office"))
        .await?;
    let old_partition = mcp_account_partition("existing-user")?;
    let labels = ["office__list".to_owned()];
    McpPrivateDirectoryCache::open_at(home.path())?.save(
        "office",
        &old_partition,
        "v1",
        &labels,
        &labels,
    )?;

    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(5),
            host.start_oauth_login("office", "Sign-in complete", "You can return to Thalion.")
        )
        .await?,
        Ok(())
    );
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;
    assert!(matches!(
        credentials.load("office", "existing-user"),
        Err(McpCredentialError::Missing)
    ));
    assert!(matches!(
        credentials.load(&oauth_refresh_service("office"), "existing-user"),
        Err(McpCredentialError::Missing)
    ));
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(home.path())?.load(
            "office",
            &old_partition,
            "v1",
            &labels
        )?,
        None
    );
    assert!(host.runtime_contains("office").await);
    let account = {
        let saved = credentials
            .0
            .lock()
            .map_err(|_| io::Error::other("credential fixture lock poisoned"))?;
        let ((service, account), token) = saved
            .iter()
            .find(|((service, _), _)| service == "office")
            .ok_or_else(|| io::Error::other("new credential missing"))?;
        assert_eq!(service, "office");
        assert_ne!(account, "existing-user");
        assert_eq!(token.expose(), "fixture-access-token");
        account.clone()
    };
    assert_eq!(
        credentials
            .load(&oauth_refresh_service("office"), &account)?
            .expose(),
        "fixture-refresh-token"
    );
    assert_eq!(
        *exchanges
            .lock()
            .map_err(|_| io::Error::other("exchange fixture lock poisoned"))?,
        1
    );

    let row = host
        .list()?
        .into_iter()
        .find(|row| row.id == "office")
        .ok_or_else(|| io::Error::other("service row missing"))?;
    let projection = serde_json::to_string(&row)?;
    for secret in [
        "fixture-auth-code",
        "fixture-access-token",
        "fixture-old-token",
        "fixture-client",
        "auth.fixture-example.org",
        "existing-user",
        "127.0.0.1",
    ] {
        assert!(!projection.contains(secret));
    }
    assert!(row.has_authorization);
    assert!(row.oauth_configured);
    let active_partition = mcp_account_partition(&account)?;
    McpPrivateDirectoryCache::open_at(home.path())?.save(
        "office",
        &active_partition,
        "v1",
        &labels,
        &labels,
    )?;
    host.revoke("office").await?;
    assert!(matches!(
        credentials.load("office", &account),
        Err(McpCredentialError::Missing)
    ));
    assert!(matches!(
        credentials.load(&oauth_refresh_service("office"), &account),
        Err(McpCredentialError::Missing)
    ));
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(home.path())?.load(
            "office",
            &active_partition,
            "v1",
            &labels
        )?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn oauth_login_cancellation_and_document_reset_leave_no_credential()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(NoCallbackBrowser(opened_tx)),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: None,
            exchanges: Arc::new(Mutex::new(0)),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    let login_host = host.clone();
    let login = tokio::spawn(async move {
        login_host
            .start_oauth_login("office", "Signed in", "Return to Thalion.")
            .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;
    host.reset_document();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), login).await??,
        Err("cancelled")
    );
    assert!(
        credentials
            .0
            .lock()
            .map_err(|_| io::Error::other("credential fixture lock poisoned"))?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn oauth_callback_state_mismatch_is_rejected_without_persisting_credentials()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(CallbackBrowser {
            code: "fixture-auth-code".to_owned(),
            wrong_state: true,
            opened: opened_tx,
        }),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: None,
            exchanges: Arc::new(Mutex::new(0)),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    let login_host = host.clone();
    let login = tokio::spawn(async move {
        login_host
            .start_oauth_login_with_timeout(
                "office",
                "Signed in",
                "Return to Thalion.",
                Duration::from_secs(1),
            )
            .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), login).await??,
        Err("oauth_failed")
    );
    assert!(
        credentials
            .0
            .lock()
            .map_err(|_| io::Error::other("credential fixture lock poisoned"))?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn explicit_cancel_and_service_revoke_interrupt_waiting_oauth_logins()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(NoCallbackBrowser(opened_tx)),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: None,
            exchanges: Arc::new(Mutex::new(0)),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    let login_host = host.clone();
    let login = tokio::spawn(async move {
        login_host
            .start_oauth_login("office", "Signed in", "Return to Thalion.")
            .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;
    host.cancel_oauth_login("office")?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), login).await??,
        Err("cancelled")
    );
    assert!(
        credentials
            .0
            .lock()
            .map_err(|_| io::Error::other("credential fixture lock poisoned"))?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn shutdown_cancels_a_pending_oauth_listener_before_returning() -> Result<(), Box<dyn Error>>
{
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(NoCallbackBrowser(opened_tx)),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: Some("fixture-refresh-token".to_owned()),
            exchanges: Arc::new(Mutex::new(0)),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    let login_host = host.clone();
    let login = tokio::spawn(async move {
        login_host
            .start_oauth_login("office", "Signed in", "Return to Thalion.")
            .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;

    tokio::time::timeout(Duration::from_secs(1), host.shutdown()).await??;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), login).await??,
        Err("cancelled")
    );
    assert!(
        credentials
            .0
            .lock()
            .map_err(|_| io::Error::other("credential fixture lock poisoned"))?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn oauth_timeout_returns_a_fixed_error_and_revoke_waits_for_cleanup()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(NoCallbackBrowser(opened_tx)),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: None,
            exchanges: Arc::new(Mutex::new(0)),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    let login_host = host.clone();
    let login = tokio::spawn(async move {
        login_host
            .start_oauth_login_with_timeout(
                "office",
                "Signed in",
                "Return to Thalion.",
                Duration::from_millis(40),
            )
            .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), login).await??,
        Err("oauth_timeout")
    );

    let (opened_tx, opened_rx) = mpsc::channel();
    let host = host_with_oauth(
        home.path(),
        credentials.clone(),
        Arc::new(NoCallbackBrowser(opened_tx)),
        Arc::new(StaticTokenExchanger {
            token: "fixture-access-token".to_owned(),
            refresh_token: None,
            exchanges: Arc::new(Mutex::new(0)),
        }),
    );
    host.add_custom_with_oauth(
        "office",
        "Office",
        "https://mcp.fixture-example.org/rpc",
        config()?,
    )?;
    host.toggle("office", true)?;
    let login_host = host.clone();
    let login = tokio::spawn(async move {
        login_host
            .start_oauth_login("office", "Signed in", "Return to Thalion.")
            .await
    });
    tokio::task::spawn_blocking(move || opened_rx.recv_timeout(Duration::from_secs(1))).await??;
    host.revoke("office").await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), login).await??,
        Err("cancelled")
    );
    assert!(
        !host
            .list()?
            .iter()
            .find(|row| row.id == "office")
            .ok_or_else(|| io::Error::other("service row missing"))?
            .enabled
    );
    Ok(())
}
