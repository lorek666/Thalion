//! Forward-only, versioned schema migrations.

use rusqlite::{Connection, TransactionBehavior, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::StoreError;

pub(crate) struct Migration {
    pub(crate) version: u32,
    pub(crate) sql: &'static str,
}

/// The current schema version. Migrations only move forward.
pub const LATEST_VERSION: u32 = 8;

pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: V1_SQL,
    },
    Migration {
        version: 2,
        sql: V2_SQL,
    },
    Migration {
        version: 3,
        sql: V3_SQL,
    },
    Migration {
        version: 4,
        sql: V4_SQL,
    },
    Migration {
        version: 5,
        sql: V5_SQL,
    },
    Migration {
        version: 6,
        sql: V6_SQL,
    },
    Migration {
        version: 7,
        sql: V7_SQL,
    },
    Migration {
        version: 8,
        sql: V8_SQL,
    },
];

pub(crate) fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    migrate_to(conn, LATEST_VERSION)
}

pub(crate) fn migrate_to(conn: &mut Connection, target: u32) -> Result<(), StoreError> {
    if target > LATEST_VERSION {
        return Err(StoreError::FutureSchema {
            found: target,
            supported: LATEST_VERSION,
        });
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
           version INTEGER PRIMARY KEY,
           applied_at TEXT NOT NULL
         );",
    )?;
    let current = check_current_version(conn, target)?;

    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version > current && migration.version <= target)
    {
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let already = check_current_version(&transaction, target)?;
        if already >= migration.version {
            transaction.commit()?;
            continue;
        }
        transaction.execute_batch(migration.sql)?;
        let applied_at = OffsetDateTime::now_utc().format(&Rfc3339)?;
        transaction.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            params![migration.version, applied_at],
        )?;
        transaction.commit()?;
    }
    Ok(())
}

pub(super) fn check_current_version(conn: &Connection, target: u32) -> Result<u32, StoreError> {
    let version: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;
    let current = u32::try_from(version).unwrap_or(u32::MAX);
    if current > LATEST_VERSION {
        return Err(StoreError::FutureSchema {
            found: current,
            supported: LATEST_VERSION,
        });
    }
    if target < current {
        return Err(StoreError::SchemaDowngrade {
            requested: target,
            current,
        });
    }
    Ok(current)
}

const V1_SQL: &str = r#"
CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, workspace TEXT NOT NULL,
  provider TEXT, model TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);

CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  seq INTEGER NOT NULL, role TEXT NOT NULL, content_json TEXT NOT NULL,
  context_window_id TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(session_id, seq));

CREATE TABLE events (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  seq INTEGER NOT NULL, type TEXT NOT NULL, payload_json TEXT NOT NULL, ts TEXT NOT NULL);

CREATE TABLE tool_calls (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT NOT NULL,
  tool TEXT NOT NULL, args_json TEXT NOT NULL, provider_state_json TEXT,
  decision TEXT NOT NULL, status TEXT NOT NULL,
  result_kind TEXT, artifact_path TEXT, started_at TEXT, finished_at TEXT, error TEXT);

CREATE TABLE checkpoints (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, path TEXT NOT NULL,
  op TEXT NOT NULL, backup_path TEXT, existed_before INTEGER NOT NULL, created_at TEXT NOT NULL,
  restored_at TEXT);

CREATE TABLE usage_records (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  provider TEXT NOT NULL, model TEXT NOT NULL, input INTEGER, cached_input INTEGER,
  cache_write_input INTEGER, output INTEGER, reasoning_output INTEGER, total INTEGER,
  estimated_input INTEGER, created_at TEXT NOT NULL);

CREATE TABLE jobs (id TEXT PRIMARY KEY, kind TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN
    ('queued','running','paused','succeeded','failed','cancelled')),
  progress REAL, payload_json TEXT, result_json TEXT, error TEXT, created_at TEXT NOT NULL);

