use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{Error, ErrorKind};
use std::path::Path;

use rusqlite::{Connection, OpenFlags, Row, params};
use serde::{Deserialize, Serialize, Serializer};

use super::{
    DATABASE_FILE, DATABASE_OPEN_LOCK, FileLockGuard, Store, StoreError, migrate,
    trace::cache_accounting, usage::unsigned_field,
};
use crate::provider::cache_ratio_counts;

const GROUPS_PER_PAGE: usize = 20;

/// A local dashboard groups model calls along one dimension at a time.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageAxis {
    Session,
    Task,
    Model,
}

/// A typed continuation key. Tasks belong to sessions and models to providers.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "by", rename_all = "snake_case", deny_unknown_fields)]
pub enum UsageGroupKey {
    Session {
        session: String,
    },
    Task {
        session: String,
        task: Option<String>,
    },
    Model {
        provider: String,
        model: String,
    },
}

impl UsageAxis {
    fn columns(self) -> (&'static str, &'static str) {
        match self {
            Self::Session => ("u.session_id", "NULL"),
            Self::Task => ("u.session_id", "u.task_id"),
            Self::Model => ("u.provider", "u.model"),
        }
    }

    fn cursor(
        self,
        key: Option<&UsageGroupKey>,
    ) -> Result<(Option<&str>, Option<&str>), StoreError> {
        match (self, key) {
            (_, None) => Ok((None, None)),
            (Self::Session, Some(UsageGroupKey::Session { session })) => Ok((Some(session), None)),
            (Self::Task, Some(UsageGroupKey::Task { session, task })) => {
                Ok((Some(session), task.as_deref()))
            }
            (Self::Model, Some(UsageGroupKey::Model { provider, model })) => {
                Ok((Some(provider), Some(model)))
            }
            _ => Err(StoreError::InvalidUsageCursor),
        }
    }

    fn key(self, row: &Row<'_>) -> rusqlite::Result<UsageGroupKey> {
        let first = row.get(0)?;
        Ok(match self {
            Self::Session => UsageGroupKey::Session { session: first },
            Self::Task => UsageGroupKey::Task {
                session: first,
                task: row.get(1)?,
            },
            Self::Model => UsageGroupKey::Model {
                provider: first,
                model: row.get(1)?,
            },
        })
    }
}

/// An exact sum over just the calls that supplied this field.
#[derive(Debug, Default, Serialize)]
pub struct MeasuredTokens {
    #[serde(serialize_with = "decimal")]
    pub tokens: u128,
    pub reports: u64,
}

fn decimal<S: Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

impl MeasuredTokens {
    fn add(&mut self, value: u64) {
        self.tokens += u128::from(value);
        self.reports += 1;
    }
}

/// Token-weighted cache share and the number of compatible nonempty observations.
#[derive(Debug, Serialize)]
pub struct CacheShare {
    pub fraction: f64,
    pub reports: u64,
}

/// Provider-reported counters, the separate local estimate and their coverage.
#[derive(Debug, Serialize)]
pub struct UsageGroup {
    pub key: UsageGroupKey,
    pub calls: u64,
    pub actual: BTreeMap<&'static str, MeasuredTokens>,
    pub estimated_input: Option<MeasuredTokens>,
    pub cache_hit: Option<CacheShare>,
}

/// A bounded page of complete groups. A missing cursor means there are no more groups.
#[derive(Debug, Default, Serialize)]
pub struct UsagePage {
    pub groups: Vec<UsageGroup>,
    pub next: Option<UsageGroupKey>,
}

struct Bucket {
    group: UsageGroup,
    cache_read: u128,
    cache_total: u128,
    cache_reports: u64,
}

impl Bucket {
    fn new(key: UsageGroupKey) -> Self {
        Self {
            group: UsageGroup {
                key,
                calls: 0,
                actual: BTreeMap::new(),
                estimated_input: None,
                cache_hit: None,
            },
            cache_read: 0,
            cache_total: 0,
            cache_reports: 0,
        }
    }

    fn include(&mut self, row: &Row<'_>) -> rusqlite::Result<()> {
        let input = unsigned_field(row, 2)?;
        let read = unsigned_field(row, 3)?;
        let write = unsigned_field(row, 4)?;
        for (field, value) in [
            ("input", input),
            ("cached_input", read),
            ("cache_write_input", write),
            ("output", unsigned_field(row, 5)?),
            ("reasoning_output", unsigned_field(row, 6)?),
            ("total", unsigned_field(row, 7)?),
        ] {
            if let Some(value) = value {
                self.group.actual.entry(field).or_default().add(value);
            }
        }
        if let Some(estimate) = unsigned_field(row, 8)? {
            self.group
                .estimated_input
                .get_or_insert_with(Default::default)
                .add(estimate);
        }
        let attributes: Option<String> = row.get(9)?;
        if let Some((read, total)) = attributes
            .and_then(cache_accounting)
            .and_then(|basis| cache_ratio_counts(basis, input, read, write))
        {
            self.cache_read += read;
            self.cache_total += total;
            self.cache_reports += 1;
        }
        self.group.calls += 1;
        Ok(())
    }

    fn finish(mut self) -> UsageGroup {
        if self.cache_reports != 0 {
            self.group.cache_hit = Some(CacheShare {
                fraction: self.cache_read as f64 / self.cache_total as f64,
                reports: self.cache_reports,
            });
        }
        self.group
    }
}

