use rusqlite::Connection;
use tempfile::tempdir;

use super::{LATEST_VERSION, MIGRATIONS, migrate_to};
use crate::store::{DATABASE_FILE, Store, StoreError};

fn version(conn: &Connection) -> u32 {
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )
    .expect("schema version")
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get::<_, i64>(0),
    )
    .expect("table lookup")
        > 0
}

#[test]
fn every_migration_applies_from_empty_and_from_the_previous_version() {
    for (index, migration) in MIGRATIONS.iter().enumerate() {
        let previous = if index == 0 {
            0
        } else {
            MIGRATIONS[index - 1].version
        };
        let directory = tempdir().expect("temporary directory");

        let path = directory.path().join("previous.sqlite");
        let mut conn = Connection::open(&path).expect("open previous");
        migrate_to(&mut conn, previous).expect("migrate to previous");
        if previous >= 1 {
            conn.execute(
                "INSERT INTO sessions (id, workspace, created_at, updated_at)
                 VALUES ('preserved', '/workspace', '2026-12-08T00:00:00Z', '2026-12-08T00:00:00Z')",
                [],
            )
            .expect("seed session");
        }
        migrate_to(&mut conn, migration.version).expect("migrate to target");
        assert_eq!(version(&conn), migration.version);
        if previous >= 1 {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE id = 'preserved'",
                    [],
                    |row| row.get(0),
                )
                .expect("preserved session");
            assert_eq!(count, 1);
        }

        let fresh_path = directory
            .path()
            .join(format!("fresh-{}.sqlite", migration.version));
        let mut fresh = Connection::open(fresh_path).expect("open fresh");
        migrate_to(&mut fresh, migration.version).expect("migrate fresh");
        assert_eq!(version(&fresh), migration.version);
        assert_eq!(table_exists(&fresh, "tasks"), migration.version >= 2);
    }
}

#[test]
fn the_initial_migration_has_no_tasks_and_the_second_adds_it() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("stepwise.sqlite");
    let mut conn = Connection::open(path).expect("open");
    migrate_to(&mut conn, 1).expect("migrate v1");
    assert!(!table_exists(&conn, "tasks"));
    migrate_to(&mut conn, 2).expect("migrate v2");
    assert!(table_exists(&conn, "tasks"));
    assert_eq!(version(&conn), LATEST_VERSION);
}

#[test]
fn a_future_schema_is_refused() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join(DATABASE_FILE);
    let mut conn = Connection::open(&path).expect("open");
    migrate_to(&mut conn, LATEST_VERSION).expect("migrate latest");
    conn.execute(
        "INSERT INTO schema_migrations (version, applied_at) VALUES (99, '2026-12-08T00:00:00Z')",
        [],
    )
    .expect("future version");
    drop(conn);
    let result = Store::open_at(directory.path());
    assert!(matches!(
        result,
        Err(StoreError::FutureSchema {
            found: 99,
            supported: LATEST_VERSION
        })
    ));
}

#[test]
fn a_schema_downgrade_is_refused() {
    let directory = tempdir().expect("temporary directory");
    let mut conn = Connection::open(directory.path().join(DATABASE_FILE)).expect("open");
    migrate_to(&mut conn, LATEST_VERSION).expect("migrate latest");
    let result = migrate_to(&mut conn, LATEST_VERSION - 1);
    assert!(
        matches!(result, Err(StoreError::SchemaDowngrade { requested, current }) if requested == LATEST_VERSION - 1 && current == LATEST_VERSION)
    );
    assert_eq!(version(&conn), LATEST_VERSION);
    assert!(table_exists(&conn, "tasks"));
    migrate_to(&mut conn, LATEST_VERSION).expect("same version remains valid");
    assert!(matches!(
        migrate_to(&mut conn, 99),
        Err(StoreError::FutureSchema {
            found: 99,
            supported: LATEST_VERSION
        })
    ));
}

#[test]
fn schema_migrations_are_recorded_once_and_in_order() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let mut statement = store
        .conn
        .prepare("SELECT version, applied_at FROM schema_migrations ORDER BY version")
        .expect("prepare");
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?))
        })
        .expect("query");
    let mut versions = Vec::new();
    for row in rows {
        let (version, applied_at) = row.expect("row");
        assert!(!applied_at.is_empty());
        versions.push(version);
    }
    assert_eq!(versions, vec![1, 2]);
    assert!(store.path().ends_with(DATABASE_FILE));
}

