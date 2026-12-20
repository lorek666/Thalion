use std::{
    collections::HashMap,
    error::Error,
    io,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    time::Duration,
};

use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpPrivateDirectoryCache, McpSecretToken,
    mcp_account_partition,
};
use thalion_core::tool::CancelToken;
use thalion_desktop::mcp_store::McpStoreHost;
use thalion_mcp::DirectoryBinding;
use thalion_tools::ToolRegistry;

fn host_ok<T>(result: Result<T, &'static str>) -> Result<T, io::Error> {
    result.map_err(io::Error::other)
}

fn isolated_profile() -> Result<tempfile::TempDir, io::Error> {
    tempfile::Builder::new()
        .prefix(".mcp-store-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
}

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

struct BlockingDeleteCredentials {
    entries: Credentials,
    started: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl McpCredentialStore for BlockingDeleteCredentials {
    fn load(&self, service: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.entries.load(service, account)
    }

    fn save(
        &self,
        service: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.entries.save(service, account, token)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), McpCredentialError> {
        self.started
            .send(())
            .map_err(|_| McpCredentialError::Unavailable)?;
        self.release
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .recv()
            .map_err(|_| McpCredentialError::Unavailable)?;
        self.entries.delete(service, account)
    }
}

#[test]
fn built_in_catalog_is_a_safe_projection_and_enable_does_not_grant_calls()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    let before = host_ok(host.list())?;
    let home_path = home.path().display().to_string();
    assert!(before.iter().any(|row| row.id == "mail" && row.builtin));
    assert!(before.iter().any(|row| row.id == "calendar" && row.builtin));
    for row in &before {
        assert!(row.requires_per_call_approval);
        assert_eq!(row.transport_key, "settings.mcp.transportHttp");
        let wire = serde_json::to_string(row)?;
        assert!(!wire.contains("endpoint"));
        assert!(!wire.contains("token"));
        assert!(!wire.contains(&home_path));
    }

    host_ok(host.toggle("mail", true))?;
    let mail = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "mail")
        .ok_or_else(|| io::Error::other("mail row missing"))?;
    assert!(mail.enabled);
    assert!(!mail.has_authorization);
    assert_eq!(mail.connection_status, "needs_authorization");
    assert!(mail.requires_per_call_approval);

    host_ok(host.toggle("mail", false))?;
    let mail = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "mail")
        .ok_or_else(|| io::Error::other("mail row missing"))?;
    assert!(!mail.enabled);
    assert_eq!(mail.connection_status, "disabled");
    Ok(())
}

#[tokio::test]
async fn revoking_one_account_deletes_only_its_credential_and_private_partition()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    credentials.save(
        "mail",
        "alice",
        &McpSecretToken::new("fixtureCredentialAlice")?,
    )?;
    credentials.save("mail", "bob", &McpSecretToken::new("fixtureCredentialBob")?)?;
    let alice = mcp_account_partition("alice")?;
    let bob = mcp_account_partition("bob")?;
    let labels = vec!["mail__list".to_owned()];
    let mut cache = McpPrivateDirectoryCache::open_at(home.path())?;
    cache.save("mail", &alice, "v1", &labels, &labels)?;
    cache.save("mail", &bob, "v1", &labels, &labels)?;

    let host = McpStoreHost::with_credentials(home.path().to_owned(), credentials.clone());
    host_ok(host.bind_account("mail", "alice"))?;
    host_ok(host.revoke("mail").await)?;
    assert_eq!(
        credentials.load("mail", "alice"),
        Err(McpCredentialError::Missing)
    );
    assert_eq!(
        credentials.load("mail", "bob")?.expose(),
        "fixtureCredentialBob"
    );
    let cache = McpPrivateDirectoryCache::open_read_only_at(home.path())?;
    assert_eq!(cache.load("mail", &alice, "v1", &labels)?, None);
    assert_eq!(cache.load("mail", &bob, "v1", &labels)?, Some(labels));
    let receipt = serde_json::to_string(&host_ok(host.list())?)?;
    assert!(!receipt.contains("fixtureCredential"));
    assert!(!receipt.contains("alice"));
    let raw = std::fs::read(home.path().join("mcp-private-directory-v1.db"))?;
    assert!(
        !raw.windows(b"fixtureCredential".len())
            .any(|window| window == b"fixtureCredential")
    );
    Ok(())
}

