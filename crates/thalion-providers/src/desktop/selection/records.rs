use super::{
    BoundKey, ConnectionError, ConnectionProfile, ModelChoice, ModelSelectionRef, SecretKey,
};

pub(super) trait Records {
    fn get(&self, slot: &str) -> Result<Vec<u8>, ConnectionError>;
    fn put(&self, slot: &str, value: &[u8]) -> Result<(), ConnectionError>;
    fn remove(&self, slot: &str) -> Result<(), ConnectionError>;
}

pub(super) struct NativeRecords;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl NativeRecords {
    fn entry(slot: &str) -> Result<keyring::Entry, ConnectionError> {
        keyring::Entry::new("com.thalion.desktop.selection.v1", slot)
            .map_err(|_| ConnectionError::Keyring)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl Records for NativeRecords {
    fn get(&self, slot: &str) -> Result<Vec<u8>, ConnectionError> {
        Self::entry(slot)?
            .get_secret()
            .map_err(|error| match error {
                keyring::Error::NoEntry => ConnectionError::MissingKey,
                _ => ConnectionError::Keyring,
            })
    }

    fn put(&self, slot: &str, value: &[u8]) -> Result<(), ConnectionError> {
        Self::entry(slot)?
            .set_secret(value)
            .map_err(|_| ConnectionError::Keyring)
    }

    fn remove(&self, slot: &str) -> Result<(), ConnectionError> {
        match Self::entry(slot)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(ConnectionError::Keyring),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl Records for NativeRecords {
    fn get(&self, _: &str) -> Result<Vec<u8>, ConnectionError> {
        Err(ConnectionError::Keyring)
    }
    fn put(&self, _: &str, _: &[u8]) -> Result<(), ConnectionError> {
        Err(ConnectionError::Keyring)
    }
    fn remove(&self, _: &str) -> Result<(), ConnectionError> {
        Err(ConnectionError::Keyring)
    }
}

pub(super) fn account(scope: &str, identity: ModelSelectionRef) -> String {
    format!("{scope}-{}", identity.label())
}

pub(super) fn profile(
    preset: &str,
    address: Option<&str>,
    account: &str,
) -> Result<ConnectionProfile, ConnectionError> {
    ConnectionProfile::new(preset, address, account)
        .map_err(|_| ConnectionError::Request(thalion_core::provider::ProviderErrorKind::BadUrl))
}

fn fields(record: &[u8]) -> Result<(&str, &str), ConnectionError> {
    if record.len() > 2560 {
        return Err(ConnectionError::UnsupportedSelection);
    }
    let text = std::str::from_utf8(record).map_err(|_| ConnectionError::UnsupportedSelection)?;
    text.strip_prefix("1\0")
        .and_then(|text| text.split_once('\0'))
        .filter(|(_, value)| !value.contains('\0'))
        .ok_or(ConnectionError::UnsupportedSelection)
}

pub(super) struct StoredChoice {
    pub choice: ModelChoice,
    pub bound: String,
    pub key: SecretKey,
}

pub(super) fn read(account: &str, records: &impl Records) -> Result<StoredChoice, ConnectionError> {
    let locator = records.get(&format!("target-{account}"))?;
    let (preset, address) = fields(&locator)?;
    let address = (!address.is_empty()).then_some(address);
    let target =
        profile(preset, address, account).map_err(|_| ConnectionError::UnsupportedSelection)?;
    let bound = format!("bound-{}", target.slot);
    let credential = records.get(&bound)?;
    let (model, secret) = fields(&credential)?;
    let key = SecretKey::new(secret);
    let choice = ModelChoice {
        preset: preset.into(),
        address: address.map(str::to_owned),
        model: model.into(),
    };
    validate(&target, &choice, &key).map_err(|_| ConnectionError::UnsupportedSelection)?;
    Ok(StoredChoice { choice, bound, key })
}

pub(super) fn validate(
    target: &ConnectionProfile,
    choice: &ModelChoice,
    key: &SecretKey,
) -> Result<(), ConnectionError> {
    BoundKey::validate(key, target)?;
    let model = &choice.model;
    if model.is_empty()
        || model.len() > 512
        || model.trim() != model
        || model.chars().any(char::is_control)
        || model.contains(key.expose())
        || choice
            .address
            .as_deref()
            .is_some_and(|address| address.contains(key.expose()))
    {
        return Err(ConnectionError::Model);
    }
    if matches!(target.definition.protocol, super::super::Protocol::Gemini) {
        crate::gemini::validate_model_id(model).map_err(|_| ConnectionError::Model)?;
    }
    Ok(())
}

pub(super) fn write(
    account: &str,
    bound: &str,
    choice: &ModelChoice,
    key: &SecretKey,
    records: &impl Records,
) -> Result<(), ConnectionError> {
    records.put(
        bound,
        format!("1\0{}\0{}", choice.model, key.expose()).as_bytes(),
    )?;
    records.put(
        &format!("target-{account}"),
        format!(
            "1\0{}\0{}",
            choice.preset,
            choice.address.as_deref().unwrap_or("")
        )
        .as_bytes(),
    )?;
    let saved = read(account, records)?;
    if saved.choice != *choice || saved.key.expose() != key.expose() {
        return Err(ConnectionError::Keyring);
    }
    Ok(())
}

pub(super) fn retire(account: &str, bound: Option<&str>, records: &impl Records) -> bool {
    let removed = bound.is_none_or(|slot| records.remove(slot).is_ok());
    removed && records.remove(&format!("target-{account}")).is_ok()
}
