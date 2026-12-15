use std::{
    collections::HashMap,
    error::Error,
    io,
    sync::{Arc, Mutex},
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
        "https://192.0.2.1/rpc",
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