#[tokio::test]
async fn custom_https_services_are_validated_bounded_and_removed_without_echoing_endpoint()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.add_custom(
        "my-service",
        "My service",
        "https://mcp.example.org/rpc",
        false,
    ))?;
    assert_eq!(
        host.add_custom("mail", "Collision", "https://mcp.example.org", false),
        Err("duplicate")
    );
    for id in ["bad id", "../mail", "bad__name", "-leading", "trailing-"] {
        assert_eq!(
            host.add_custom(id, "Bad", "https://mcp.example.org", false),
            Err("invalid_id")
        );
    }
    for endpoint in [
        "http://mcp.example.org",
        "https://localhost/rpc",
        "https://127.0.0.1/rpc",
        "https://10.1.2.3/rpc",
        "https://192.168.1.2/rpc",
        "https://[::1]/rpc",
        "https://[fc00::1]/rpc",
        "https://[fe80::1]/rpc",
        "https://[2001:0::1]/rpc",
        "https://[2002:7f00:1::1]/rpc",
        "https://[::ffff:127.0.0.1]/rpc",
        "https://192.0.2.1/rpc",
        "https://192.0.1.1/rpc",
        "https://[::ffff:192.0.1.1]/rpc",
        "HTTPS://mcp.example.org/rpc",
        "https://mcp.example.org.:443/rpc",
        "https://mcp.example.org:0/rpc",
        "https://mcp.example.org/rpc#fragment",
        "https://mcp.example.invalid/rpc",
        "https://0177.0.0.1/rpc",
        "https://2130706433/rpc",
        "https://0x7f000001/rpc",
        "https://256.0.0.1/rpc",
        "https://user:pass@mcp.example.org/rpc",
        "https://mcp.example.org/rpc?token=x",
    ] {
        assert_eq!(
            host.add_custom("rejected", "Rejected", endpoint, false),
            Err("invalid_url"),
            "{endpoint}"
        );
    }
    for index in 0..15 {
        host_ok(host.add_custom(
            &format!("custom-{index}"),
            "Custom",
            "https://mcp.example.org",
            false,
        ))?;
    }
    assert_eq!(
        host.add_custom("custom-last", "Custom", "https://mcp.example.org", false),
        Err("limit_reached")
    );
    let rows = host_ok(host.list())?;
    let serialized = serde_json::to_string(&rows)?;
    assert!(!serialized.contains("mcp.example.org"));
    assert!(
        rows.iter()
            .any(|row| row.id == "my-service" && !row.builtin)
    );
    host_ok(host.remove_custom("my-service").await)?;
    assert!(
        !host_ok(host.list())?
            .iter()
            .any(|row| row.id == "my-service")
    );
    Ok(())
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

#[tokio::test]
async fn public_runtime_registration_uses_only_host_approved_ids_and_policy()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.add_custom(
        "public-one",
        "Public",
        "https://mcp.example.org/path/@tool",
        false,
    ))?;

    assert_eq!(
        host.register_public_runtime("missing", approved_directory("missing"))
            .await,
        Err("not_found")
    );
    assert_eq!(
        host.register_public_runtime("public-one", approved_directory("wrong-id"))
            .await,
        Err("invalid_binding")
    );
    host_ok(
        host.register_public_runtime("public-one", approved_directory("public-one"))
            .await,
    )?;
    assert!(host.runtime_contains("public-one").await);
    assert_eq!(
        host.register_public_runtime("public-one", approved_directory("public-one"))
            .await,
        Err("duplicate")
    );

    host_ok(host.add_custom(
        "authenticated",
        "Authenticated",
        "https://auth.example.org/mcp",
        true,
    ))?;
    assert_eq!(
        host.register_public_runtime("authenticated", approved_directory("authenticated"))
            .await,
        Err("not_found")
    );
    assert_eq!(
        host.register_public_runtime("mail", approved_directory("mail"))
            .await,
        Err("not_found")
    );
    Ok(())
}

