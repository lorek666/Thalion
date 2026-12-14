//! Credential boundaries used by authenticated MCP transports.

pub use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpSecretToken, keyring_service_name,
    mcp_account_partition, validate_mcp_account,
};
