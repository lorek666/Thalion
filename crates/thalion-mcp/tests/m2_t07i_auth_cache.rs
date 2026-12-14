use std::{collections::BTreeMap, fs, sync::Mutex};

use tempfile::tempdir;
use thalion_core::store::McpPrivateDirectoryCache;
use thalion_mcp::{
    McpCredentialError, McpCredentialStore, McpSecretToken, keyring_service_name,
    mcp_account_partition,
};

#[derive(Default)]
struct MemoryCredentials(Mutex<BTreeMap<(String, String), McpSecretToken>>);

impl McpCredentialStore for MemoryCredentials {
    fn load(&self, server_id: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .get(&(server_id.to_owned(), account.to_owned()))
            .cloned()
            .ok_or(McpCredentialError::Missing)
    }

    fn save(
        &self,
        server_id: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .insert((server_id.to_owned(), account.to_owned()), token.clone());
        Ok(())
    }

    fn delete(&self, server_id: &str, account: &str) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .remove(&(server_id.to_owned(), account.to_owned()));
        Ok(())
    }
}

#[test]
fn credentials_are_redacted_and_server_names_are_strict() {
    let token = McpSecretToken::new("sk-test-mcp-oauth-r").unwrap();
    let debug = format!("{token:?}");
    let display = token.to_string();
    assert!(!debug.contains("sk-test-mcp-oauth-r"));
    assert!(!display.contains("sk-test-mcp-oauth-r"));
    assert_eq!(keyring_service_name("mail").unwrap(), "thalion/mcp/mail");
    for invalid in [
        "",
        " ",
        "mail/server",
        "mail\\server",
        "..",
        "mail..server",
        "mail\n",
    ] {
        assert!(keyring_service_name(invalid).is_err(), "{invalid:?}");
    }
    let partition = mcp_account_partition("user@example.test").unwrap();
    assert_eq!(partition.len(), 64);
    assert!(!partition.contains("user@example.test"));
    let invalid = McpSecretToken::new("\n").unwrap_err().to_string();
    assert!(!invalid.contains("sk-test-mcp-oauth"));
    let absent = MemoryCredentials::default()
        .load("mail", "account-a")
        .unwrap_err()
        .to_string();
    assert!(!absent.contains("sk-test-mcp-oauth-r"));
}

#[test]
fn private_directory_is_partitioned_and_clearable_without_token_bytes() {
    let home = tempdir().unwrap();
    let root = std::fs::canonicalize(home.path()).unwrap();
    let mut cache = McpPrivateDirectoryCache::open_at(&root).unwrap();
    cache
        .save(
            "mail",
            &mcp_account_partition("account-a").unwrap(),
            "v1",
            &["mail__inbox".into()],
            &["mail__inbox".into()],
        )
        .unwrap();
    cache
        .save(
            "mail",
            &mcp_account_partition("account-b").unwrap(),
            "v1",
            &["mail__calendar".into()],
            &["mail__calendar".into()],
        )
        .unwrap();
    cache
        .save(
            "calendar",
            &mcp_account_partition("account-b").unwrap(),
            "v1",
            &["calendar__today".into()],
            &["calendar__today".into()],
        )
        .unwrap();
    cache
        .save(
            "archive",
            &mcp_account_partition("account-a").unwrap(),
            "v1",
            &["archive__search".into()],
            &["archive__search".into()],
        )
        .unwrap();
    assert_eq!(
        cache
            .load(
                "mail",
                &mcp_account_partition("account-a").unwrap(),
                "v1",
                &["mail__inbox".into()]
            )
            .unwrap(),
        Some(vec!["mail__inbox".to_owned()])
    );
    assert_eq!(
        cache
            .load(
                "mail",
                &mcp_account_partition("account-b").unwrap(),
                "v1",
                &["mail__inbox".into()]
            )
            .unwrap(),
        None
    );
    cache
        .clear_account(&mcp_account_partition("account-a").unwrap())
        .unwrap();
    assert!(
        cache
            .load(
                "mail",
                &mcp_account_partition("account-a").unwrap(),
                "v1",
                &["mail__inbox".into()]
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(
        cache
            .load(
                "calendar",
                &mcp_account_partition("account-b").unwrap(),
                "v1",
                &["calendar__today".into()]
            )
            .unwrap(),
        Some(vec!["calendar__today".to_owned()])
    );
    assert!(
        cache
            .load(
                "archive",
                &mcp_account_partition("account-a").unwrap(),
                "v1",
                &["archive__search".into()]
            )
            .unwrap()
            .is_none()
    );
    cache
        .clear_partition("mail", &mcp_account_partition("account-b").unwrap())
        .unwrap();
    assert!(
        cache
            .load(
                "mail",
                &mcp_account_partition("account-b").unwrap(),
                "v1",
                &["mail__calendar".into()]
            )
            .unwrap()
            .is_none()
    );
    cache.clear_service("calendar").unwrap();
    assert!(
        cache
            .load(
                "calendar",
                &mcp_account_partition("account-b").unwrap(),
                "v1",
                &["calendar__today".into()]
            )
            .unwrap()
            .is_none()
    );
    let bytes = fs::read(root.join("mcp-private-directory-v1.db")).unwrap();
    for secret in [
        b"sk-test-mcp-oauth-a".as_slice(),
        b"sk-test-mcp-oauth-b",
        b"mail__inbox",
        b"mail__calendar",
        b"calendar__today",
        b"archive__search",
    ] {
        assert!(!bytes.windows(secret.len()).any(|window| window == secret));
    }
    assert!(
        !bytes
            .windows(b"account-a".len())
            .any(|window| window == b"account-a")
    );
}