#[tokio::test]
async fn authenticated_runtime_switch_and_disconnect_preserve_the_right_partitions()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    credentials.save(
        "auth-service",
        "account-a",
        &McpSecretToken::new("synthetic-runtime-account-a")?,
    )?;
    credentials.save(
        "auth-service",
        "account-b",
        &McpSecretToken::new("synthetic-runtime-account-b")?,
    )?;
    let host = McpStoreHost::with_credentials(home.path().to_owned(), credentials.clone());
    host_ok(host.add_custom("auth-service", "Auth", "https://auth.example.org/mcp", true))?;
    assert_eq!(
        host.register_authenticated_runtime("auth-service", approved_directory("auth-service"))
            .await,
        Err("not_authenticated")
    );
    host_ok(host.bind_account("auth-service", "account-a"))?;

    let account_a = mcp_account_partition("account-a")?;
    let account_b = mcp_account_partition("account-b")?;
    let other = mcp_account_partition("other-account")?;
    let labels = vec!["auth-service__availability".to_owned()];
    let mut cache = McpPrivateDirectoryCache::open_at(home.path())?;
    cache.save("auth-service", &account_a, "1", &labels, &labels)?;
    cache.save("auth-service", &account_b, "1", &labels, &labels)?;
    cache.save("unrelated", &other, "1", &labels, &labels)?;
    drop(cache);

    host_ok(
        host.register_authenticated_runtime("auth-service", approved_directory("auth-service"))
            .await,
    )?;
    assert_eq!(host.bind_account("auth-service", "account-b"), Err("busy"));
    host_ok(host.switch_account("auth-service", "account-b").await)?;
    assert!(
        host_ok(host.list())?
            .into_iter()
            .find(|row| row.id == "auth-service")
            .unwrap()
            .has_authorization
    );

    let cache = McpPrivateDirectoryCache::open_read_only_at(home.path())?;
    assert_eq!(cache.load("auth-service", &account_a, "1", &labels)?, None);
    assert_eq!(
        cache.load("auth-service", &account_b, "1", &labels)?,
        Some(labels.clone())
    );
    assert_eq!(
        cache.load("unrelated", &other, "1", &labels)?,
        Some(labels.clone())
    );
    drop(cache);

    host_ok(host.add_custom(
        "unregistered-auth",
        "Auth without runtime",
        "https://other-auth.example.org/mcp",
        true,
    ))?;
    host_ok(host.bind_account("unregistered-auth", "account-a"))?;
    McpPrivateDirectoryCache::open_at(home.path())?.save(
        "unregistered-auth",
        &account_a,
        "1",
        &labels,
        &labels,
    )?;
    host_ok(host.switch_account("unregistered-auth", "account-b").await)?;
    let cache = McpPrivateDirectoryCache::open_read_only_at(home.path())?;
    assert_eq!(
        cache.load("unregistered-auth", &account_a, "1", &labels)?,
        None
    );

    host_ok(host.toggle("auth-service", true))?;
    host_ok(host.set_enabled("auth-service", false).await)?;
    assert!(host.runtime_contains("auth-service").await);
    assert_eq!(
        credentials.load("auth-service", "account-b")?.expose(),
        "synthetic-runtime-account-b"
    );
    let row = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "auth-service")
        .unwrap();
    assert!(!row.enabled);
    assert!(row.has_authorization);
    let cache = McpPrivateDirectoryCache::open_read_only_at(home.path())?;
    assert_eq!(
        cache.load("auth-service", &account_b, "1", &labels)?,
        Some(labels.clone())
    );
    assert_eq!(cache.load("unrelated", &other, "1", &labels)?, Some(labels));
    Ok(())
}

