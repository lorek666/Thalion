use std::{collections::BTreeSet, path::Path, time::Duration};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

const FILE: &str = "mcp-public-directory-v1.db";
const MAX_DIRECTORIES: usize = 128;
const MAX_NAMES: usize = 256;
const MAX_RECORD_BYTES: usize = 16 * 1024;

/// Errors opening or updating a replaceable public directory cache.
#[derive(Debug, thiserror::Error)]
pub enum PublicMcpDirectoryError {
    #[error("invalid public MCP directory binding")]
    InvalidBinding,
    #[error("invalid public MCP directory snapshot")]
    InvalidSnapshot,
    #[error("public MCP directory storage is unavailable")]
    Storage(#[from] rusqlite::Error),
    #[error("could not encode a public MCP directory snapshot")]
    Encoding(#[from] serde_json::Error),
}

/// Replaceable local labels for services that do not use an account or credentials.
/// The owning host must validate the public service's authorization independently.
pub struct PublicMcpDirectoryCache {
    conn: Connection,
}

impl PublicMcpDirectoryCache {
    /// Open the bounded cache in an existing absolute application profile.
    pub fn open_at(home: &Path) -> Result<Self, PublicMcpDirectoryError> {
        if !home.is_absolute() {
            return Err(PublicMcpDirectoryError::InvalidBinding);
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
             CREATE TABLE IF NOT EXISTS public_mcp_directories (
                 id INTEGER PRIMARY KEY,
                 service TEXT UNIQUE NOT NULL,
                 version TEXT NOT NULL,
                 names TEXT NOT NULL
             ) STRICT;",
        )?;
        Ok(Self { conn })
    }

    /// Open a previously published cache for a cold read without creating one.
    pub fn open_read_only_at(home: &Path) -> Result<Self, PublicMcpDirectoryError> {
        if !home.is_absolute() {
            return Err(PublicMcpDirectoryError::InvalidBinding);
        }
        let conn = Connection::open_with_flags(
            home.join(FILE),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(250))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        Ok(Self { conn })
    }

    /// Read the same local service and exact version, revalidating current allowed names.
    /// A known empty directory is returned as `Some` with an empty vector.
    pub fn load(
        &self,
        service: &str,
        version: &str,
        allowed: &[String],
    ) -> Result<Option<Vec<String>>, PublicMcpDirectoryError> {
        let allowed = binding(service, version, allowed)?;
        let record: Option<String> = self
            .conn
            .query_row(
                "SELECT names FROM public_mcp_directories
                 WHERE service=?1 AND version=?2 AND length(CAST(names AS BLOB))<=?3",
                params![service, version, MAX_RECORD_BYTES as i64],
                |row| row.get(0),
            )
            .optional()?;
        Ok(record
            .and_then(|record| serde_json::from_str::<Vec<String>>(&record).ok())
            .filter(|names| valid_snapshot(names, &allowed)))
    }

    /// Publish a complete, strictly sorted projection of locally known names.
    pub fn save(
        &mut self,
        service: &str,
        version: &str,
        allowed: &[String],
        names: &[String],
    ) -> Result<(), PublicMcpDirectoryError> {
        let allowed = binding(service, version, allowed)?;
        if !valid_snapshot(names, &allowed) {
            return Err(PublicMcpDirectoryError::InvalidSnapshot);
        }
        let record = serde_json::to_string(names)?;
        if record.len() > MAX_RECORD_BYTES {
            return Err(PublicMcpDirectoryError::InvalidSnapshot);
        }
        let update = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        update.execute(
            "INSERT OR REPLACE INTO public_mcp_directories(service,version,names) VALUES (?1,?2,?3)",
            params![service, version, record],
        )?;
        update.execute(
            "DELETE FROM public_mcp_directories WHERE id IN (
                 SELECT id FROM public_mcp_directories ORDER BY id DESC LIMIT -1 OFFSET ?1
             )",
            [MAX_DIRECTORIES as i64],
        )?;
        update.commit()?;
        Ok(())
    }

    /// Invalidate the local public entry after stopping its refresh worker.
    pub fn remove(&self, service: &str) -> Result<(), PublicMcpDirectoryError> {
        if !identifier(service) {
            return Err(PublicMcpDirectoryError::InvalidBinding);
        }
        self.conn.execute(
            "DELETE FROM public_mcp_directories WHERE service=?1",
            [service],
        )?;
        Ok(())
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-+".contains(&byte))
}

fn binding<'a>(
    service: &str,
    version: &str,
    allowed: &'a [String],
) -> Result<BTreeSet<&'a str>, PublicMcpDirectoryError> {
    if !identifier(service) || !identifier(version) || allowed.len() > MAX_NAMES {
        return Err(PublicMcpDirectoryError::InvalidBinding);
    }
    let names: BTreeSet<_> = allowed
        .iter()
        .map(String::as_str)
        .filter(|name| identifier(name))
        .collect();
    if names.len() != allowed.len() {
        return Err(PublicMcpDirectoryError::InvalidBinding);
    }
    Ok(names)
}

fn valid_snapshot(names: &[String], allowed: &BTreeSet<&str>) -> bool {
    names.len() <= allowed.len()
        && names.windows(2).all(|pair| pair[0] < pair[1])
        && names.iter().all(|name| allowed.contains(name.as_str()))
}

#[cfg(test)]
mod tests;
