use std::{fmt, sync::Arc};

/// Errors exposed by an MCP credential backend. None of the variants contain a
/// token, account value, server value, or backend error text.
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum McpCredentialError {
    #[error("invalid MCP credential binding")]
    InvalidBinding,
    #[error("invalid MCP secret token")]
    InvalidToken,
    #[error("MCP credential is missing")]
    Missing,
    #[error("MCP credential storage is unavailable")]
    Unavailable,
    #[error("MCP credential storage is unsupported on this platform")]
    Unsupported,
}

/// An OAuth token or API key whose formatting and diagnostic output are controlled.
#[derive(Clone, PartialEq, Eq)]
pub struct McpSecretToken(Arc<str>);

impl McpSecretToken {
    /// Construct a token without accepting whitespace or control characters.
    pub fn new(token: impl Into<String>) -> Result<Self, McpCredentialError> {
        let token = token.into();
        if token.is_empty()
            || token.len() > 4096
            || !token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(McpCredentialError::InvalidToken);
        }
        Ok(Self(token.into()))
    }

    /// Borrow the secret only at the keyring or request boundary.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for McpSecretToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("McpSecretToken([REDACTED])")
    }
}

impl fmt::Display for McpSecretToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

/// Synchronous credential storage boundary. Implementations must never include
/// secret material in errors or logs.
pub trait McpCredentialStore: Send + Sync {
    /// Load one server credential for one account.
    fn load(&self, server_id: &str, account: &str) -> Result<McpSecretToken, McpCredentialError>;
    /// Store one server credential for one account.
    fn save(
        &self,
        server_id: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError>;
    /// Delete one server credential for one account. Missing entries are success.
    fn delete(&self, server_id: &str, account: &str) -> Result<(), McpCredentialError>;
}

/// Validate a server id and construct its exact keyring service name.
pub fn keyring_service_name(server_id: &str) -> Result<String, McpCredentialError> {
    if !binding_identifier(server_id) {
        return Err(McpCredentialError::InvalidBinding);
    }
    Ok(format!("thalion/mcp/{server_id}"))
}

/// Validate the account name used as the keyring username and private partition input.
pub fn validate_mcp_account(account: &str) -> Result<(), McpCredentialError> {
    (!account.is_empty()
        && account.len() <= 256
        && account.trim() == account
        && !account.contains('/')
        && !account.contains('\\')
        && account
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace()))
    .then_some(())
    .ok_or(McpCredentialError::InvalidBinding)
}

fn binding_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value.trim() == value
        && !value.contains("..")
        && !value.contains('/')
        && !value.contains('\\')
        && value
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-+".contains(&byte))
}
