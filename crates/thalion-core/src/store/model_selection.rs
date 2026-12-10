use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use ulid::Ulid;

use super::{StoreError, lock_database_open, open_and_migrate};

/// Opaque identifier of one native selection; never derived from the user's key or address.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelSelectionRef([u8; 16]);

impl ModelSelectionRef {
    pub fn fresh() -> Self {
        Self(Ulid::generate().to_bytes())
    }

    pub fn label(self) -> String {
        Ulid::from_bytes(self.0).to_string()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SavedModelRef {
    Missing,
    Present(ModelSelectionRef),
    Unsupported,
}

/// A settings-only connection. The native credential store owns all connection details.
pub struct ModelSelectionIndex(Connection);

impl ModelSelectionIndex {
    pub fn open_at(home: &Path) -> Result<Self, StoreError> {
        if !home.is_absolute() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "absolute application home required",
            )
            .into());
        }
        let _opening = lock_database_open(home)?;
        let (database, _) = open_and_migrate(home)?;
        Ok(Self(database))
    }

    pub fn read(&self) -> Result<SavedModelRef, StoreError> {
        Ok(self
            .0
            .query_row(
                "SELECT record_version, selection_ref FROM desktop_model_selection WHERE id = 1",
                [],
                |row| {
                    Ok(match (row.get_ref(0)?, row.get_ref(1)?) {
                        (ValueRef::Integer(1), ValueRef::Blob(bytes)) => bytes
                            .try_into()
                            .map(|identity| SavedModelRef::Present(ModelSelectionRef(identity)))
                            .unwrap_or(SavedModelRef::Unsupported),
                        _ => SavedModelRef::Unsupported,
                    })
                },
            )
            .optional()?
            .unwrap_or(SavedModelRef::Missing))
    }

    /// Publish only after writing and verifying the new native record. Never replace a newer choice.
    pub fn replace(
        &self,
        expected: Option<ModelSelectionRef>,
        next: ModelSelectionRef,
    ) -> Result<bool, StoreError> {
        let count = match expected {
            Some(old) => self.0.execute(
                "UPDATE desktop_model_selection SET selection_ref = ?1
                 WHERE id = 1 AND record_version = 1 AND selection_ref = ?2",
                params![next.0.as_slice(), old.0.as_slice()],
            )?,
            None => self.0.execute(
                "INSERT INTO desktop_model_selection (id, record_version, selection_ref)
                 VALUES (1, 1, ?1) ON CONFLICT(id) DO NOTHING",
                [next.0.as_slice()],
            )?,
        };
        Ok(count == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_setups_do_not_replace_a_choice_they_have_not_seen() {
        let home = tempfile::tempdir().unwrap();
        let observer = ModelSelectionIndex::open_at(home.path()).unwrap();
        let start = Arc::new(Barrier::new(2));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let store = ModelSelectionIndex::open_at(home.path()).unwrap();
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    let next = ModelSelectionRef::fresh();
                    assert_eq!(store.read().unwrap(), SavedModelRef::Missing);
                    start.wait();
                    (next, store.replace(None, next).unwrap())
                })
            })
            .collect();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        let winners: Vec<_> = results.iter().filter(|(_, won)| *won).collect();
        assert_eq!(winners.len(), 1);
        let first = winners[0].0;
        assert_eq!(observer.read().unwrap(), SavedModelRef::Present(first));
        let next = ModelSelectionRef::fresh();
        assert_ne!(first.label(), next.label());
        assert!(observer.replace(Some(first), next).unwrap());
        assert!(
            !observer
                .replace(Some(first), ModelSelectionRef::fresh())
                .unwrap()
        );
        drop(observer);
        assert_eq!(
            ModelSelectionIndex::open_at(home.path())
                .unwrap()
                .read()
                .unwrap(),
            SavedModelRef::Present(next)
        );
    }

    #[test]
    fn an_unknown_record_is_preserved_and_never_interpreted_as_a_reference() {
        let home = tempfile::tempdir().unwrap();
        let store = ModelSelectionIndex::open_at(home.path()).unwrap();
        let first = ModelSelectionRef::fresh();
        assert!(store.replace(None, first).unwrap());
        store
            .0
            .execute(
                "UPDATE desktop_model_selection SET record_version = 2 WHERE id = 1",
                [],
            )
            .unwrap();
        assert_eq!(store.read().unwrap(), SavedModelRef::Unsupported);
        assert!(
            !store
                .replace(Some(first), ModelSelectionRef::fresh())
                .unwrap()
        );
        assert!(!store.replace(None, ModelSelectionRef::fresh()).unwrap());
        let original: Vec<u8> = store
            .0
            .query_row(
                "SELECT selection_ref FROM desktop_model_selection WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(original, first.0);
        assert!(ModelSelectionIndex::open_at(Path::new(".")).is_err());
    }
}