#[tokio::test]
async fn switching_unregistered_account_without_profile_directory_still_updates_binding()
-> Result<(), Box<dyn Error>> {
    let root = isolated_profile()?;
    let home = root.path().join("profile-created-later");
    let host = McpStoreHost::with_credentials(home, Arc::new(Credentials::default()));
    host_ok(host.add_custom(
        "unregistered-auth",
        "Auth without runtime",
        "https://other-auth.example.org/mcp",
        true,
    ))?;
    host_ok(host.bind_account("unregistered-auth", "account-a"))?;

    host_ok(host.switch_account("unregistered-auth", "account-b").await)?;
    let row = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "unregistered-auth")
        .ok_or_else(|| io::Error::other("service row missing"))?;
    assert!(row.has_authorization);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn unregistered_revoke_canonicalizes_a_symlinked_profile() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;

    let root = isolated_profile()?;
    let real = root.path().join("real-profile");
    std::fs::create_dir(&real)?;
    let linked = root.path().join("linked-profile");
    symlink(&real, &linked)?;

    let credentials = Arc::new(Credentials::default());
    credentials.save(
        "mail",
        "alice",
        &McpSecretToken::new("fixtureCredentialAlice")?,
    )?;
    let partition = mcp_account_partition("alice")?;
    let labels = vec!["mail__availability".to_owned()];
    McpPrivateDirectoryCache::open_at(&real)?.save("mail", &partition, "1", &labels, &labels)?;

    let host = McpStoreHost::with_credentials(linked, credentials.clone());
    host_ok(host.bind_account("mail", "alice"))?;
    host_ok(host.revoke("mail").await)?;
    assert_eq!(
        credentials.load("mail", "alice"),
        Err(McpCredentialError::Missing)
    );
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(&real)?
            .load("mail", &partition, "1", &labels)?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn registered_revoke_and_remove_clear_runtime_credentials_and_private_cache()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let host = McpStoreHost::with_credentials(home.path().to_owned(), credentials.clone());
    host_ok(host.add_custom("auth-service", "Auth", "https://auth.example.org/mcp", true))?;
    host_ok(host.bind_account("auth-service", "account-a"))?;
    credentials.save(
        "auth-service",
        "account-a",
        &McpSecretToken::new("synthetic-runtime-account-a")?,
    )?;
    let partition = mcp_account_partition("account-a")?;
    let labels = vec!["auth-service__availability".to_owned()];
    McpPrivateDirectoryCache::open_at(home.path())?.save(
        "auth-service",
        &partition,
        "1",
        &labels,
        &labels,
    )?;
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(home.path())?.load(
            "auth-service",
            &partition,
            "1",
            &labels
        )?,
        Some(labels.clone())
    );
    host_ok(
        host.register_authenticated_runtime("auth-service", approved_directory("auth-service"))
            .await,
    )?;

    host_ok(host.revoke("auth-service").await)?;
    assert!(!host.runtime_contains("auth-service").await);
    assert!(
        host_ok(host.list())?
            .iter()
            .any(|row| row.id == "auth-service")
    );
    assert_eq!(
        credentials.load("auth-service", "account-a"),
        Err(McpCredentialError::Missing)
    );
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(home.path())?.load(
            "auth-service",
            &partition,
            "1",
            &labels
        )?,
        None
    );

    host_ok(host.bind_account("auth-service", "account-a"))?;
    credentials.save(
        "auth-service",
        "account-a",
        &McpSecretToken::new("synthetic-runtime-account-a")?,
    )?;
    McpPrivateDirectoryCache::open_at(home.path())?.save(
        "auth-service",
        &partition,
        "1",
        &labels,
        &labels,
    )?;
    host_ok(
        host.register_authenticated_runtime("auth-service", approved_directory("auth-service"))
            .await,
    )?;
    host_ok(host.remove_custom("auth-service").await)?;
    assert!(!host.runtime_contains("auth-service").await);
    assert!(
        !host_ok(host.list())?
            .iter()
            .any(|row| row.id == "auth-service")
    );
    assert_eq!(
        credentials.load("auth-service", "account-a"),
        Err(McpCredentialError::Missing)
    );
    Ok(())
}

