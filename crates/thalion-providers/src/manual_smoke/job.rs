use std::time::Duration;

use crate::anthropic::{AnthropicConfig, AnthropicProvider};
use crate::gemini::{GeminiConfig, GeminiProvider};
use crate::openai::{
    self, CredentialError, KeySource, OpenAiCompatibleConfig, OpenAiCompatibleProvider, SecretKey,
};

use super::{Failure, Receipt};

enum Plan {
    Relay(String),
    Anthropic,
    Gemini,
}

struct JobKey(SecretKey);

impl KeySource for JobKey {
    fn load(&self, _: &str, _: &str) -> Result<SecretKey, CredentialError> {
        Ok(self.0.clone())
    }
}

pub(super) struct Settings {
    plan: Plan,
    model: String,
    key: JobKey,
}

impl Settings {
    pub(super) fn read(mut read: impl FnMut(&str) -> Option<String>) -> Result<Self, Failure> {
        for (name, value) in [
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_EVENT_NAME", "workflow_dispatch"),
            ("GITHUB_REF", "refs/heads/main"),
            ("GITHUB_REF_PROTECTED", "true"),
        ] {
            if read(name).as_deref() != Some(value) {
                return Err(Failure::Context);
            }
        }
        let selected = read("THALION_SMOKE_PROVIDER").ok_or(Failure::Configuration)?;
        if read("THALION_SMOKE_ACCOUNT_PROVIDER").as_deref() != Some(selected.as_str()) {
            return Err(Failure::Configuration);
        }
        let model = read("THALION_SMOKE_MODEL").ok_or(Failure::Configuration)?;
        if model.len() > 256
            || model
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
            || !model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:".contains(&byte))
        {
            return Err(Failure::Configuration);
        }
        let base = read("THALION_SMOKE_RELAY_BASE").filter(|value| !value.is_empty());
        let plan = match (selected.as_str(), base) {
            ("relay", Some(raw)) => {
                let url = openai::normalize_base_url(&raw)
                    .filter(|url| url.scheme() == "https")
                    .ok_or(Failure::Configuration)?;
                Plan::Relay(url.into())
            }
            ("anthropic", None) => Plan::Anthropic,
            ("gemini", None) => Plan::Gemini,
            _ => return Err(Failure::Configuration),
        };
        let value = read("THALION_SMOKE_KEY")
            .filter(|key| {
                !key.is_empty()
                    && !key.chars().any(char::is_whitespace)
                    && !key.chars().any(char::is_control)
            })
            .ok_or(Failure::Configuration)?;
        Ok(Self {
            plan,
            model,
            key: JobKey(SecretKey::new(value)),
        })
    }
}

/// Validate the manual dispatch context, then probe only the selected test account.
pub async fn run_job() -> Result<Receipt, Failure> {
    let settings = Settings::read(|name| std::env::var(name).ok())?;
    let timeout = Duration::from_secs(20);
    let service = "thalion-manual-smoke";
    let account = "test-account";
    match settings.plan {
        Plan::Relay(base) => {
            let mut config = OpenAiCompatibleConfig::new(base, service, account);
            config.timeout = timeout;
            OpenAiCompatibleProvider::connect_with_source(config, &settings.key)
                .map_err(|_| Failure::Configuration)?
                .manual_smoke(&settings.model)
                .await
        }
        Plan::Anthropic => {
            let mut config = AnthropicConfig::official(service, account);
            config.timeout = timeout;
            AnthropicProvider::connect_with_source(config, &settings.key)
                .map_err(|_| Failure::Configuration)?
                .manual_smoke(&settings.model)
                .await
        }
        Plan::Gemini => {
            let mut config = GeminiConfig::official(service, account);
            config.timeout = timeout;
            GeminiProvider::connect_with_source(config, &settings.key)
                .map_err(|_| Failure::Configuration)?
                .manual_smoke(&settings.model)
                .await
        }
    }
}
