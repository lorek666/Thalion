use super::{ConnectionError, ConnectionProfile};
use crate::openai::{CredentialError, KeySource, SecretKey};

pub(super) const SERVICE: &str = "com.thalion.desktop.model.v1";

pub(super) trait Vault {
    fn read(&self, slot: &str) -> Result<SecretKey, CredentialError>;
    fn write(&self, slot: &str, key: &SecretKey) -> Result<(), CredentialError>;
}

pub(super) struct NativeVault;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl Vault for NativeVault {
    fn read(&self, slot: &str) -> Result<SecretKey, CredentialError> {
        let entry = keyring::Entry::new(SERVICE, slot).map_err(|_| CredentialError::Unavailable)?;
        entry
            .get_password()
            .map(SecretKey::new)
            .map_err(|error| match error {
                keyring::Error::NoEntry => CredentialError::MissingKey,
                _ => CredentialError::Unavailable,
            })
    }

    fn write(&self, slot: &str, key: &SecretKey) -> Result<(), CredentialError> {
        keyring::Entry::new(SERVICE, slot)
            .and_then(|entry| entry.set_password(key.expose()))
            .map_err(|_| CredentialError::Unavailable)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl Vault for NativeVault {
    fn read(&self, _: &str) -> Result<SecretKey, CredentialError> {
        Err(CredentialError::UnsupportedPlatform)
    }
    fn write(&self, _: &str, _: &SecretKey) -> Result<(), CredentialError> {
        Err(CredentialError::UnsupportedPlatform)
    }
}

pub(super) struct BoundKey {
    slot: String,
    key: SecretKey,
    supplied: bool,
}

impl BoundKey {
    pub(super) fn secret(&self) -> &SecretKey {
        &self.key
    }

    pub(super) fn validate(
        key: &SecretKey,
        profile: &ConnectionProfile,
    ) -> Result<(), ConnectionError> {
        let raw = key.expose();
        if raw.is_empty()
            || raw.len() > 1024
            || !raw.bytes().all(|byte| byte.is_ascii_graphic())
            || profile.base.as_str().contains(raw)
        {
            return Err(ConnectionError::InvalidKey);
        }
        Ok(())
    }

    pub(super) fn resolve(
        profile: &ConnectionProfile,
        input: Option<String>,
        vault: &impl Vault,
    ) -> Result<Self, ConnectionError> {
        let supplied = input.is_some();
        let key = match input {
            Some(raw) => SecretKey::new(raw),
            None => vault.read(&profile.slot).map_err(|failure| match failure {
                CredentialError::MissingKey => ConnectionError::MissingKey,
                _ => ConnectionError::Keyring,
            })?,
        };
        Self::validate(&key, profile)?;
        Ok(Self {
            slot: profile.slot.clone(),
            key,
            supplied,
        })
    }

    pub(super) fn save_if_new(&self, vault: &impl Vault) -> Result<(), ConnectionError> {
        if self.supplied {
            vault
                .write(&self.slot, &self.key)
                .map_err(|_| ConnectionError::Keyring)?;
        }
        Ok(())
    }
}

impl KeySource for BoundKey {
    fn load(&self, service: &str, account: &str) -> Result<SecretKey, CredentialError> {
        if service != SERVICE || account != self.slot {
            return Err(CredentialError::MissingKey);
        }
        Ok(self.key.clone())
    }
}
