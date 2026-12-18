use rusqlite::{Connection, types::Value};
use tempfile::tempdir;

use super::{LATEST_VERSION, MIGRATIONS, migrate, migrate_to};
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
fn model_selection_adds_only_an_empty_opaque_reference_after_v6() {
    let mut connection = Connection::open_in_memory().unwrap();
    migrate_to(&mut connection, 6).unwrap();
    connection
        .execute(
            "INSERT INTO ui_language_preference VALUES (1, 1, 'zh-CN')",
            [],
        )
        .unwrap();
    assert!(!table_exists(&connection, "desktop_model_selection"));
    migrate(&mut connection).unwrap();
    assert!(table_exists(&connection, "desktop_model_selection"));
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_table_info('desktop_model_selection') ORDER BY cid")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(columns, ["id", "record_version", "selection_ref"]);
    let rows: u32 = connection
        .query_row("SELECT count(*) FROM desktop_model_selection", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 0);
    let language: String = connection
        .query_row("SELECT locale FROM ui_language_preference", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(language, "zh-CN");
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
    assert_eq!(version(&conn), 2);
}

fn seed_v2_tool_calls(conn: &mut Connection) {
    migrate_to(conn, 2).expect("open the v2 schema");
    conn.execute_batch(
        r#"
        INSERT INTO tool_calls
          (rowid, id, session_id, task_id, tool, args_json, provider_state_json,
           decision, status, result_kind, artifact_path, started_at, finished_at, error)
        VALUES
          (41, 'shared-call', 'session-a', 'task-a', 'read_file', '{"path":"first.txt"}',
           '{"thoughtSignature":"fixture"}', 'allow', 'finished', 'artifact', 'artifact-a',
           '2026-12-08T00:00:00Z', '2026-12-08T00:00:01Z', 'io_error'),
          (11, 'earlier-call', 'session-a', 'task-earlier', 'list_dir', '{}',
           NULL, 'deny', 'denied', NULL, NULL, NULL, NULL, NULL);
        "#,
    )
    .expect("seed legacy rows with gaps in their row IDs");
}

fn tool_call_rows(conn: &Connection) -> Vec<Vec<Value>> {
    let mut statement = conn
        .prepare("SELECT rowid, * FROM tool_calls ORDER BY rowid")
        .expect("prepare tool calls");
    let column_count = statement.column_count();
    statement
        .query_map([], |row| {
            (0..column_count).map(|column| row.get(column)).collect()
        })
        .expect("query tool calls")
        .map(|row| row.expect("read tool call"))
        .collect()
}

fn tool_call_schema(conn: &Connection) -> String {
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'tool_calls'",
        [],
        |row| row.get(0),
    )
    .expect("tool_calls schema")
}

#[test]
fn migrating_v2_preserves_tool_call_rows_and_scopes_new_ids_by_session() {
    let home = tempdir().expect("temporary directory");
    let mut conn = Connection::open(home.path().join(DATABASE_FILE)).expect("open");
    seed_v2_tool_calls(&mut conn);
    let original = tool_call_rows(&conn);

    migrate(&mut conn).expect("migrate the v2 database");
    assert_eq!(tool_call_rows(&conn), original);
    let insert =
        "INSERT INTO tool_calls (id, session_id, task_id, tool, args_json, decision, status)
                  VALUES ('shared-call', ?1, 'task-b', 'read_file', '{}', 'allow', 'finished')";
    conn.execute(insert, ["session-b"])
        .expect("a different session may reuse the original provider ID");
    assert!(matches!(
        conn.execute(insert, ["session-a"]),
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.code == rusqlite::ErrorCode::ConstraintViolation
    ));
}

