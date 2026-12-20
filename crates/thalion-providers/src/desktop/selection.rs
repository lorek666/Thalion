use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use thalion_core::diagnostics::DiagnosticCapabilities;
use thalion_core::provider::{Provider, SelfCheckKind, SelfCheckReport};
use thalion_core::store::{ModelSelectionIndex, ModelSelectionRef, SavedModelRef};
use thalion_core::tool::sha256_hex;

use super::{BoundKey, ConnectionError, ConnectionProfile, PendingConnection, VerifiedConnection};
use crate::catalog::ModelCatalog;
use crate::openai::SecretKey;
#[cfg(feature = "native-vault-smoke")]
pub(crate) mod probe;
mod records;
use records::{NativeRecords, Records};

#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct ModelChoice {
    pub preset: String,
    pub address: Option<String>,
    pub model: String,
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "choice", rename_all = "snake_case")]
pub enum SavedChoice<'a> {
    Missing,
    Unavailable,
    Present(&'a ModelChoice),
}

/// Snapshot for one settings editor. No OS account, path or credential is supplied by the webview.
pub struct ModelSetup {
    home: PathBuf,
    scope: String,
    baseline: Option<ModelSelectionRef>,
    prior: Option<(ModelChoice, String)>,
}

impl ModelSetup {
    pub fn open(home: &Path) -> Result<Self, ConnectionError> {
        Self::open_with(home, &NativeRecords)
    }

    fn open_with(home: &Path, records: &impl Records) -> Result<Self, ConnectionError> {
        let index = ModelSelectionIndex::open_at(home).map_err(|_| ConnectionError::Storage)?;
        let home = home.canonicalize().map_err(|_| ConnectionError::Storage)?;
        let scope = sha256_hex(home.as_os_str().as_encoded_bytes());
        let baseline = match index.read().map_err(|_| ConnectionError::Storage)? {
            SavedModelRef::Missing => None,
            SavedModelRef::Present(identity) => Some(identity),
            SavedModelRef::Unsupported => return Err(ConnectionError::UnsupportedSelection),
        };
        let prior = match baseline
            .map(|identity| records::read(&records::account(&scope, identity), records))
        {
            Some(Ok(saved)) => Some((saved.choice, saved.bound)),
            Some(Err(ConnectionError::MissingKey)) | None => None,
            Some(Err(error)) => return Err(error),
        };
        if index.read().map_err(|_| ConnectionError::Storage)?
            != baseline.map_or(SavedModelRef::Missing, SavedModelRef::Present)
        {
            return Err(ConnectionError::Changed);
        }
        Ok(Self {
            home,
            scope,
            baseline,
            prior,
        })
    }

    pub fn view(&self) -> SavedChoice<'_> {
        match (&self.prior, self.baseline) {
            (Some((choice, _)), _) => SavedChoice::Present(choice),
            (None, Some(_)) => SavedChoice::Unavailable,
            (None, None) => SavedChoice::Missing,
        }
    }

    fn current_index(&self) -> Result<ModelSelectionIndex, ConnectionError> {
        let index =
            ModelSelectionIndex::open_at(&self.home).map_err(|_| ConnectionError::Storage)?;
        let expected = self
            .baseline
            .map_or(SavedModelRef::Missing, SavedModelRef::Present);
        if index.read().map_err(|_| ConnectionError::Storage)? != expected {
            return Err(ConnectionError::Changed);
        }
        Ok(index)
    }

    fn resolve(
        &self,
        preset: &str,
        address: Option<&str>,
        input: Option<String>,
        records: &impl Records,
    ) -> Result<(ConnectionProfile, SecretKey), ConnectionError> {
        self.current_index()?;
        let account = records::account(
            &self.scope,
            self.baseline.unwrap_or_else(ModelSelectionRef::fresh),
        );
        let target = records::profile(preset, address, &account)?;
        let key = match input {
            Some(raw) => SecretKey::new(raw),
            None => {
                let (_, bound) = self.prior.as_ref().ok_or(ConnectionError::MissingKey)?;
                if *bound != format!("bound-{}", target.slot) {
                    return Err(ConnectionError::MissingKey);
                }
                let saved = records::read(&account, records)?;
                if saved.bound != *bound {
                    return Err(ConnectionError::Changed);
                }
                saved.key
            }
        };
        BoundKey::validate(&key, &target)?;
        Ok((target, key))
    }

    pub fn prepare(
        self: &Arc<Self>,
        preset: &str,
        address: Option<&str>,
        input: Option<String>,
    ) -> Result<PendingChoice, ConnectionError> {
        let (target, key) = self.resolve(preset, address, input, &NativeRecords)?;
        let address = address.map(|_| target.base.to_string());
        let pending = target.prepare(&self.home, Some(key.expose().into()))?;
        Ok(PendingChoice {
            setup: self.clone(),
            preset: preset.into(),
            address,
            pending,
        })
    }

    fn publish(
        &self,
        choice: &ModelChoice,
        key: &SecretKey,
        records: &impl Records,
    ) -> Result<bool, ConnectionError> {
        let index = self.current_index()?;
        let next = ModelSelectionRef::fresh();
        let account = records::account(&self.scope, next);
        let target = records::profile(&choice.preset, choice.address.as_deref(), &account)?;
        records::validate(&target, choice, key)?;
        let bound = format!("bound-{}", target.slot);
        if let Err(error) = records::write(&account, &bound, choice, key, records) {
            records::retire(&account, Some(&bound), records);
            return Err(error);
        }
        match index.replace(self.baseline, next) {
            Ok(true) => {}
            Ok(false) => {
                records::retire(&account, Some(&bound), records);
                return Err(ConnectionError::Changed);
            }
            Err(_) => match index.read() {
                Ok(SavedModelRef::Present(actual)) if actual == next => {}
                Ok(SavedModelRef::Unsupported) => return Err(ConnectionError::Storage),
                Ok(_) => {
                    records::retire(&account, Some(&bound), records);
                    return Err(ConnectionError::Storage);
                }
                Err(_) => return Err(ConnectionError::Storage),
            },
        }
        Ok(self.baseline.is_none_or(|previous| {
            let known = self.prior.is_some();
            records::retire(
                &records::account(&self.scope, previous),
                self.prior.as_ref().map(|(_, slot)| slot.as_str()),
                records,
            ) && known
        }))
    }
}

