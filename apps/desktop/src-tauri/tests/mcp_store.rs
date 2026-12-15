use std::{
    collections::HashMap,
    error::Error,
    io,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpPrivateDirectoryCache, McpSecretToken,
    mcp_account_partition,
};
use thalion_desktop::mcp_store::McpStoreHost;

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
