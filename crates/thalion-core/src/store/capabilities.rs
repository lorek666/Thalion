//! D18 storage. Persist a fixed projection of the four probes, never their wire data.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rusqlite::{OptionalExtension, params};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime, UtcOffset};

use crate::provider::{CapabilitySource, ModelCapabilities};
use crate::tool::{new_tool_id, sha256_hex};

use super::{FileLockGuard, ProfileConnection, StoreError};

const OVERRIDES_FILE: &str = "capability-overrides.json";
const OVERRIDES_MAX_BYTES: usize = 4 * 1024 * 1024;

/// The complete set of bounded fields a compatibility check may persist.
#[derive(Clone, Copy)]
pub struct SelfCheckRecord {
    pub checked_at: OffsetDateTime,
    pub tools: bool,
    pub streaming: bool,
    pub long_context: bool,
    pub prompt_cache: bool,
}

impl SelfCheckRecord {
    /// A future record or a record seven full days old is not a cache hit.
    pub fn is_fresh(self, now: OffsetDateTime) -> bool {
        now >= self.checked_at && now - self.checked_at < Duration::days(7)
    }
}

type Overrides = BTreeMap<String, BTreeMap<String, ModelCapabilities>>;

/// The capability records of a normalized endpoint under one Thalion home.
pub struct CapabilityPersistence {
    home: PathBuf,
    endpoint_key: String,
    db: Mutex<ProfileConnection>,
}

/// Exclusive ownership of one capability probe, released explicitly on drop.
pub struct CapabilityCheckLock {
    _guard: FileLockGuard,
}

impl std::fmt::Debug for CapabilityCheckLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CapabilityCheckLock { .. }")
    }
}

impl CapabilityCheckLock {
    #[cfg(all(test, unix))]
    fn try_clone(&self) -> io::Result<fs::File> {
        self._guard.try_clone()
    }
}

impl CapabilityPersistence {
    /// Open persistence for a normalized endpoint. Hash both key parts so even
    /// an endpoint path or a model ID containing a credential stays out of disk.
    pub fn open(home: &Path, endpoint: &str) -> Result<Self, StoreError> {
        // Capability-only callers are not task owners and must not acquire the
        // lifetime lock or recover interrupted tasks.
        Ok(Self {
            db: Mutex::new(ProfileConnection::open(home)?),
            home: home.to_path_buf(),
            endpoint_key: sha256_hex(endpoint.as_bytes()),
        })
    }

    /// Stable key used for this endpoint's exact, case-sensitive model IDs.
    pub fn model_key(model: &str) -> String {
        sha256_hex(model.as_bytes())
    }

    /// Read the current measurement. An invalid local timestamp is a cache miss.
    pub fn read_check(&self, model: &str) -> Result<Option<SelfCheckRecord>, StoreError> {
        let store = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        let record = store
            .query_row(
                "SELECT checked_at, tools, streaming, long_context, prompt_cache
             FROM provider_self_checks WHERE endpoint_key=?1 AND model_key=?2",
                params![self.endpoint_key, Self::model_key(model)],
                |row| {
                    let checked_at = row
                        .get::<_, String>(0)
                        .ok()
                        .and_then(|at| OffsetDateTime::parse(&at, &Rfc3339).ok());
                    let bit = |column| match row.get::<_, i64>(column).ok() {
                        Some(0) => Some(false),
                        Some(1) => Some(true),
                        _ => None,
                    };
                    let (
                        Some(checked_at),
                        Some(tools),
                        Some(streaming),
                        Some(long_context),
                        Some(prompt_cache),
                    ) = (
                        checked_at,
                        bit(1_usize),
                        bit(2_usize),
                        bit(3_usize),
                        bit(4_usize),
                    )
                    else {
                        return Ok(None);
                    };
                    Ok(Some(SelfCheckRecord {
                        checked_at,
                        tools,
                        streaming,
                        long_context,
                        prompt_cache,
                    }))
                },
            )
            .optional()?;
        Ok(record.flatten())
    }