impl Store {
    /// Sum the persisted numeric projections, without querying messages or event payloads.
    pub fn usage_page(
        &self,
        axis: UsageAxis,
        after: Option<&UsageGroupKey>,
    ) -> Result<UsagePage, StoreError> {
        page(&self.conn, axis, after, true)
    }
}

fn page(
    conn: &Connection,
    axis: UsageAxis,
    after: Option<&UsageGroupKey>,
    with_spans: bool,
) -> Result<UsagePage, StoreError> {
    let (cursor, subcursor) = axis.cursor(after)?;
    let (first, second) = axis.columns();
    let (attributes, join) = if with_spans {
        (
            "s.attributes_json",
            "LEFT JOIN spans s ON u.id=s.id AND u.session_id=s.session_id AND u.task_id=s.task_id AND s.name='model_call'",
        )
    } else {
        ("NULL", "")
    };
    let mut query = conn.prepare(&format!(
        "SELECT {first},{second},u.input,u.cached_input,u.cache_write_input,u.output,
                    u.reasoning_output,u.total,u.estimated_input,{attributes}
             FROM usage_records u {join}
             WHERE ?1 IS NULL OR {first}>?1 OR ({first}=?1 AND {second} IS NOT NULL
                  AND (?2 IS NULL OR {second}>?2))
             ORDER BY 1,2"
    ))?;
    let mut rows = query.query(params![cursor, subcursor])?;
    let mut buckets: Vec<Bucket> = Vec::new();
    let mut next = None;
    while let Some(row) = rows.next()? {
        let key = axis.key(row)?;
        if buckets.last().is_none_or(|bucket| bucket.group.key != key) {
            if buckets.len() == GROUPS_PER_PAGE {
                next = buckets.last().map(|bucket| bucket.group.key.clone());
                break;
            }
            buckets.push(Bucket::new(key));
        }
        if let Some(bucket) = buckets.last_mut() {
            bucket.include(row)?;
        }
    }
    Ok(UsagePage {
        groups: buckets.into_iter().map(Bucket::finish).collect(),
        next,
    })
}

/// Read an existing profile without creating a database, migrating it or recovering tasks.
/// This synchronous entry point belongs on a blocking thread.
pub fn read_usage_page(
    home: &Path,
    axis: UsageAxis,
    after: Option<&UsageGroupKey>,
) -> Result<UsagePage, StoreError> {
    axis.cursor(after)?;
    if !home.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "absolute application home required",
        )
        .into());
    }
    let home = match dunce::canonicalize(home) {
        Ok(home) => home,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(UsagePage::default()),
        Err(error) => return Err(error.into()),
    };
    let file = home.join(DATABASE_FILE);
    let gate_path = home.join(DATABASE_OPEN_LOCK);
    let guard = reader_gate(&gate_path)?;
    let Some(before) = regular_file(&file)? else {
        return Ok(UsagePage::default());
    };
    let state = sidecars(&home)?;
    let mode = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn = match state {
        (false, false) => {
            Connection::open_with_flags(immutable_uri(&file)?, mode | OpenFlags::SQLITE_OPEN_URI)?
        }
        (true, true) if guard.is_some() => Connection::open_with_flags(&file, mode)?,
        _ => return Err(StoreError::UsageSnapshotUnavailable),
    };
    let result = (|| {
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        let transaction = conn.transaction()?;
        let version = migrate::check_current_version(&transaction, migrate::LATEST_VERSION)?;
        let result = page(&transaction, axis, after, version >= 5)?;
        transaction.commit()?;
        Ok(result)
    })();
    drop(conn);
    if state != sidecars(&home)? {
        return Err(StoreError::UsageSnapshotUnavailable);
    }
    if state == (false, false) {
        let after = regular_file(&file)?.ok_or(StoreError::UsageSnapshotUnavailable)?;
        if before.len() != after.len()
            || before.modified()? != after.modified()?
            || (guard.is_none() && regular_file(&gate_path)?.is_some())
        {
            return Err(StoreError::UsageSnapshotUnavailable);
        }
    }
    result
}

fn regular_file(path: &Path) -> Result<Option<Metadata>, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => Ok(Some(info)),
        Ok(_) => Err(Error::new(ErrorKind::InvalidInput, "regular profile file required").into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn reader_gate(path: &Path) -> Result<Option<FileLockGuard>, StoreError> {
    if regular_file(path)?.is_none() {
        return Ok(None);
    }
    let mut gate = FileLockGuard::new(File::open(path)?);
    match gate.try_lock_shared() {
        Ok(()) => Ok(Some(gate)),
        Err(fs::TryLockError::WouldBlock) => Err(StoreError::UsageSnapshotUnavailable),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn sidecars(home: &Path) -> Result<(bool, bool), StoreError> {
    if regular_file(&home.join("thalion.db-journal"))?.is_some() {
        return Err(StoreError::UsageSnapshotUnavailable);
    }
    Ok((
        regular_file(&home.join("thalion.db-wal"))?.is_some(),
        regular_file(&home.join("thalion.db-shm"))?.is_some(),
    ))
}

fn immutable_uri(path: &Path) -> Result<String, StoreError> {
    let path = path
        .to_str()
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "profile path is not UTF-8"))?;
    let mut uri = String::from("file:");
    let hex = b"0123456789ABCDEF";
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from(hex[usize::from(byte >> 4)]));
            uri.push(char::from(hex[usize::from(byte & 15)]));
        }
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}

#[cfg(test)]
mod tests;