#[tokio::test]
async fn enabled_tool_registration_and_shutdown_keep_the_permission_and_data_boundaries()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    credentials.save(
        "auth-service",
        "account-a",
        &McpSecretToken::new("synthetic-runtime-account-a")?,
    )?;
    let host = McpStoreHost::with_credentials(home.path().to_owned(), credentials.clone());
    host_ok(host.add_custom("auth-service", "Auth", "https://auth.example.org/mcp", true))?;
    host_ok(host.bind_account("auth-service", "account-a"))?;
    let partition = mcp_account_partition("account-a")?;
    let labels = vec!["auth-service__availability".to_owned()];
    McpPrivateDirectoryCache::open_at(home.path())?.save(
        "auth-service",
        &partition,
        "1",
        &labels,
        &labels,
    )?;
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(home.path())?.load(
            "auth-service",
            &partition,
            "1",
            &labels
        )?,
        Some(labels.clone())
    );
    host_ok(
        host.register_authenticated_runtime("auth-service", approved_directory("auth-service"))
            .await,
    )?;
    let mut registry = ToolRegistry::new();
    assert_eq!(
        host.register_enabled_tool(
            &mut registry,
            "auth-service",
            "availability",
            serde_json::json!({"type":"object"})
        )
        .await,
        Err("not_enabled")
    );
    host_ok(host.toggle("auth-service", true))?;

    host_ok(host.shutdown().await)?;
    host_ok(host.shutdown().await)?;
    assert!(!host.runtime_contains("auth-service").await);
    assert_eq!(
        credentials.load("auth-service", "account-a")?.expose(),
        "synthetic-runtime-account-a"
    );
    assert_eq!(
        McpPrivateDirectoryCache::open_read_only_at(home.path())?.load(
            "auth-service",
            &partition,
            "1",
            &labels
        )?,
        Some(labels)
    );
    assert_eq!(host.toggle("auth-service", false), Err("unavailable"));
    assert_eq!(
        host.add_custom("another", "Another", "https://another.example.org", false),
        Err("unavailable")
    );
    assert_eq!(
        host.bind_account("auth-service", "account-a"),
        Err("unavailable")
    );
    assert_eq!(
        host.switch_account("auth-service", "account-b").await,
        Err("unavailable")
    );
    assert_eq!(
        host.set_enabled("auth-service", false).await,
        Err("unavailable")
    );
    assert_eq!(host.revoke("auth-service").await, Err("unavailable"));
    assert_eq!(host.remove_custom("auth-service").await, Err("unavailable"));
    assert_eq!(
        host.register_enabled_tool(
            &mut registry,
            "auth-service",
            "availability",
            serde_json::json!({"type":"object"})
        )
        .await,
        Err("unavailable")
    );
    assert_eq!(
        host.register_public_runtime("auth-service", approved_directory("auth-service"))
            .await,
        Err("unavailable")
    );
    Ok(())
}

#[test]
fn shutdown_waits_for_busy_work_without_spin_and_wakes_when_it_finishes()
-> Result<(), Box<dyn Error>> {
    let (parked_tx, parked_rx) = mpsc::sync_channel(1);
    let waiting_for_park = Arc::new(AtomicBool::new(false));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_park({
            let waiting_for_park = waiting_for_park.clone();
            move || {
                if waiting_for_park.load(Ordering::Acquire) {
                    let _ = parked_tx.try_send(());
                }
            }
        })
        .build()?;

    runtime.block_on(async {
        let home = isolated_profile()?;
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let credentials = Arc::new(BlockingDeleteCredentials {
            entries: Credentials::default(),
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        credentials.save(
            "mail",
            "alice",
            &McpSecretToken::new("fixtureCredentialAlice")?,
        )?;
        let host = Arc::new(McpStoreHost::with_credentials(
            home.path().to_owned(),
            credentials,
        ));
        host_ok(host.bind_account("mail", "alice"))?;

        let retiring_host = host.clone();
        let retire = tokio::spawn(async move { retiring_host.revoke("mail").await });
        tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(2)))
            .await??;

        let shutdown_host = host.clone();
        let shutdown = tokio::spawn(async move { shutdown_host.shutdown().await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if host.toggle("mail", true) == Err("unavailable") {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;

        waiting_for_park.store(true, Ordering::Release);
        tokio::task::spawn_blocking(move || parked_rx.recv_timeout(Duration::from_secs(5)))
            .await??;
        assert!(!shutdown.is_finished());

        release_tx.send(())?;
        let retire_result = tokio::time::timeout(Duration::from_secs(2), retire).await??;
        host_ok(retire_result)?;
        let shutdown_result = tokio::time::timeout(Duration::from_secs(2), shutdown).await??;
        host_ok(shutdown_result)?;
        Ok::<_, Box<dyn Error>>(())
    })?;
    Ok(())
}

#[tokio::test]
async fn shutdown_returns_immediately_when_no_operation_is_busy() -> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    let mut shutdown = Box::pin(host.shutdown());
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    match shutdown.as_mut().poll(&mut context) {
        Poll::Ready(result) => host_ok(result)?,
        Poll::Pending => {
            return Err(io::Error::other("idle shutdown did not complete on first poll").into());
        }
    }
    Ok(())
}

#[tokio::test]
async fn reset_document_clears_enablement_and_keeps_runtime_registration()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.add_custom("public-one", "Public", "https://mcp.example.org/mcp", false))?;
    host_ok(host.toggle("public-one", true))?;
    host_ok(
        host.register_public_runtime("public-one", approved_directory("public-one"))
            .await,
    )?;

    host.reset_document();
    let disconnected = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match host.set_enabled("public-one", false).await {
                Ok(()) => break Ok(()),
                Err("busy") => tokio::task::yield_now().await,
                Err(error) => break Err(error),
            }
        }
    })
    .await?;
    host_ok(disconnected)?;

    assert!(host.runtime_contains("public-one").await);
    let service = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "public-one")
        .ok_or_else(|| io::Error::other("public runtime service missing after reset"))?;
    assert!(!service.enabled);
    Ok(())
}

