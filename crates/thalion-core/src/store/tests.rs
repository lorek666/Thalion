use std::ffi::OsString;
use std::path::PathBuf;

use tempfile::tempdir;

use super::test_support::{SESSION, TASK, session_record, task_record, user_message};
use super::{AsyncStore, DATABASE_FILE, Store, StoreError, TaskStatus, resolve_home};

#[test]
fn database_lives_under_the_requested_home() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    assert_eq!(store.path(), directory.path().join(DATABASE_FILE));
    assert!(store.path().exists());
}

#[test]
fn an_explicit_thalion_home_wins() {
    assert_eq!(
        resolve_home(Some(OsString::from("/tmp/thalion-home"))),
        PathBuf::from("/tmp/thalion-home")
    );
}

#[test]
fn wal_and_foreign_keys_are_enabled() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let mode: String = store
        .conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal mode");
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    let foreign_keys: i64 = store
        .conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .expect("foreign keys");
    assert_eq!(foreign_keys, 1);
}

#[test]
fn session_round_trips_and_updates() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let mut session = session_record(SESSION, "/workspace");
    store.upsert_session(&session).expect("session insert");
    assert_eq!(
        store.session(SESSION).expect("session read"),
        Some(session.clone())
    );
    assert_eq!(
        store.list_sessions().expect("session list"),
        vec![session.clone()]
    );

    session.title = Some("Renamed".to_owned());
    session.updated_at = "2026-12-08T00:01:00Z".to_owned();
    store.upsert_session(&session).expect("session update");
    assert_eq!(store.session(SESSION).expect("session read"), Some(session));
}

#[test]
fn task_round_trips_and_finishes() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    store
        .upsert_session(&session_record(SESSION, "/workspace"))
        .expect("session insert");
    let task = task_record(SESSION);
    store.insert_task(&task).expect("task insert");
    assert_eq!(store.task(TASK).expect("task read"), Some(task));

    store
        .finish_task(TASK, TaskStatus::Completed, None, 7, "2026-12-08T00:02:00Z")
        .expect("task finish");
    let finished = store.task(TASK).expect("task read").expect("task exists");
    assert_eq!(finished.status, TaskStatus::Completed);
    assert_eq!(finished.steps, 7);
    assert_eq!(
        finished.finished_at.as_deref(),
        Some("2026-12-08T00:02:00Z")
    );
}

#[test]
fn a_running_task_is_marked_interrupted_after_reopen() {
    let directory = tempdir().expect("temporary directory");
    {
        let store = Store::open_at(directory.path()).expect("store opens");
        store
            .upsert_session(&session_record(SESSION, "/workspace"))
            .expect("session insert");
        store
            .insert_task(&task_record(SESSION))
            .expect("task insert");
    }
    let store = Store::open_at(directory.path()).expect("store reopens");
    let task = store.task(TASK).expect("task read").expect("task exists");
    assert_eq!(task.status, TaskStatus::Error);
    assert_eq!(task.outcome_detail.as_deref(), Some("interrupted_by_crash"));
    assert!(task.finished_at.is_some());
}

#[test]
fn opening_another_connection_preserves_live_tasks_until_all_stores_close() {
    let directory = tempdir().expect("temporary directory");
    let first = Store::open_at(directory.path()).expect("first store");
    first
        .upsert_session(&session_record(SESSION, "/workspace"))
        .expect("session");
    let task = task_record(SESSION);
    first.insert_task(&task).expect("running task");
    let second = Store::open_at(directory.path()).expect("second store");
    assert_eq!(second.task(TASK).expect("read"), Some(task.clone()));
    drop(first);
    let third = Store::open_at(directory.path()).expect("third store");
    assert_eq!(third.task(TASK).expect("read"), Some(task));
    drop(second);
    drop(third);
    let restarted = Store::open_at(directory.path()).expect("restart");
    let recovered = restarted.task(TASK).expect("read").expect("task");
    assert_eq!(recovered.status, TaskStatus::Error);
    assert_eq!(
        recovered.outcome_detail.as_deref(),
        Some("interrupted_by_crash")
    );
}

#[test]
fn invalid_task_and_job_statuses_are_rejected_by_check() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    store
        .upsert_session(&session_record(SESSION, "/workspace"))
        .expect("session insert");
    let bad_task = store.conn.execute(
        "INSERT INTO tasks (id, session_id, user_message_id, status, started_at)
         VALUES ('bad', ?1, 'msg', 'bogus', '2026-12-08T00:00:00Z')",
        [SESSION],
    );
    assert!(bad_task.is_err());
    let bad_job = store.conn.execute(
        "INSERT INTO jobs (id, kind, status, created_at)
         VALUES ('bad', 'test', 'bogus', '2026-12-08T00:00:00Z')",
        [],
    );
    assert!(bad_job.is_err());
}

#[test]
fn a_task_needs_its_session() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let result = store.insert_task(&task_record("missing-session"));
    assert!(matches!(result, Err(StoreError::Sqlite(_))));
}

#[tokio::test]
async fn async_store_appends_and_reads_on_the_blocking_pool() {
    let directory = tempdir().expect("temporary directory");
    {
        let store = Store::open_at(directory.path()).expect("store opens");
        store
            .upsert_session(&session_record(SESSION, "/workspace"))
            .expect("session insert");
    }
    let store = AsyncStore::open_at(directory.path().to_path_buf())
        .await
        .expect("async store opens");
    let mut handles = Vec::new();
    for index in 0..4 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            for offset in 0..10 {
                store
                    .append_event(user_message(index * 10 + offset, "concurrent message"))
                    .await
                    .expect("event append")
                    .expect("stored");
            }
        }));
    }
    for handle in handles {
        handle.await.expect("task");
    }
    let events = store.events(SESSION.to_owned()).await.expect("events");
    assert_eq!(events.len(), 40);
    assert_eq!(
        store
            .events_jsonl(SESSION.to_owned())
            .await
            .expect("jsonl")
            .lines()
            .count(),
        40
    );
}
