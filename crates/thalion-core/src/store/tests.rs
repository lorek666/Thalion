use std::ffi::OsString;
use std::path::PathBuf;

use tempfile::tempdir;

use super::test_support::{SESSION, TASK, session_record, task_record, user_message};
use super::{AsyncStore, DATABASE_FILE, Store, StoreError, TaskStatus, resolve_home};

#[cfg(unix)]
#[test]
fn store_active_lock_unlocks_while_a_cloned_handle_survives() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let inherited = store.active_lock.try_clone().expect("clone active lock");
    drop(store);

    let contender = super::open_lock_file(&directory.path().join("thalion.db.active.lock"))
        .expect("open active lock");
    assert!(
        contender.try_lock().is_ok(),
        "the shared active lock survived after Store drop"
    );
    drop(contender);
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn profile_close_gate_unlocks_while_a_cloned_handle_survives() {
    let directory = tempdir().expect("temporary directory");
    let profile = super::ProfileConnection::open(directory.path()).expect("profile opens");
    let inherited = profile
        .gate
        .as_ref()
        .expect("profile has close gate")
        .try_clone()
        .expect("clone close gate");
    drop(profile);

    let contender = super::open_lock_file(&directory.path().join("thalion.db.open.lock"))
        .expect("open close gate");
    assert!(
        contender.try_lock().is_ok(),
        "the close gate remained locked after the SQLite connection closed"
    );
    drop(contender);
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn store_history_lock_unlocks_while_a_cloned_handle_survives() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open_at(directory.path()).expect("store opens");
    let permit = store.history_writer().expect("history writer lock");
    let inherited = permit.try_clone().expect("clone history lock");
    let path = store.history_lock_path.clone();
    drop(permit);

    let contender = super::open_lock_file(&path).expect("open history lock");
    assert!(
        contender.try_lock().is_ok(),
        "the Store history lock survived after its writer permit dropped"
    );
    drop(contender);
    drop(inherited);
}

#[test]
fn failed_open_releases_opening_and_active_locks() {
    let directory = tempdir().expect("temporary directory");
    std::fs::create_dir(directory.path().join(DATABASE_FILE)).expect("block database open");
    assert!(Store::open_at(directory.path()).is_err());

    for name in ["thalion.db.open.lock", "thalion.db.active.lock"] {
        let contender = super::open_lock_file(&directory.path().join(name)).expect("open lock");
        assert!(
            contender.try_lock().is_ok(),
            "{name} remained locked after failed open"
        );
    }
}

#[cfg(unix)]
#[test]
fn non_first_open_failure_does_not_release_the_live_store_lock() {
    let directory = tempdir().expect("temporary directory");
    let first = Store::open_at(directory.path()).expect("first store opens");
    std::fs::remove_file(directory.path().join(DATABASE_FILE)).expect("remove database path");
    std::fs::create_dir(directory.path().join(DATABASE_FILE)).expect("block second database open");

    assert!(Store::open_at(directory.path()).is_err());
    let contender = super::open_lock_file(&directory.path().join("thalion.db.active.lock"))
        .expect("open active lock");
    assert!(
        contender.try_lock().is_err(),
        "a non-first failed open released the first Store's lifetime lock"
    );
    drop(first);
}

#[cfg(unix)]
#[test]
fn failed_store_open_releases_cloned_locks_before_and_after_recovery() {
    use super::lock::test_support::{assert_unlocked, capture};
    for recovery_failure in [false, true] {
        for name in [super::DATABASE_OPEN_LOCK, "thalion.db.active.lock"] {
            let directory = tempdir().unwrap();
            if recovery_failure {
                let seed = Store::open_at(directory.path()).unwrap();
                seed.upsert_session(&session_record(SESSION, "fixture"))
                    .unwrap();
                seed.insert_task(&task_record(SESSION)).unwrap();
                seed.conn
                    .execute_batch(
                        "CREATE TRIGGER deny_recovery BEFORE UPDATE ON tasks
                     BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
                    )
                    .unwrap();
                drop(seed);
            } else {
                std::fs::create_dir(directory.path().join(DATABASE_FILE)).unwrap();
            }
            let path = directory.path().join(name);
            drop(super::open_lock_file(&path).unwrap());
            let (_observer, inherited) = capture(&path).unwrap();
            assert!(Store::open_at(directory.path()).is_err());
            assert!(!inherited.borrow().is_empty());
            assert_unlocked(&path).unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn profile_gate_spans_sqlite_close_and_unlocks_only_afterward() {
    use super::lock::test_support::{LockEvent, assert_unlocked, observe};
    use std::{cell::RefCell, rc::Rc};
    let directory = tempdir().unwrap();
    let profile = super::ProfileConnection::open(directory.path()).unwrap();
    let path = directory.path().join(super::DATABASE_OPEN_LOCK);
    let wal = directory.path().join("thalion.db-wal");
    assert!(wal.exists());
    let states = Rc::new(RefCell::new(Vec::new()));
    let recorded = states.clone();
    let gate_path = path.clone();
    let _observer = observe(&path, move |event, _| {
        let contender = super::open_lock_file(&gate_path).unwrap();
        let blocked = matches!(contender.try_lock(), Err(std::fs::TryLockError::WouldBlock));
        recorded
            .borrow_mut()
            .push((event == LockEvent::Acquired, wal.exists(), blocked));
    })
    .unwrap();
    drop(profile);
    assert_eq!(
        *states.borrow(),
        vec![(true, true, true), (false, false, true)]
    );
    assert_unlocked(&path).unwrap();
}

#[cfg(unix)]
#[test]
fn event_write_success_and_transaction_error_release_cloned_history_locks() {
    use super::lock::test_support::{assert_unlocked, capture};
    let directory = tempdir().unwrap();
    let mut store = Store::open_at(directory.path()).unwrap();
    store
        .upsert_session(&session_record(SESSION, "fixture"))
        .unwrap();
    let path = store.history_lock_path.clone();
    drop(super::open_lock_file(&path).unwrap());
    let (_observer, inherited) = capture(&path).unwrap();
    assert!(
        store
            .append_event(user_message(1, "fixture"))
            .unwrap()
            .is_some()
    );
    assert_eq!(inherited.borrow().len(), 1);
    assert_unlocked(&path).unwrap();
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER deny_event BEFORE INSERT ON events
         BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        )
        .unwrap();
    assert!(store.append_event(user_message(2, "fixture")).is_err());
    assert_eq!(inherited.borrow().len(), 2);
    assert_unlocked(&path).unwrap();
}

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
