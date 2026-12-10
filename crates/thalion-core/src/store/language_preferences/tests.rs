use std::sync::Barrier;
use std::thread;

use rusqlite::Connection;
use tempfile::tempdir;

use crate::store::test_support::{SESSION, TASK, WORKSPACE, session_record, task_record};
use crate::store::{
    DATABASE_FILE, LanguagePreferences, SavedLanguage, Store, StoreError, TaskStatus, UiLanguage,
};

#[test]
fn the_wire_format_does_not_accept_or_reveal_arbitrary_text() {
    use serde_json::{from_value, json, to_value};

    assert!(from_value::<UiLanguage>(json!("unsupported")).is_err());
    assert_eq!(
        from_value::<UiLanguage>(json!("zh-CN")).unwrap(),
        UiLanguage::Chinese
    );
    assert_eq!(
        to_value(SavedLanguage::Present(UiLanguage::English)).unwrap(),
        json!({"kind":"present","locale":"en"})
    );
    assert_eq!(
        to_value(SavedLanguage::Unsupported).unwrap(),
        json!({"kind":"unsupported"})
    );
    assert_eq!(
        to_value(SavedLanguage::Missing).unwrap(),
        json!({"kind":"missing"})
    );
}

#[test]
fn saved_language_survives_reopen_and_stale_writes_leave_it_unchanged() {
    let directory = tempdir().unwrap();
    let first = LanguagePreferences::open_at(directory.path()).unwrap();
    assert_eq!(first.read().unwrap(), SavedLanguage::Missing);
    assert!(
        !first
            .compare_and_swap(Some(UiLanguage::English), UiLanguage::Chinese)
            .unwrap()
    );
    assert!(first.compare_and_swap(None, UiLanguage::Chinese).unwrap());
    drop(first);

    let next = LanguagePreferences::open_at(directory.path()).unwrap();
    assert_eq!(
        next.read().unwrap(),
        SavedLanguage::Present(UiLanguage::Chinese)
    );
    assert!(!next.compare_and_swap(None, UiLanguage::English).unwrap());
    assert!(
        !next
            .compare_and_swap(Some(UiLanguage::English), UiLanguage::English)
            .unwrap()
    );
    assert!(
        next.compare_and_swap(Some(UiLanguage::Chinese), UiLanguage::English)
            .unwrap()
    );
    assert_eq!(
        next.read().unwrap(),
        SavedLanguage::Present(UiLanguage::English)
    );
}

#[test]
fn only_one_concurrent_first_choice_is_saved() {
    let directory = tempdir().unwrap();
    let first = LanguagePreferences::open_at(directory.path()).unwrap();
    let second = LanguagePreferences::open_at(directory.path()).unwrap();
    let start = Barrier::new(2);
    let (english, chinese) = thread::scope(|scope| {
        let ready = &start;
        let other = scope.spawn(move || {
            ready.wait();
            second.compare_and_swap(None, UiLanguage::Chinese).unwrap()
        });
        start.wait();
        (
            first.compare_and_swap(None, UiLanguage::English).unwrap(),
            other.join().unwrap(),
        )
    });
    assert_ne!(english, chinese);
    let expected = if english {
        UiLanguage::English
    } else {
        UiLanguage::Chinese
    };
    assert_eq!(first.read().unwrap(), SavedLanguage::Present(expected));
}

#[test]
fn an_unrecognized_record_is_neither_returned_nor_replaced() {
    let directory = tempdir().unwrap();
    let preferences = LanguagePreferences::open_at(directory.path()).unwrap();
    let fixture = Connection::open(directory.path().join(DATABASE_FILE)).unwrap();
    fixture
        .execute(
            "INSERT INTO ui_language_preference VALUES (1, 2, 'future-value')",
            [],
        )
        .unwrap();
    assert_eq!(preferences.read().unwrap(), SavedLanguage::Unsupported);
    for expected in [None, Some(UiLanguage::Chinese), Some(UiLanguage::English)] {
        assert!(
            !preferences
                .compare_and_swap(expected, UiLanguage::English)
                .unwrap()
        );
    }
    let record: (i64, String) = fixture
        .query_row(
            "SELECT record_version, locale FROM ui_language_preference",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(record, (2, "future-value".to_owned()));
}

#[test]
fn the_database_rejects_invalid_v1_languages_and_additional_slots() {
    let directory = tempdir().unwrap();
    let preferences = LanguagePreferences::open_at(directory.path()).unwrap();
    let fixture = Connection::open(directory.path().join(DATABASE_FILE)).unwrap();
    for (slot, version, tag) in [(2, 1, "en"), (1, 1, "invalid"), (1, 0, "en")] {
        let error = fixture
            .execute(
                "INSERT INTO ui_language_preference VALUES (?1, ?2, ?3)",
                rusqlite::params![slot, version, tag],
            )
            .unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation)
        );
    }
    assert_eq!(preferences.read().unwrap(), SavedLanguage::Missing);
}

#[test]
fn a_preference_connection_neither_recovers_nor_owns_running_tasks() {
    let directory = tempdir().unwrap();
    let owner = Store::open_at(directory.path()).unwrap();
    owner
        .upsert_session(&session_record(SESSION, WORKSPACE))
        .unwrap();
    owner.insert_task(&task_record(SESSION)).unwrap();
    drop(owner);
    let preferences = LanguagePreferences::open_at(directory.path()).unwrap();
    assert!(
        preferences
            .compare_and_swap(None, UiLanguage::English)
            .unwrap()
    );
    let observer = Connection::open(directory.path().join(DATABASE_FILE)).unwrap();
    let status: String = observer
        .query_row("SELECT status FROM tasks WHERE id=?1", [TASK], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(status, "running");
    let owner = Store::open_at(directory.path()).unwrap();
    assert_eq!(owner.task(TASK).unwrap().unwrap().status, TaskStatus::Error);
    assert_eq!(
        preferences.read().unwrap(),
        SavedLanguage::Present(UiLanguage::English)
    );
}

#[test]
fn a_future_database_version_is_not_migrated_or_reset() {
    let directory = tempdir().unwrap();
    let fixture = Connection::open(directory.path().join(DATABASE_FILE)).unwrap();
    fixture
        .execute_batch(
            "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY, applied_at TEXT);
                         INSERT INTO schema_migrations VALUES (99, 'future')",
        )
        .unwrap();
    assert!(matches!(
        LanguagePreferences::open_at(directory.path()),
        Err(StoreError::FutureSchema { found: 99, .. })
    ));
    let version: i64 = fixture
        .query_row("SELECT version FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(version, 99);
    let tables: i64 = fixture
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='ui_language_preference'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
}
