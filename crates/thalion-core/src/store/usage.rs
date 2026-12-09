//! The one-to-one relational projection of durable usage events.

use rusqlite::{Row, Transaction, params};
use time::format_description::well_known::Rfc3339;

use crate::event::UsageRecorded;
use crate::provider::Usage;

use super::{Store, StoreError};

/// Scope a local usage query. Missing filters leave that dimension unrestricted.
#[derive(Clone, Copy, Default)]
pub struct UsageFilter<'a> {
    pub session_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub model: Option<&'a str>,
}

/// The persisted provider measurements and a distinct local input estimate.
pub struct UsageRecord {
    pub id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub turn: Option<u32>,
    pub provider: String,
    pub model: String,
    pub actual: Usage,
    pub estimated_input: Option<u64>,
    pub created_at: String,
}

pub(super) fn insert_usage(
    transaction: &Transaction<'_>,
    record: &UsageRecorded,
) -> Result<(), StoreError> {
    let meta = &record.meta;
    transaction.execute(
        "INSERT INTO usage_records
        (id,session_id,task_id,turn,provider,model,input,cached_input,cache_write_input,
         output,reasoning_output,total,estimated_input,created_at)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            meta.id.to_string(),
            meta.session_id,
            meta.task_id,
            record.step,
            record.provider,
            record.model,
            sqlite_count(record.usage.input)?,
            sqlite_count(record.usage.cached_input)?,
            sqlite_count(record.usage.cache_write_input)?,
            sqlite_count(record.usage.output)?,
            sqlite_count(record.usage.reasoning_output)?,
            sqlite_count(record.usage.total)?,
            sqlite_count(record.estimated_input)?,
            meta.ts.format(&Rfc3339)?,
        ],
    )?;
    Ok(())
}

impl Store {
    /// Read the local usage projection without opening event payloads.
    pub fn usage_records(&self, filter: UsageFilter<'_>) -> Result<Vec<UsageRecord>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT id,session_id,task_id,turn,provider,model,input,cached_input,cache_write_input,
                    output,reasoning_output,total,estimated_input,created_at
             FROM usage_records
             WHERE (?1 IS NULL OR session_id=?1) AND (?2 IS NULL OR task_id=?2)
                AND (?3 IS NULL OR model=?3)
             ORDER BY created_at, id",
        )?;
        let rows = statement.query_map(
            params![filter.session_id, filter.task_id, filter.model],
            |row| {
                Ok(UsageRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    task_id: row.get(2)?,
                    turn: row.get(3)?,
                    provider: row.get(4)?,
                    model: row.get(5)?,
                    actual: Usage {
                        input: unsigned_field(row, 6)?,
                        cached_input: unsigned_field(row, 7)?,
                        cache_write_input: unsigned_field(row, 8)?,
                        output: unsigned_field(row, 9)?,
                        reasoning_output: unsigned_field(row, 10)?,
                        total: unsigned_field(row, 11)?,
                    },
                    estimated_input: unsigned_field(row, 12)?,
                    created_at: row.get(13)?,
                })
            },
        )?;
        rows.collect::<Result<_, _>>().map_err(StoreError::from)
    }

    /// D17 token-weighted hit rate for the known, nonempty observations.
    /// Missing or incompatible observations do not contribute a made-up denominator.
    pub fn cache_hit_rate(&self, filter: UsageFilter<'_>) -> Result<Option<f64>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT u.input,u.cached_input,u.cache_write_input,s.attributes_json
             FROM usage_records u
             JOIN spans s ON u.id=s.id AND u.session_id=s.session_id AND u.task_id=s.task_id
             WHERE (?1 IS NULL OR u.session_id=?1) AND (?2 IS NULL OR u.task_id=?2)
                AND (?3 IS NULL OR u.model=?3) AND s.name='model_call'",
        )?;
        let mut rows = statement.query(params![filter.session_id, filter.task_id, filter.model])?;
        let (mut read_tokens, mut total) = (0_u128, 0_u128);
        while let Some(row) = rows.next()? {
            let attributes: Option<String> = row.get(3)?;
            let Some(basis) = attributes.and_then(super::trace::cache_accounting) else {
                continue;
            };
            if let Some((read, denom)) = cache_ratio_counts(
                basis,
                unsigned_field(row, 0)?,
                unsigned_field(row, 1)?,
                unsigned_field(row, 2)?,
            ) {
                read_tokens += read;
                total += denom;
            }
        }
        Ok((total > 0).then(|| read_tokens as f64 / total as f64))
    }
}

fn cache_ratio_counts(
    basis: crate::provider::CacheInputAccounting,
    input: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
) -> Option<(u128, u128)> {
    use crate::provider::CacheInputAccounting::{Inclusive, Uncached, Unknown};
    let input = u128::from(input?);
    let read = u128::from(read?);
    let denom = match basis {
        Uncached => input + read + u128::from(write?),
        Inclusive if read + u128::from(write.unwrap_or_default()) <= input => input,
        Inclusive | Unknown => return None,
    };
    (denom > 0).then_some((read, denom))
}

pub(super) fn unsigned_field(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<u64>> {
    row.get::<_, Option<i64>>(column)?
        .map(|value| {
            u64::try_from(value)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
        })
        .transpose()
}

pub(super) fn sqlite_count(count: Option<u64>) -> Result<Option<i64>, StoreError> {
    count
        .map(|value| i64::try_from(value).map_err(|_| StoreError::UsageCountOutOfRange))
        .transpose()
}
