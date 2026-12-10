use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use keyring::credential::{Credential, CredentialApi, CredentialBuilderApi};

type Slots = Arc<Mutex<HashMap<String, Vec<u8>>>>;

#[derive(Default)]
pub(super) struct ProbeVault(Slots);

struct Entry(Slots, String);

impl CredentialBuilderApi for ProbeVault {
    fn build(
        &self,
        target: Option<&str>,
        service: &str,
        user: &str,
    ) -> keyring::Result<Box<Credential>> {
        if target.is_some() || service != "com.thalion.desktop.selection.v1" {
            return Err(keyring::Error::NoEntry);
        }
        Ok(Box::new(Entry(self.0.clone(), user.to_owned())))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl CredentialApi for Entry {
    fn set_secret(&self, value: &[u8]) -> keyring::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(self.1.clone(), value.to_vec());
        Ok(())
    }

    fn get_secret(&self) -> keyring::Result<Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&self.1)
            .cloned()
            .ok_or(keyring::Error::NoEntry)
    }

    fn delete_credential(&self) -> keyring::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.1)
            .map(|_| ())
            .ok_or(keyring::Error::NoEntry)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