#[test]
fn a_failed_v3_version_record_rolls_back_the_tool_call_migration() {
    let home = tempdir().expect("temporary directory");
    let mut conn = Connection::open(home.path().join(DATABASE_FILE)).expect("open");
    seed_v2_tool_calls(&mut conn);
    let original = tool_call_rows(&conn);
    let original_schema = tool_call_schema(&conn);
    conn.execute_batch(
        "CREATE TRIGGER stop_v3 BEFORE INSERT ON schema_migrations
         WHEN NEW.version = 3 BEGIN SELECT RAISE(ABORT, 'injected v3 version failure'); END;",
    )
    .expect("install the fixture-only migration fault");

    let error = migrate_to(&mut conn, 3).expect_err("migration fault");
    assert!(error.to_string().contains("injected v3 version failure"));
    assert_eq!(version(&conn), 2);
    assert_eq!(tool_call_schema(&conn), original_schema);
    assert_eq!(tool_call_rows(&conn), original);
    assert!(!table_exists(&conn, "tool_calls_v3"));

    conn.execute_batch("DROP TRIGGER stop_v3")
        .expect("clear the fixture-only migration fault");
    migrate_to(&mut conn, 3).expect("retry v3");
    assert_eq!(version(&conn), 3);
    assert_eq!(tool_call_rows(&conn), original);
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
    assert_eq!(versions, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(store.path().ends_with(DATABASE_FILE));
}

#[test]
fn schema_matches_the_contract() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let expected: &[(&str, &[&str])] = &[
        (
            "ui_language_preference",
            &["id", "record_version", "locale"],
        ),
        (
            "spans",
            &[
                "id",
                "session_id",
                "task_id",
                "parent_id",
                "name",
                "start_ts",
                "end_ts",
                "status",
                "error_kind",
                "tokens",
                "cache_hit",
                "attributes_json",
            ],
        ),
        (
            "provider_self_checks",
            &[
                "endpoint_key",
                "model_key",
                "checked_at",
                "tools",
                "streaming",
                "long_context",
                "prompt_cache",
            ],
        ),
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
                "turn",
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
            "scheduled_jobs",
            &[
                "id",
                "name",
                "cron_expr",
                "kind",
                "enabled",
                "has_side_effects",
                "last_run_at",
                "next_run_at",
                "missed_count",
                "created_at",
                "updated_at",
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

    let key: Vec<(String, bool)> = store
        .conn
        .prepare(
            r#"SELECT name, "notnull" FROM pragma_table_info('tool_calls')
                    WHERE pk > 0 ORDER BY pk"#,
        )
        .expect("prepare tool_calls primary key")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query tool_calls primary key")
        .map(|row| row.expect("read key column"))
        .collect();
    assert_eq!(
        key,
        vec![("session_id".to_owned(), true), ("id".to_owned(), true)]
    );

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

    let scheduled_sql: String = store
        .conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'scheduled_jobs'",
            [],
            |row| row.get(0),
        )
        .expect("scheduled jobs SQL");
    assert!(scheduled_sql.ends_with(") STRICT"));
    assert!(!scheduled_sql.contains("payload_json"));
    for constraint in [
        "'compact'",
        "'memory_extract'",
        "'mcp_refresh'",
        "'checkpoint_gc'",
        "'scheduled'",
        "enabled IN (0, 1)",
        "has_side_effects IN (0, 1)",
        "missed_count >= 0",
    ] {
        assert!(scheduled_sql.contains(constraint), "missing {constraint}");
    }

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

#[test]
fn v8_adds_the_independent_scheduled_jobs_table_and_preserves_existing_rows() {
    let mut connection = Connection::open_in_memory().expect("open fixture database");
    migrate_to(&mut connection, 7).expect("create v7 schema");
    connection
        .execute(
            "INSERT INTO sessions (id, workspace, created_at, updated_at)
             VALUES ('kept-session', 'fixture', '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z')",
            [],
        )
        .expect("seed existing session");
    connection
        .execute(
            "INSERT INTO jobs (id, kind, status, progress, payload_json, created_at)
             VALUES ('kept-job', 'compact', 'queued', 0, '{}', '2026-12-18T00:00:00Z')",
            [],
        )
        .expect("seed existing queued job");

    migrate_to(&mut connection, 8).expect("apply v8");

    assert_eq!(version(&connection), 8);
    assert_eq!(
        connection
            .query_row("SELECT id FROM sessions", [], |row| row.get::<_, String>(0))
            .expect("preserved session"),
        "kept-session"
    );
    assert_eq!(
        connection
            .query_row("SELECT id FROM jobs", [], |row| row.get::<_, String>(0))
            .expect("preserved job"),
        "kept-job"
    );
    assert!(table_exists(&connection, "scheduled_jobs"));
}

#[test]
fn a_failed_v8_version_record_rolls_back_the_scheduled_jobs_table() {
    let mut connection = Connection::open_in_memory().expect("open fixture database");
    migrate_to(&mut connection, 7).expect("create v7 schema");
    connection
        .execute_batch(
            "CREATE TRIGGER stop_v8 BEFORE INSERT ON schema_migrations
             WHEN NEW.version = 8 BEGIN SELECT RAISE(ABORT, 'injected v8 version failure'); END;",
        )
        .expect("install fixture-only migration fault");

    let error = migrate_to(&mut connection, 8).expect_err("injected version failure");
    assert!(error.to_string().contains("injected v8 version failure"));
    assert_eq!(version(&connection), 7);
    assert!(!table_exists(&connection, "scheduled_jobs"));

    connection
        .execute_batch("DROP TRIGGER stop_v8")
        .expect("remove fixture-only fault");
    migrate_to(&mut connection, 8).expect("retry v8");
    assert_eq!(version(&connection), 8);
    assert!(table_exists(&connection, "scheduled_jobs"));
}

#[test]
fn t13_forward_migration_keeps_existing_sessions() {
    let mut conn = Connection::open_in_memory().expect("open fixture database");
    migrate_to(&mut conn, 3).expect("create the previous schema");
    conn.execute(
        "INSERT INTO sessions (id, workspace, created_at, updated_at)
         VALUES ('old-session', 'fixture', '2026-12-08', '2026-12-08')",
        [],
    )
    .expect("insert an existing session");
    migrate_to(&mut conn, 4).expect("install the capability cache migration");
    let kept: String = conn
        .query_row("SELECT id FROM sessions", [], |row| row.get(0))
        .expect("read the previous session");
    assert_eq!(kept, "old-session");
    let entries: u32 = conn
        .query_row("SELECT count(*) FROM provider_self_checks", [], |row| {
            row.get(0)
        })
        .expect("new cache can be queried");
    assert_eq!(entries, 0);
}

#[test]
fn t13_cache_schema_rolls_back_if_version_four_cannot_be_recorded() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_to(&mut conn, 3).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER stop_v4 BEFORE INSERT ON schema_migrations
         WHEN NEW.version = 4 BEGIN SELECT RAISE(ABORT, 'injected v4 version failure'); END;",
    )
    .unwrap();
    let failed = migrate_to(&mut conn, 4).unwrap_err();
    assert!(failed.to_string().contains("injected v4 version failure"));
    assert_eq!(version(&conn), 3);
    assert!(!table_exists(&conn, "provider_self_checks"));
    conn.execute_batch("DROP TRIGGER stop_v4").unwrap();
    migrate_to(&mut conn, 4).unwrap();
    assert_eq!(version(&conn), 4);
    assert!(table_exists(&conn, "provider_self_checks"));
}