#[test]
fn schema_matches_the_contract() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let expected: &[(&str, &[&str])] = &[
        (
            "sessions",
            &[
                "id",
                "title",
                "workspace",
                "provider",
                "model",
                "created_at",
                "updated_at",
            ],
        ),
        (
            "messages",
            &[
                "id",
                "session_id",
                "seq",
                "role",
                "content_json",
                "context_window_id",
                "created_at",
            ],
        ),
        (
            "events",
            &[
                "id",
                "session_id",
                "task_id",
                "seq",
                "type",
                "payload_json",
                "ts",
            ],
        ),
        (
            "tasks",
            &[
                "id",
                "session_id",
                "user_message_id",
                "status",
                "outcome_detail",
                "steps",
                "started_at",
                "finished_at",
            ],
        ),
        (
            "tool_calls",
            &[
                "id",
                "session_id",
                "task_id",
                "tool",
                "args_json",
                "provider_state_json",
                "decision",
                "status",
                "result_kind",
                "artifact_path",
                "started_at",
                "finished_at",
                "error",
            ],
        ),
        (
            "checkpoints",
            &[
                "id",
                "task_id",
                "path",
                "op",
                "backup_path",
                "existed_before",
                "created_at",
                "restored_at",
            ],
        ),
        (
            "usage_records",
            &[
                "id",
                "session_id",
                "task_id",
                "provider",
                "model",
                "input",
                "cached_input",
                "cache_write_input",
                "output",
                "reasoning_output",
                "total",
                "estimated_input",
                "created_at",
            ],
        ),
        (
            "jobs",
            &[
                "id",
                "kind",
                "status",
                "progress",
                "payload_json",
                "result_json",
                "error",
                "created_at",
            ],
        ),
        (
            "memories",
            &[
                "id",
                "scope",
                "content",
                "status",
                "source",
                "created_at",
                "updated_at",
            ],
        ),
    ];

    let mut statement = store
        .conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .expect("prepare tables");
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query tables");
    let mut tables = Vec::new();
    for row in rows {
        let name = row.expect("table");
        if !name.starts_with("memories_fts_") {
            tables.push(name);
        }
    }
    assert!(tables.contains(&"schema_migrations".to_owned()));
    assert!(tables.contains(&"memories_fts".to_owned()));

    for (table, columns) in expected {
        assert!(tables.iter().any(|name| name == table), "missing {table}");
        let mut statement = store
            .conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .expect("prepare columns");
        let rows = statement
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query columns");
        let actual = rows
            .map(|row| row.expect("column"))
            .collect::<Vec<String>>();
        assert_eq!(
            actual,
            columns
                .iter()
                .map(|column| column.to_string())
                .collect::<Vec<_>>(),
            "columns for {table}"
        );
    }

    let tasks_sql: String = store
        .conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tasks'",
            [],
            |row| row.get(0),
        )
        .expect("tasks SQL");
    for status in [
        "running",
        "completed",
        "limit_reached",
        "cancelled",
        "truncated",
        "error",
    ] {
        assert!(tasks_sql.contains(status), "tasks status {status}");
    }
    let jobs_sql: String = store
        .conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'jobs'",
            [],
            |row| row.get(0),
        )
        .expect("jobs SQL");
    for status in [
        "queued",
        "running",
        "paused",
        "succeeded",
        "failed",
        "cancelled",
    ] {
        assert!(jobs_sql.contains(status), "jobs status {status}");
    }
    let fts_sql: String = store
        .conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'memories_fts'",
            [],
            |row| row.get(0),
        )
        .expect("FTS SQL");
    assert!(fts_sql.contains("tokenize='trigram'"));

    let compile_options = store
        .conn
        .prepare("PRAGMA compile_options")
        .expect("prepare compile options")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("compile options")
        .map(|row| row.expect("compile option"))
        .collect::<Vec<String>>();
    assert!(
        compile_options.iter().any(|option| option == "ENABLE_FTS5"),
        "bundled SQLite must include FTS5: {compile_options:?}"
    );
}