pub struct PendingChoice {
    setup: Arc<ModelSetup>,
    preset: String,
    address: Option<String>,
    pending: PendingConnection,
}

impl PendingChoice {
    pub async fn verify(self) -> Result<Arc<DiscoveredChoice>, ConnectionError> {
        Ok(Arc::new(DiscoveredChoice {
            setup: self.setup,
            preset: self.preset,
            address: self.address,
            verified: self.pending.verify().await?,
        }))
    }
}

pub struct DiscoveredChoice {
    setup: Arc<ModelSetup>,
    preset: String,
    address: Option<String>,
    verified: VerifiedConnection,
}

impl DiscoveredChoice {
    pub fn catalog(&self) -> &ModelCatalog {
        self.verified.connection().catalog()
    }

    pub async fn check(
        self: &Arc<Self>,
        model: &str,
        retest: bool,
    ) -> Result<CheckedChoice, ConnectionError> {
        let report = self
            .verified
            .connection()
            .check_model(model, retest)
            .await?;
        let selected = ModelChoice {
            preset: self.preset.clone(),
            address: self.address.clone(),
            model: model.into(),
        };
        Ok(CheckedChoice {
            source: self.clone(),
            selected,
            report,
        })
    }
}

pub struct CheckedChoice {
    source: Arc<DiscoveredChoice>,
    selected: ModelChoice,
    report: SelfCheckReport,
}

impl CheckedChoice {
    pub fn report(&self) -> &SelfCheckReport {
        &self.report
    }

    /// The only public route to publication accepts an actual successful check, not a model ID.
    pub fn save(&self) -> Result<ConfiguredModel, ConnectionError> {
        self.save_with(&NativeRecords)
    }

    fn save_with(&self, records: &impl Records) -> Result<ConfiguredModel, ConnectionError> {
        let cleaned = self.source.setup.publish(
            &self.selected,
            self.source.verified.bound_key().secret(),
            records,
        )?;
        let checked = |kind| {
            self.report
                .items
                .iter()
                .find(|item| item.kind == kind)
                .map(|item| item.passed)
        };
        Ok(ConfiguredModel {
            source: self.source.clone(),
            choice: self.selected.clone(),
            checked_capabilities: DiagnosticCapabilities {
                tools: checked(SelfCheckKind::Tools),
                streaming: checked(SelfCheckKind::Streaming),
                long_context: checked(SelfCheckKind::LongContext),
                prompt_cache: checked(SelfCheckKind::PromptCache),
            },
            previous_retired: cleaned,
        })
    }
}

pub struct ConfiguredModel {
    source: Arc<DiscoveredChoice>,
    choice: ModelChoice,
    checked_capabilities: DiagnosticCapabilities,
    pub previous_retired: bool,
}

impl ConfiguredModel {
    /// Only a confirmed model whose tool probe passed may receive the desktop catalog.
    pub fn tools_available(&self) -> bool {
        self.checked_capabilities.tools == Some(true)
            && self.provider().capabilities(&self.choice.model).tools
    }

    /// Observed compatibility from the exact check that confirmed this model.
    pub fn diagnostic_capabilities(&self) -> DiagnosticCapabilities {
        self.checked_capabilities
    }

    pub fn selection(&self) -> &ModelChoice {
        &self.choice
    }
    pub fn provider(&self) -> &dyn Provider {
        self.source.verified.connection().provider()
    }

    /// Clone a provider handle for tasks that outlive this selection object.
    pub fn shared_provider(&self) -> Arc<dyn Provider> {
        self.source.verified.connection().shared_provider()
    }
}

#[cfg(test)]
mod tests;