    /// Replace one full measurement without adding duplicate rows.
    pub fn write_check(&self, model: &str, record: SelfCheckRecord) -> Result<(), StoreError> {
        let store = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        store.execute(
            "INSERT INTO provider_self_checks
              (endpoint_key,model_key,checked_at,tools,streaming,long_context,prompt_cache)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT (endpoint_key,model_key) DO UPDATE SET
              checked_at=excluded.checked_at, tools=excluded.tools, streaming=excluded.streaming,
              long_context=excluded.long_context, prompt_cache=excluded.prompt_cache",
            params![
                self.endpoint_key,
                Self::model_key(model),
                record
                    .checked_at
                    .to_offset(UtcOffset::UTC)
                    .format(&Rfc3339)?,
                record.tools,
                record.streaming,
                record.long_context,
                record.prompt_cache,
            ],
        )?;
        Ok(())
    }

    /// Serialize probes for this key, including across two CLI processes.
    /// Dropping the handle releases the lock; no database lock spans a probe.
    pub async fn lock_check(&self, model: &str) -> Result<CapabilityCheckLock, StoreError> {
        let directory = self
            .home
            .join("capability-check-locks")
            .join(&self.endpoint_key);
        let model_key = Self::model_key(model);
        Ok(tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&directory)?;
            let mut guard = FileLockGuard::new(super::open_lock_file(&directory.join(model_key))?);
            guard.lock()?;
            Ok::<_, io::Error>(CapabilityCheckLock { _guard: guard })
        })
        .await
        .map_err(|_| StoreError::WorkerStopped)??)
    }

    fn override_writer(&self) -> Result<FileLockGuard, StoreError> {
        let mut guard = FileLockGuard::new(super::open_lock_file(
            &self.home.join("capability-overrides.lock"),
        )?);
        guard.lock()?;
        Ok(guard)
    }

    /// Load this endpoint's human-readable override entries.
    pub fn load_overrides(&self) -> Result<BTreeMap<String, ModelCapabilities>, StoreError> {
        Ok(self
            .read_overrides()?
            .remove(&self.endpoint_key)
            .unwrap_or_default())
    }

    /// Update or clear one override, committing the file before reporting success.
    pub fn write_override(
        &self,
        model: &str,
        capabilities: Option<ModelCapabilities>,
    ) -> Result<bool, StoreError> {
        let _guard = self.override_writer()?;
        let mut overrides = self.read_overrides()?;
        let records = overrides.entry(self.endpoint_key.clone()).or_default();
        let model_key = Self::model_key(model);
        if let Some(mut value) = capabilities {
            validate_override(&mut value)?;
            records.insert(model_key, value);
        } else if records.remove(&model_key).is_none() {
            return Ok(false);
        }
        if records.is_empty() {
            overrides.remove(&self.endpoint_key);
        }
        self.save_overrides(&overrides)?;
        Ok(true)
    }

    fn read_overrides(&self) -> Result<Overrides, StoreError> {
        let path = self.home.join(OVERRIDES_FILE);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Err(StoreError::InvalidCapabilityOverrides),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Overrides::new()),
            Err(error) => return Err(error.into()),
        };
        // The configuration should remain a small local file.
        if metadata.len() > OVERRIDES_MAX_BYTES as u64 {
            return Err(StoreError::InvalidCapabilityOverrides);
        }
        let mut overrides: Overrides = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| StoreError::InvalidCapabilityOverrides)?;
        for (endpoint, records) in &mut overrides {
            validate_key(endpoint)?;
            for (model, value) in records {
                validate_key(model)?;
                validate_override(value)?;
            }
        }
        Ok(overrides)
    }

    fn save_overrides(&self, overrides: &Overrides) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(overrides)?;
        if bytes.len() >= OVERRIDES_MAX_BYTES {
            return Err(StoreError::InvalidCapabilityOverrides);
        }
        let path = self
            .home
            .join(format!(".capability-overrides-{}.tmp", new_tool_id()));
        let mut stage = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let result = (|| {
            stage.write_all(&bytes)?;
            stage.write_all(b"\n")?;
            stage.sync_all()?;
            drop(stage);
            fs::rename(&path, self.home.join(OVERRIDES_FILE))
        })();
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result.map_err(StoreError::from)
    }
}

fn validate_key(key: &str) -> Result<(), StoreError> {
    if key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(StoreError::InvalidCapabilityOverrides)
    }
}

fn validate_override(value: &mut ModelCapabilities) -> Result<(), StoreError> {
    if value.context_window == 0 || value.max_output == 0 {
        return Err(StoreError::InvalidCapabilityOverrides);
    }
    value.source = CapabilitySource::UserOverride;
    Ok(())
}

#[cfg(test)]
mod tests;
