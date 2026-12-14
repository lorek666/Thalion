//! OS keyring adapter for MCP OAuth and API credentials.

use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpSecretToken, keyring_service_name,
    validate_mcp_account,
};

/// Stores MCP credentials in the platform keyring using `thalion/mcp/<server_id>`.
pub struct McpKeyringCredentialStore;

impl McpCredentialStore for McpKeyringCredentialStore {
    fn load(&self, server_id: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        let service = keyring_service_name(server_id)?;
        validate_mcp_account(account)?;
        native_load(&service, account)
    }

    fn save(
        &self,
        server_id: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        let service = keyring_service_name(server_id)?;
        validate_mcp_account(account)?;
        native_save(&service, account, token)
    }

    fn delete(&self, server_id: &str, account: &str) -> Result<(), McpCredentialError> {
        let service = keyring_service_name(server_id)?;
        validate_mcp_account(account)?;
        native_delete(&service, account)
    }
}

#[cfg(all(
    feature = "desktop-connections",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn native_load(service: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
    let entry =
        keyring::Entry::new(service, account).map_err(|_| McpCredentialError::Unavailable)?;
    let secret = entry.get_password().map_err(|error| match error {
        keyring::Error::NoEntry => McpCredentialError::Missing,
        _ => McpCredentialError::Unavailable,
    })?;
    McpSecretToken::new(secret)
}

#[cfg(all(
    feature = "desktop-connections",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn native_save(
    service: &str,
    account: &str,
    token: &McpSecretToken,
) -> Result<(), McpCredentialError> {
    let entry =
        keyring::Entry::new(service, account).map_err(|_| McpCredentialError::Unavailable)?;
    entry
        .set_password(token.expose())
        .map_err(|_| McpCredentialError::Unavailable)
}

#[cfg(all(
    feature = "desktop-connections",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn native_delete(service: &str, account: &str) -> Result<(), McpCredentialError> {
    let entry =
        keyring::Entry::new(service, account).map_err(|_| McpCredentialError::Unavailable)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(McpCredentialError::Unavailable),
    }
}

#[cfg(not(all(
    feature = "desktop-connections",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
)))]
fn native_load(_: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
    Err(McpCredentialError::Unsupported)
}

#[cfg(not(all(
    feature = "desktop-connections",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
)))]
fn native_save(_: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
    Err(McpCredentialError::Unsupported)
}

#[cfg(not(all(
    feature = "desktop-connections",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
)))]
fn native_delete(_: &str, _: &str) -> Result<(), McpCredentialError> {
    Err(McpCredentialError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_bindings_are_rejected_before_accessing_the_system_keyring() {
        let store = McpKeyringCredentialStore;
        let token = McpSecretToken::new("sk-test-mcp-oauth-a").unwrap();
        for server in ["", "..", "mail/path", "mail\\path", "mail\n", "mail name"] {
            assert_eq!(
                store.load(server, "account"),
                Err(McpCredentialError::InvalidBinding)
            );
            assert_eq!(
                store.save(server, "account", &token),
                Err(McpCredentialError::InvalidBinding)
            );
            assert_eq!(
                store.delete(server, "account"),
                Err(McpCredentialError::InvalidBinding)
            );
        }
        assert_eq!(
            store.load(&"x".repeat(97), "account"),
            Err(McpCredentialError::InvalidBinding)
        );
        assert_eq!(
            store.load("mail", "account/path"),
            Err(McpCredentialError::InvalidBinding)
        );
    }

    #[cfg(not(feature = "desktop-connections"))]
    #[test]
    fn disabled_native_keyring_returns_a_controlled_error_without_disk_fallback() {
        let store = McpKeyringCredentialStore;
        let token = McpSecretToken::new("sk-test-mcp-oauth-a").unwrap();
        assert_eq!(
            store.load("mail", "account"),
            Err(McpCredentialError::Unsupported)
        );
        assert_eq!(
            store.save("mail", "account", &token),
            Err(McpCredentialError::Unsupported)
        );
        assert_eq!(
            store.delete("mail", "account"),
            Err(McpCredentialError::Unsupported)
        );
    }
}