#[test]
fn t12_v5_preserves_v4_rows_and_adds_nullable_turn_and_spans() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_to(&mut conn, 4).unwrap();
    conn.execute_batch(
        "INSERT INTO usage_records (id,session_id,provider,model,input,created_at)
           VALUES ('old-usage','s','mock','fixture',0,'2026-12-08T00:00:00Z');
         INSERT INTO provider_self_checks
           VALUES ('fixture-endpoint','fixture-model','2026-12-08T00:00:00Z',1,0,1,0);",
    )
    .unwrap();
    migrate_to(&mut conn, 5).expect("T12 forward migration");
    let usage: (i64, Option<i64>) = conn
        .query_row(
            "SELECT input,turn FROM usage_records WHERE id='old-usage'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(usage, (0, None));
    let retained: i64 = conn
        .query_row("SELECT COUNT(*) FROM provider_self_checks", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(retained, 1);
    for name in [
        "spans",
        "jobs",
        "memories",
        "memories_fts",
        "checkpoints",
        "tool_calls",
    ] {
        assert!(table_exists(&conn, name), "{name}");
    }
}

#[test]
fn t12_v5_rolls_back_using_the_existing_forward_migration_transaction() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_to(&mut conn, 4).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER stop_v5 BEFORE INSERT ON schema_migrations
         WHEN NEW.version=5 BEGIN SELECT RAISE(ABORT,'injected v5 failure'); END;",
    )
    .unwrap();
    let err = migrate_to(&mut conn, 5).unwrap_err();
    assert!(err.to_string().contains("injected v5 failure"));
    assert_eq!(version(&conn), 4);
    assert!(!table_exists(&conn, "spans"));
    let turn_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('usage_records') WHERE name='turn')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!turn_exists);
    assert!(table_exists(&conn, "provider_self_checks"));
    conn.execute_batch("DROP TRIGGER stop_v5").unwrap();
    migrate_to(&mut conn, 5).unwrap();
    assert!(table_exists(&conn, "spans"));
}