#[tokio::test]
async fn runtime_revoke_with_missing_credential_fails_without_unbinding_or_removing_route()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.add_custom("auth-service", "Auth", "https://auth.example.org/mcp", true))?;
    host_ok(host.bind_account("auth-service", "account-a"))?;
    host_ok(
        host.register_authenticated_runtime("auth-service", approved_directory("auth-service"))
            .await,
    )?;

    host_ok(host.revoke("auth-service").await)?;
    assert!(!host.runtime_contains("auth-service").await);
    let row = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "auth-service")
        .unwrap();
    assert!(!row.has_authorization);
    Ok(())
}

#[test]
fn public_integer_ipv4_and_public_ipv4_mapped_ipv6_are_accepted() -> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.add_custom("integer-ip", "Integer IP", "https://134744072/rpc", false))?;
    host_ok(host.add_custom(
        "mapped-ip",
        "Mapped IP",
        "https://[::ffff:8.8.8.8]/rpc",
        false,
    ))?;
    let rows = host_ok(host.list())?;
    assert!(rows.iter().any(|row| row.id == "integer-ip"));
    assert!(rows.iter().any(|row| row.id == "mapped-ip"));
    Ok(())
}

#[tokio::test]
async fn retire_rejects_relative_profile_before_deleting_the_credential()
-> Result<(), Box<dyn Error>> {
    let credentials = Arc::new(Credentials::default());
    credentials.save(
        "mail",
        "alice",
        &McpSecretToken::new("fixtureCredentialAlice")?,
    )?;
    let host = McpStoreHost::with_credentials(
        std::path::PathBuf::from("relative-profile-for-mcp-store-test"),
        credentials.clone(),
    );
    host_ok(host.bind_account("mail", "alice"))?;

    assert_eq!(host.revoke("mail").await, Err("unavailable"));
    assert_eq!(
        credentials.load("mail", "alice")?.expose(),
        "fixtureCredentialAlice"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_retire_keeps_the_service_busy_until_cleanup_finishes()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let credentials = Arc::new(BlockingDeleteCredentials {
        entries: Credentials::default(),
        started: started_tx,
        release: Mutex::new(release_rx),
    });
    credentials.save(
        "mail",
        "alice",
        &McpSecretToken::new("fixtureCredentialAlice")?,
    )?;
    let host = Arc::new(McpStoreHost::with_credentials(
        home.path().to_owned(),
        credentials.clone(),
    ));
    host_ok(host.bind_account("mail", "alice"))?;
    host_ok(host.toggle("mail", true))?;

    let retiring_host = host.clone();
    let retire = tokio::spawn(async move { retiring_host.revoke("mail").await });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(2))).await??;
    retire.abort();
    assert!(retire.await.unwrap_err().is_cancelled());

    host.reset_document();
    assert_eq!(host.toggle("mail", true), Err("busy"));
    let mail = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "mail")
        .unwrap();
    assert!(!mail.enabled);

    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match host.revoke("mail").await {
                Err("busy") => tokio::task::yield_now().await,
                result => break result,
            }
        }
    })
    .await??;
    assert_eq!(
        credentials.load("mail", "alice"),
        Err(McpCredentialError::Missing)
    );
    Ok(())
}

