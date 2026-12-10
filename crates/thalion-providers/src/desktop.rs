//! Desktop provider choices and credentials bound to a verified destination.

use std::fmt;
use std::sync::LazyLock;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use thalion_core::tool::sha256_hex;

use crate::openai::{endpoint_url, normalize_base_url};

#[cfg(feature = "native-vault-smoke")]
pub mod native_smoke;
mod vault;
use vault::{BoundKey, NativeVault, SERVICE, Vault};
mod connection;
mod selection;
pub use connection::{ActiveConnection, PendingConnection, VerifiedConnection};
pub use selection::{
    CheckedChoice, ConfiguredModel, DiscoveredChoice, ModelChoice, ModelSetup, PendingChoice,
    SavedChoice,
};

/// Redacted connection outcomes; provider response bodies and keyring errors never cross the bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionError {
    #[error("no saved credential")]
    MissingKey,
    #[error("invalid credential")]
    InvalidKey,
    #[error("secure storage unavailable")]
    Keyring,
    #[error("local settings unavailable")]
    Storage,
    #[error("the saved model selection changed")]
    Changed,
    #[error("the saved model selection is unsupported")]
    UnsupportedSelection,
    #[error("invalid model")]
    Model,
    #[error("compatibility checks were inconclusive")]
    Inconclusive,
    #[error("provider request failed: {0:?}")]
    Request(thalion_core::provider::ProviderErrorKind),
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Protocol {
    OpenaiCompatible,
    Anthropic,
    Gemini,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: String,
    protocol: Protocol,
    endpoint: Option<String>,
}

static DEFINITIONS: LazyLock<Result<Vec<Definition>, ProfileError>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("desktop/presets.json")).map_err(|_| ProfileError::Preset)
});

/// A shipped picker choice. Display labels are localized by its stable identifier.
#[derive(Debug, Serialize)]
pub struct Preset {
    pub id: String,
    pub custom_endpoint: bool,
}

/// Return the shipped choices in display order, with the default first.
pub fn presets() -> Result<Vec<Preset>, ProfileError> {
    Ok(DEFINITIONS
        .as_ref()
        .map_err(|error| *error)?
        .iter()
        .map(|definition| Preset {
            id: definition.id.clone(),
            custom_endpoint: definition.endpoint.is_none(),
        })
        .collect())
}

/// No value in a validation error contains the submitted address or account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("unknown provider preset")]
    Preset,
    #[error("invalid provider address")]
    Endpoint,
    #[error("invalid provider account")]
    Account,
}

/// A validated native connection plan. Its keyring service is never supplied by the webview.
pub struct ConnectionProfile {
    definition: &'static Definition,
    base: Url,
    slot: String,
}

impl fmt::Debug for ConnectionProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectionProfile")
            .field("preset", &self.definition.id)
            .finish_non_exhaustive()
    }
}

impl ConnectionProfile {
    /// Resolve a preset and keyring account without performing any I/O.
    pub fn new(preset: &str, address: Option<&str>, account: &str) -> Result<Self, ProfileError> {
        let definition = DEFINITIONS
            .as_ref()
            .map_err(|error| *error)?
            .iter()
            .find(|item| item.id == preset)
            .ok_or(ProfileError::Preset)?;
        if account.is_empty()
            || account.len() > 128
            || account.trim() != account
            || account.chars().any(char::is_control)
        {
            return Err(ProfileError::Account);
        }
        let raw = match (definition.endpoint.as_deref(), address) {
            (Some(fixed), None) => fixed,
            (None, Some(custom)) => custom,
            _ => return Err(ProfileError::Endpoint),
        };
        let base = secure_base(raw).ok_or(ProfileError::Endpoint)?;
        let endpoint = match definition.protocol {
            Protocol::OpenaiCompatible => endpoint_url(&base, "chat/completions"),
            Protocol::Anthropic => endpoint_url(&base, "messages"),
            Protocol::Gemini => crate::gemini::api_endpoint(&base, "models"),
        };
        let slot = sha256_hex(
            format!("thalion-desktop-key-v1\0{preset}\0{endpoint}\0{account}").as_bytes(),
        );
        Ok(Self {
            definition,
            base,
            slot,
        })
    }
}

fn secure_base(raw: &str) -> Option<Url> {
    if raw.len() > 2048
        || raw.chars().any(|character| {
            character.is_control() || character.is_whitespace() || character == '\\'
        })
    {
        return None;
    }
    let (_, rest) = raw.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let base = normalize_base_url(raw)?;
    (base.scheme() == "https" && base.as_str().len() <= 2048).then_some(base)
}

#[cfg(test)]
mod tests;
