//! Validation and dispatch for the three existing provider adapters.

use clap::ValueEnum;
use thalion_core::provider::{ModelInfo, Provider, ProviderErrorKind, SelfCheckReport};
use thalion_core::store::StoreError;
use thalion_core::tool::sha256_hex;
use thalion_providers::{anthropic, gemini, openai};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum ProviderChoice {
    #[default]
    Relay,
    Anthropic,
    Gemini,
}

pub(crate) enum ConnectionPlan {
    Relay(openai::OpenAiCompatibleConfig, String),
    Anthropic(anthropic::AnthropicConfig),
    Gemini(gemini::GeminiConfig),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ConfigError {
    MissingRelay,
    OfficialWithUrl,
    BadUrl,
    BadAccount,
}

impl ConnectionPlan {
    /// Pure validation. Do not access keyring, build clients or do any I/O here.
    pub fn new(
        kind: ProviderChoice,
        explicit_url: Option<&str>,
        relay_env: Option<&str>,
        account: &str,
    ) -> Result<Self, ConfigError> {
        if account.trim().is_empty() || account.chars().any(char::is_control) {
            return Err(ConfigError::BadAccount);
        }
        match kind {
            ProviderChoice::Relay => {
                let base = explicit_url
                    .or(relay_env)
                    .ok_or(ConfigError::MissingRelay)?;
                let endpoint =
                    openai::relay_completion_endpoint(base).map_err(|_| ConfigError::BadUrl)?;
                Ok(Self::Relay(
                    openai::OpenAiCompatibleConfig::new(base, "thalion", account),
                    endpoint,
                ))
            }
            _ if explicit_url.is_some() => Err(ConfigError::OfficialWithUrl),
            ProviderChoice::Anthropic => Ok(Self::Anthropic(anthropic::AnthropicConfig::official(
                "thalion-anthropic",
                account,
            ))),
            ProviderChoice::Gemini => Ok(Self::Gemini(gemini::GeminiConfig::official(
                "thalion-gemini",
                account,
            ))),
        }
    }

    pub fn id(&self) -> &'static str {
        match self {
            Self::Relay(..) => "openai-compatible",
            Self::Anthropic(_) => "anthropic",
            Self::Gemini(_) => "gemini",
        }
    }

    /// Digest the nonsecret endpoint and keyring slot identity only; a
    /// credential itself is never supplied to this method.
    pub fn identity(&self) -> anyhow::Result<String> {
        let (endpoint, service, account) = match self {
            Self::Relay(config, endpoint) => (
                endpoint.as_str(),
                config.keyring_service.as_str(),
                config.keyring_account.as_str(),
            ),
            Self::Anthropic(config) => (
                anthropic::OFFICIAL_BASE_URL,
                config.keyring_service.as_str(),
                config.keyring_account.as_str(),
            ),
            Self::Gemini(config) => (
                gemini::OFFICIAL_BASE_URL,
                config.keyring_service.as_str(),
                config.keyring_account.as_str(),
            ),
        };
        Ok(sha256_hex(&serde_json::to_vec(&[
            self.id(),
            endpoint,
            service,
            account,
        ])?))
    }

    pub fn connect(self, locale: &str) -> anyhow::Result<Connection> {
        let service = match &self {
            Self::Relay(..) => "thalion",
            Self::Anthropic(_) => "thalion-anthropic",
            Self::Gemini(_) => "thalion-gemini",
        };
        let connected = match self {
            Self::Relay(config, _) => {
                openai::OpenAiCompatibleProvider::connect(config).map(Connection::Relay)
            }
            Self::Anthropic(config) => {
                anthropic::AnthropicProvider::connect(config).map(Connection::Anthropic)
            }
            Self::Gemini(config) => gemini::GeminiProvider::connect(config).map(Connection::Gemini),
        };
        connected.map_err(|error| init_error(error, service, locale))
    }
}

pub(crate) enum Connection {
    Relay(openai::OpenAiCompatibleProvider),
    Anthropic(anthropic::AnthropicProvider),
    Gemini(gemini::GeminiProvider),
}

impl Connection {
    pub fn provider(&self) -> &dyn Provider {
        match self {
            Self::Relay(provider) => provider,
            Self::Anthropic(provider) => provider,
            Self::Gemini(provider) => provider,
        }
    }

    pub async fn check(
        &self,
        model: &str,
        retest: bool,
    ) -> Result<(SelfCheckReport, bool), StoreError> {
        match self {
            Self::Relay(provider) => provider.check_connection_model(model, retest).await,
            Self::Anthropic(provider) => provider.check_connection_model(model, retest).await,
            Self::Gemini(provider) => provider.check_connection_model(model, retest).await,
        }
    }