#[test]
fn document_reset_clears_enabled_but_preserves_host_managed_custom_service_and_account()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let credentials = Arc::new(Credentials::default());
    let host = McpStoreHost::with_credentials(home.path().to_owned(), credentials);
    host_ok(host.add_custom("notes", "Notes", "https://notes.example/mcp", true))?;
    host_ok(host.bind_account("notes", "workspace-account"))?;
    host_ok(host.toggle("notes", true))?;

    host.reset_document();
    let notes = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "notes")
        .unwrap();
    assert!(!notes.enabled);
    assert!(notes.has_authorization);
    assert_eq!(notes.connection_status, "disabled");
    host_ok(host.toggle("notes", true))?;
    let notes = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "notes")
        .unwrap();
    assert_eq!(notes.connection_status, "allowed");
    assert!(notes.has_authorization);
    Ok(())
}

#[tokio::test]
async fn revoking_an_already_missing_credential_still_unbinds_the_account()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.bind_account("mail", "alice"))?;
    host_ok(host.toggle("mail", true))?;

    host_ok(host.revoke("mail").await)?;
    let mail = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "mail")
        .unwrap();
    assert_eq!(mail.connection_status, "disabled");
    assert!(!mail.has_authorization);
    host_ok(host.toggle("mail", true))?;
    let mail = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "mail")
        .unwrap();
    assert_eq!(mail.connection_status, "needs_authorization");
    Ok(())
}

#[tokio::test]
async fn failed_private_cache_cleanup_preserves_the_bound_credential() -> Result<(), Box<dyn Error>>
{
    let home = isolated_profile()?;
    std::fs::create_dir(home.path().join("mcp-private-directory-v1.db"))?;
    let credentials = Arc::new(Credentials::default());
    credentials.save(
        "mail",
        "alice",
        &McpSecretToken::new("fixtureCredentialAlice")?,
    )?;
    let host = McpStoreHost::with_credentials(home.path().to_owned(), credentials.clone());
    host_ok(host.bind_account("mail", "alice"))?;

    assert_eq!(host.revoke("mail").await, Err("unavailable"));
    assert_eq!(
        credentials.load("mail", "alice")?.expose(),
        "fixtureCredentialAlice"
    );
    let mail = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "mail")
        .unwrap();
    assert!(mail.has_authorization);
    Ok(())
}

#[test]
fn document_reset_clears_enabled_connection_authorizations() -> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.toggle("calendar", true))?;
    host.reset_document();
    let calendar = host_ok(host.list())?
        .into_iter()
        .find(|row| row.id == "calendar")
        .ok_or_else(|| io::Error::other("calendar row missing"))?;
    assert!(!calendar.enabled);
    assert_eq!(calendar.connection_status, "disabled");
    Ok(())
}

#[tokio::test]
async fn approved_tool_specs_are_redacted_and_unregistered_services_are_skipped()
-> Result<(), Box<dyn Error>> {
    let home = isolated_profile()?;
    let host =
        McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(Credentials::default()));
    host_ok(host.add_custom(
        "approved",
        "Approved service",
        "https://approved.example.org/mcp",
        false,
    ))?;
    host_ok(host.add_custom(
        "disabled",
        "Disabled service",
        "https://disabled.example.org/mcp",
        false,
    ))?;
    host_ok(host.toggle("approved", true))?;
    let schema_marker = "fixture-schema-secret";
    let spec = thalion_desktop::mcp_store::McpToolSpec {
        name: "availability".to_owned(),
        schema: serde_json::json!({"description":schema_marker,"type":"object"}),
    };
    assert!(!format!("{spec:?}").contains(schema_marker));
    host_ok(host.set_approved_tools("approved", vec![spec.clone()]))?;
    host_ok(host.set_approved_tools("disabled", vec![spec]))?;
    assert_eq!(
        host.set_approved_tools(
            "approved",
            vec![
                thalion_desktop::mcp_store::McpToolSpec {
                    name: "availability".to_owned(),
                    schema: serde_json::json!({"type":"object"}),
                },
                thalion_desktop::mcp_store::McpToolSpec {
                    name: "availability".to_owned(),
                    schema: serde_json::json!({"type":"object"}),
                },
            ],
        ),
        Err("duplicate_tool")
    );

    let mut registry = ToolRegistry::new();
    assert_eq!(
        host.register_enabled_tools(&mut registry, &CancelToken::new())
            .await,
        0
    );
    assert!(registry.schemas("session-1").is_empty());
    host_ok(host.shutdown().await)?;
    assert_eq!(
        host.register_enabled_tools(&mut registry, &CancelToken::new())
            .await,
        0
    );
    Ok(())
}