CREATE TABLE memories (id TEXT PRIMARY KEY, scope TEXT NOT NULL, content TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('inbox','active','archived')),
  source TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
CREATE VIRTUAL TABLE memories_fts USING fts5(content, content='memories', content_rowid='rowid', tokenize='trigram');
"#;

const V2_SQL: &str = r#"
CREATE TABLE tasks (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  user_message_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN
    ('running','completed','limit_reached','cancelled','truncated','error')),
  outcome_detail TEXT, steps INTEGER NOT NULL DEFAULT 0,
  started_at TEXT NOT NULL, finished_at TEXT);
"#;

// Keep row IDs so the public session projection retains its existing order.
const V3_SQL: &str = r#"
CREATE TABLE tool_calls_v3 (id TEXT NOT NULL, session_id TEXT NOT NULL, task_id TEXT NOT NULL,
  tool TEXT NOT NULL, args_json TEXT NOT NULL, provider_state_json TEXT,
  decision TEXT NOT NULL, status TEXT NOT NULL,
  result_kind TEXT, artifact_path TEXT, started_at TEXT, finished_at TEXT, error TEXT,
  PRIMARY KEY (session_id, id));
INSERT INTO tool_calls_v3
  (rowid, id, session_id, task_id, tool, args_json, provider_state_json, decision, status,
   result_kind, artifact_path, started_at, finished_at, error)
SELECT rowid, id, session_id, task_id, tool, args_json, provider_state_json, decision, status,
       result_kind, artifact_path, started_at, finished_at, error
FROM tool_calls;

DROP TABLE tool_calls;
ALTER TABLE tool_calls_v3 RENAME TO tool_calls;
"#;

// Only measurements for the capability cache, not provider response or credentials.
const V4_SQL: &str = r#"
CREATE TABLE provider_self_checks (
  endpoint_key TEXT NOT NULL, model_key TEXT NOT NULL, checked_at TEXT NOT NULL,
  tools INTEGER NOT NULL CHECK (tools IN (0, 1)),
  streaming INTEGER NOT NULL CHECK (streaming IN (0, 1)),
  long_context INTEGER NOT NULL CHECK (long_context IN (0, 1)),
  prompt_cache INTEGER NOT NULL CHECK (prompt_cache IN (0, 1)),
  PRIMARY KEY (endpoint_key, model_key));
"#;

// D15/D16. Keep existing usage rows intact; no historical turn is guessed.
const V5_SQL: &str = r#"
ALTER TABLE usage_records ADD COLUMN turn INTEGER;
CREATE TABLE spans (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL, task_id TEXT,
  parent_id TEXT, name TEXT NOT NULL, start_ts TEXT NOT NULL, end_ts TEXT,
  status TEXT NOT NULL, error_kind TEXT, tokens INTEGER, cache_hit INTEGER,
  attributes_json TEXT);
"#;

const V6_SQL: &str = r#"
CREATE TABLE ui_language_preference (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  record_version INTEGER NOT NULL CHECK (record_version > 0),
  locale TEXT NOT NULL CHECK (record_version <> 1 OR locale IN ('en', 'zh-CN'))
) STRICT;
"#;

const V7_SQL: &str = r#"
CREATE TABLE desktop_model_selection (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  record_version INTEGER NOT NULL CHECK (record_version > 0),
  selection_ref BLOB NOT NULL CHECK (record_version <> 1 OR length(selection_ref) = 16)
) STRICT;
"#;

const V8_SQL: &str = r#"
CREATE TABLE scheduled_jobs (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  cron_expr TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('compact', 'memory_extract', 'mcp_refresh', 'checkpoint_gc', 'scheduled')),
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  has_side_effects INTEGER NOT NULL CHECK (has_side_effects IN (0, 1)),
  last_run_at TEXT,
  next_run_at TEXT,
  missed_count INTEGER NOT NULL DEFAULT 0 CHECK (missed_count >= 0),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
) STRICT;
"#;

#[cfg(test)]
mod tests;
