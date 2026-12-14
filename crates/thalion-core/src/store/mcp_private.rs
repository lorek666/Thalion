use std::{collections::BTreeSet, fmt::Write as _, path::Path, time::Duration};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const FILE: &str = "mcp-private-directory-v1.db";
const MAX_DIRECTORIES: usize = 512;
const MAX_NAMES: usize = 512;
const MAX_RECORD_BYTES: usize = 16 * 1024;

/// Derive the stable, non-reversible account partition stored in the private cache.
pub fn mcp_account_partition(account: &str) -> Result<String, PrivateMcpDirectoryError> {
    if account.is_empty() || account.len() > 1024 || account.chars().any(char::is_control) {
        return Err(PrivateMcpDirectoryError::InvalidBinding);
    }
    let mut digest = Sha256::new();
    digest.update(b"thalion/mcp/private-directory/v1\0");
    digest.update(account.as_bytes());
    let mut partition = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(&mut partition, "{byte:02x}")
            .map_err(|_| PrivateMcpDirectoryError::InvalidBinding)?;
    }
    Ok(partition)
}

/// Errors opening or updating the account-private MCP directory cache.
#[derive(Debug, thiserror::Error)]
pub enum PrivateMcpDirectoryError {
    #[error("invalid private MCP directory binding")]
    InvalidBinding,
    #[error("invalid private MCP directory snapshot")]
    InvalidSnapshot,
    #[error("private MCP directory storage is unavailable")]
    Storage(#[from] rusqlite::Error),
    #[error("could not encode a private MCP directory snapshot")]
    Encoding(#[from] serde_json::Error),
}

/// A replaceable, account-partitioned cache containing only projected tool labels.
///
/// This database is intentionally separate from the public MCP directory cache and
/// from the session store. The partition key is supplied by the host and must not
/// contain a raw account identifier or credential.
pub struct McpPrivateDirectoryCache {
    conn: Connection,
}

impl McpPrivateDirectoryCache {
    /// Open the bounded cache below an existing absolute application profile.
    pub fn open_at(home: &Path) -> Result<Self, PrivateMcpDirectoryError> {
        if !home.is_absolute() {
            return Err(PrivateMcpDirectoryError::InvalidBinding);
        }
        let conn = Connection::open_with_flags(
            home.join(FILE),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.execute_batch(
            "PRAGMA trusted_schema = OFF;
             PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS private_mcp_directories (
                 id INTEGER PRIMARY KEY,
                 service TEXT NOT NULL,
                 partition TEXT NOT NULL,
                 version TEXT NOT NULL,
                 names TEXT NOT NULL,
                 UNIQUE(service, partition, version)
             ) STRICT;
             CREATE INDEX IF NOT EXISTS private_mcp_directories_partition
                 ON private_mcp_directories(partition);",
        )?;
        Ok(Self { conn })
    }

    /// Open an existing cache for a bounded cold read without creating it.
    pub fn open_read_only_at(home: &Path) -> Result<Self, PrivateMcpDirectoryError> {
        if !home.is_absolute() {
            return Err(PrivateMcpDirectoryError::InvalidBinding);
        }
        let conn = Connection::open_with_flags(
            home.join(FILE),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(250))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        Ok(Self { conn })
    }

    /// Read one account partition and revalidate it against the host's current labels.
    pub fn load(
        &self,
        service: &str,
        partition: &str,
        version: &str,
        allowed: &[String],
    ) -> Result<Option<Vec<String>>, PrivateMcpDirectoryError> {
        let allowed = binding(service, partition, version, allowed)?;
        let record: Option<String> = self
            .conn
            .query_row(
                "SELECT names FROM private_mcp_directories
                 WHERE service=?1 AND partition=?2 AND version=?3
                   AND length(CAST(names AS BLOB))<=?4",
                params![service, partition, version, MAX_RECORD_BYTES as i64],
                |row| row.get(0),
            )
            .optional()?;
        Ok(record
            .and_then(|record| serde_json::from_str::<Vec<String>>(&record).ok())
            .filter(|names| valid_snapshot(names, &allowed)))
    }

    /// Publish a complete, strictly sorted projection for one account partition.
    pub fn save(
        &mut self,
        service: &str,
        partition: &str,
        version: &str,
        allowed: &[String],
        names: &[String],
    ) -> Result<(), PrivateMcpDirectoryError> {
        let allowed = binding(service, partition, version, allowed)?;
        if !valid_snapshot(names, &allowed) {
            return Err(PrivateMcpDirectoryError::InvalidSnapshot);
        }
        let record = serde_json::to_string(names)?;
        if record.len() > MAX_RECORD_BYTES {
            return Err(PrivateMcpDirectoryError::InvalidSnapshot);
        }
        let update = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        update.execute(
            "INSERT OR REPLACE INTO private_mcp_directories(service,partition,version,names)
             VALUES (?1,?2,?3,?4)",
            params![service, partition, version, record],
        )?;
        update.execute(
            "DELETE FROM private_mcp_directories WHERE id IN (
                 SELECT id FROM private_mcp_directories ORDER BY id DESC LIMIT -1 OFFSET ?1
             )",
            [MAX_DIRECTORIES as i64],
        )?;
        update.commit()?;
        Ok(())
    }

    /// Remove all versions of one service in one account partition.
    pub fn clear_partition(
        &self,
        service: &str,
        partition: &str,
    ) -> Result<(), PrivateMcpDirectoryError> {
        if !service_identifier(service) || !partition_identifier(partition) {
            return Err(PrivateMcpDirectoryError::InvalidBinding);
        }
        self.conn.execute(
            "DELETE FROM private_mcp_directories WHERE service=?1 AND partition=?2",
            params![service, partition],
        )?;
        Ok(())
    }

    /// Remove every account partition belonging to one service.
    pub fn clear_service(&self, service: &str) -> Result<(), PrivateMcpDirectoryError> {
        if !service_identifier(service) {
            return Err(PrivateMcpDirectoryError::InvalidBinding);
        }
        self.conn.execute(
            "DELETE FROM private_mcp_directories WHERE service=?1",
            [service],
        )?;
        Ok(())
    }

    /// Remove one account partition across all services.
    pub fn clear_account(&self, partition: &str) -> Result<(), PrivateMcpDirectoryError> {
        if !partition_identifier(partition) {
            return Err(PrivateMcpDirectoryError::InvalidBinding);
        }
        self.conn.execute(
            "DELETE FROM private_mcp_directories WHERE partition=?1",
            [partition],
        )?;
        Ok(())
    }
}

fn service_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value.trim() == value
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-+".contains(&byte))
}

fn partition_identifier(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn binding<'a>(
    service: &str,
    partition: &str,
    version: &str,
    names: &'a [String],
) -> Result<BTreeSet<&'a str>, PrivateMcpDirectoryError> {
    if !service_identifier(service)
        || !partition_identifier(partition)
        || !service_identifier(version)
        || names.len() > MAX_NAMES
    {
        return Err(PrivateMcpDirectoryError::InvalidBinding);
    }
    let allowed: BTreeSet<_> = names
        .iter()
        .map(String::as_str)
        .filter(|name| label_identifier(name))
        .collect();
    if allowed.len() != names.len() {
        return Err(PrivateMcpDirectoryError::InvalidBinding);
    }
    Ok(allowed)
}

fn label_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-+".contains(&byte))
}

fn valid_snapshot(names: &[String], allowed: &BTreeSet<&str>) -> bool {
    names.len() <= allowed.len()
        && names.windows(2).all(|pair| pair[0] < pair[1])
        && names.iter().all(|name| allowed.contains(name.as_str()))
}

#[cfg(test)]
mod tests;