    pub async fn models(&self, locale: &str) -> anyhow::Result<Vec<ModelInfo>> {
        self.provider()
            .list_models()
            .await
            .map_err(|error| check_error(error.category(), locale))
    }
}

pub(crate) fn config_error(error: ConfigError, locale: &str) -> anyhow::Error {
    anyhow::anyhow!(match error {
        ConfigError::MissingRelay => t!("cli.errors.base_url_required", locale = locale),
        ConfigError::OfficialWithUrl => t!("cli.errors.official_endpoint_fixed", locale = locale),
        ConfigError::BadUrl => t!("cli.errors.invalid_endpoint", locale = locale),
        ConfigError::BadAccount => t!("cli.errors.invalid_account", locale = locale),
    })
}

fn init_error(error: openai::ProviderInitError, service: &str, locale: &str) -> anyhow::Error {
    use openai::{CredentialError as Key, ProviderInitError as Error};
    anyhow::anyhow!(match error {
        Error::BadUrl => t!("cli.errors.invalid_endpoint", locale = locale),
        Error::Credential(Key::UnsupportedPlatform) =>
            t!("cli.errors.keyring_platform", locale = locale),
        Error::Credential(Key::MissingKey) | Error::EmptyKey => t!(
            "cli.errors.saved_key_required",
            locale = locale,
            service = service
        ),
        Error::CapabilityStorage => t!("cli.errors.capability_storage_failed", locale = locale),
        Error::Client(_) | Error::Credential(Key::Unavailable) =>
            t!("cli.errors.provider_unavailable", locale = locale),
    })
}

pub(crate) fn check_error(kind: ProviderErrorKind, locale: &str) -> anyhow::Error {
    anyhow::anyhow!(match kind {
        ProviderErrorKind::BadUrl => t!("cli.errors.invalid_endpoint", locale = locale),
        ProviderErrorKind::InvalidKey => t!("cli.errors.rejected_key", locale = locale),
        ProviderErrorKind::InsufficientBalance =>
            t!("cli.errors.provider_balance", locale = locale),
        ProviderErrorKind::RateLimited => t!("cli.errors.provider_busy", locale = locale),
        ProviderErrorKind::Timeout | ProviderErrorKind::Network =>
            t!("cli.errors.model_unavailable", locale = locale),
        _ => t!("cli.errors.connection_failed", locale = locale),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t18_pure_provider_plans_resolve_official_presets_and_isolate_relay_accounts()
    -> anyhow::Result<()> {
        let resolve = |kind, url, env, account| {
            ConnectionPlan::new(kind, url, env, account).map_err(|error| config_error(error, "en"))
        };
        let anthropic = resolve(
            ProviderChoice::Anthropic,
            None,
            Some("https://relay.invalid"),
            "default",
        )?;
        let gemini = resolve(
            ProviderChoice::Gemini,
            None,
            Some("https://relay.invalid"),
            "default",
        )?;
        assert_eq!(anthropic.id(), "anthropic");
        assert_eq!(gemini.id(), "gemini");
        assert!(matches!(&anthropic, ConnectionPlan::Anthropic(config) if
            config.base_url == anthropic::OFFICIAL_BASE_URL && config.keyring_service == "thalion-anthropic"));
        assert!(
            matches!(&gemini, ConnectionPlan::Gemini(config) if config.keyring_service == "thalion-gemini")
        );
        assert!(
            resolve(
                ProviderChoice::Gemini,
                Some("https://relay.invalid"),
                None,
                "default"
            )
            .is_err()
        );
        assert_ne!(anthropic.identity()?, gemini.identity()?);
        let one = resolve(
            ProviderChoice::Relay,
            Some("https://relay.invalid/"),
            None,
            "first",
        )?;
        let alias = resolve(
            ProviderChoice::Relay,
            Some("https://RELAY.invalid:443/v1"),
            None,
            "first",
        )?;
        let other_url = resolve(
            ProviderChoice::Relay,
            Some("https://other.invalid"),
            None,
            "first",
        )?;
        let other_account = resolve(
            ProviderChoice::Relay,
            Some("https://relay.invalid/"),
            None,
            "second",
        )?;
        assert_eq!(one.identity()?, alias.identity()?);
        assert_ne!(one.identity()?, other_url.identity()?);
        assert_ne!(one.identity()?, other_account.identity()?);
        Ok(())
    }
}
