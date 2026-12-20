use super::*;
use crate::store::Store;

#[cfg(unix)]
#[tokio::test]
async fn capability_check_lock_unlocks_while_a_cloned_handle_survives() {
    let home = tempfile::tempdir().unwrap();
    let store = CapabilityPersistence::open(home.path(), "mock-endpoint").unwrap();
    let lock = store.lock_check("model").await.unwrap();
    let inherited = lock.try_clone().unwrap();
    let path = home
        .path()
        .join("capability-check-locks")
        .join(&store.endpoint_key)
        .join(CapabilityPersistence::model_key("model"));
    drop(lock);

    let contender = super::super::open_lock_file(&path).unwrap();
    assert!(
        contender.try_lock().is_ok(),
        "the capability check lock survived after the probe permit dropped"
    );
    drop(contender);
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn capability_override_lock_unlocks_while_a_cloned_handle_survives() {
    let home = tempfile::tempdir().unwrap();
    let store = CapabilityPersistence::open(home.path(), "mock-endpoint").unwrap();
    let lock = store.override_writer().unwrap();
    let inherited = lock.try_clone().unwrap();
    let path = home.path().join("capability-overrides.lock");
    drop(lock);

    let contender = super::super::open_lock_file(&path).unwrap();
    assert!(
        contender.try_lock().is_ok(),
        "the capability override lock survived after write_override returned"
    );
    drop(contender);
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn override_success_no_change_and_validation_error_release_cloned_locks() {
    use crate::store::lock::test_support::{assert_unlocked, capture};
    let home = tempfile::tempdir().unwrap();
    let store = CapabilityPersistence::open(home.path(), "fixture").unwrap();
    let path = home.path().join("capability-overrides.lock");
    drop(super::super::open_lock_file(&path).unwrap());
    let (_observer, inherited) = capture(&path).unwrap();
    assert!(store.write_override("model", Some(entry(1234))).unwrap());
    assert!(!inherited.borrow().is_empty());
    assert_unlocked(&path).unwrap();
    assert!(!store.write_override("missing", None).unwrap());
    assert!(inherited.borrow().len() >= 2);
    assert_unlocked(&path).unwrap();
    assert!(store.write_override("model", Some(entry(0))).is_err());
    assert!(inherited.borrow().len() >= 3);
    assert_unlocked(&path).unwrap();
}

#[tokio::test]
async fn capability_probe_lock_remains_exclusive_and_debug_is_opaque() {
    let home = tempfile::tempdir().unwrap();
    let store = CapabilityPersistence::open(home.path(), "private-fixture-endpoint").unwrap();
    let permit = store.lock_check("private-fixture-model").await.unwrap();
    assert_eq!(format!("{permit:?}"), "CapabilityCheckLock { .. }");
    let path = home
        .path()
        .join("capability-check-locks")
        .join(&store.endpoint_key)
        .join(CapabilityPersistence::model_key("private-fixture-model"));
    let contender = super::super::open_lock_file(&path).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            contender.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
    }
    drop(permit);
    contender.try_lock().unwrap();
    contender.unlock().unwrap();
}

fn entry(context_window: u32) -> ModelCapabilities {
    ModelCapabilities {
        context_window,
        max_output: 1234,
        tools: false,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        price_step: Some(16_000),
        source: CapabilitySource::Builtin,
    }
}

#[test]
fn t13_upsert_keeps_one_composite_key_and_ignores_an_invalid_cache_timestamp() {
    let home = tempfile::tempdir().unwrap();
    let store = CapabilityPersistence::open(home.path(), "mock-endpoint-a").unwrap();
    let stamp = OffsetDateTime::UNIX_EPOCH;
    let mut value = SelfCheckRecord {
        checked_at: stamp,
        tools: true,
        streaming: true,
        long_context: false,
        prompt_cache: false,
    };
    store.write_check("same-model", value).unwrap();
    value.checked_at += Duration::hours(1);
    value.streaming = false;
    store.write_check("same-model", value).unwrap();
    let alternate = CapabilityPersistence::open(home.path(), "mock-endpoint-b").unwrap();
    assert!(alternate.read_check("same-model").unwrap().is_none());

    let measured = store.read_check("same-model").unwrap().unwrap();
    assert_eq!(measured.checked_at, stamp + Duration::hours(1));
    assert!(!measured.streaming);
    {
        let db = store.db.lock().unwrap();
        let count: u32 = db
            .query_row("SELECT count(*) FROM provider_self_checks", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
        db.execute("UPDATE provider_self_checks SET checked_at='corrupt'", [])
            .unwrap();
    }
    assert!(store.read_check("same-model").unwrap().is_none());
}

#[test]
fn t13_override_file_preserves_other_writers_and_rejects_invalid_input_without_replacing_it() {
    let home = tempfile::tempdir().unwrap();
    let first = CapabilityPersistence::open(home.path(), "mock-endpoint-a").unwrap();
    let second = CapabilityPersistence::open(home.path(), "mock-endpoint-b").unwrap();
    first.write_override("a", Some(entry(34_000))).unwrap();
    second.write_override("a", Some(entry(89_000))).unwrap();
    first.write_override("b", Some(entry(47_000))).unwrap();
    assert!(first.write_override("a", None).unwrap());
    assert_eq!(
        first.load_overrides().unwrap()[&CapabilityPersistence::model_key("b")].context_window,
        47_000
    );
    assert_eq!(
        second.load_overrides().unwrap()[&CapabilityPersistence::model_key("a")].context_window,
        89_000
    );
    let path = home.path().join(OVERRIDES_FILE);
    let saved = fs::read(&path).unwrap();
    assert!(first.write_override("a", Some(entry(0))).is_err());
    assert_eq!(
        fs::read(&path).unwrap(),
        saved,
        "an invalid requested change must not erase old entries"
    );

    fs::write(&path, b"{invalid-config").unwrap();
    assert!(matches!(
        first.write_override("b", None),
        Err(StoreError::InvalidCapabilityOverrides)
    ));
    assert_eq!(
        fs::read(&path).unwrap(),
        b"{invalid-config",
        "do not overwrite a broken user config"
    );
}

fn t13_seed_live_chat(home: &Path) -> Store {
    let live = Store::open_at(home).unwrap();
    live.conn
        .execute_batch(
            "INSERT INTO sessions (id, workspace, created_at, updated_at)
           VALUES ('conversation', 'fixture', '2026-12-08', '2026-12-08');
         INSERT INTO tasks (id, session_id, user_message_id, status, started_at)
           VALUES ('task', 'conversation', 'message', 'running', '2026-12-08');",
        )
        .unwrap();
    live
}

fn t13_read_task_status(home: &Path) -> (String, Option<String>) {
    rusqlite::Connection::open(home.join(super::super::DATABASE_FILE))
        .unwrap()
        .query_row(
            "SELECT status,outcome_detail FROM tasks WHERE id='task'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

#[test]
fn t13_capability_only_connection_does_not_recover_chat_tasks() {
    let home = tempfile::tempdir().unwrap();
    drop(t13_seed_live_chat(home.path()));
    let _capability_only = CapabilityPersistence::open(home.path(), "mock-endpoint").unwrap();
    assert_eq!(
        t13_read_task_status(home.path()),
        ("running".to_owned(), None)
    );
    let _chat = Store::open_at(home.path()).unwrap();
    assert_eq!(
        t13_read_task_status(home.path()),
        ("error".to_owned(), Some("interrupted_by_crash".to_owned()))
    );
}

#[test]
fn t13_open_cache_does_not_keep_crashed_chat_owner_alive() {
    let home = tempfile::tempdir().unwrap();
    let chat = t13_seed_live_chat(home.path());
    let _capability_only = CapabilityPersistence::open(home.path(), "mock-endpoint").unwrap();
    drop(chat);
    let _reopened_chat = Store::open_at(home.path()).unwrap();
    assert_eq!(
        t13_read_task_status(home.path()),
        ("error".to_owned(), Some("interrupted_by_crash".to_owned()))
    );
}

#[test]
fn t13_an_invalid_boolean_never_enables_a_cached_capability() {
    let home = tempfile::tempdir().unwrap();
    let store = CapabilityPersistence::open(home.path(), "mock-endpoint").unwrap();
    store
        .write_check(
            "model",
            SelfCheckRecord {
                checked_at: OffsetDateTime::UNIX_EPOCH,
                tools: false,
                streaming: true,
                long_context: true,
                prompt_cache: true,
            },
        )
        .unwrap();
    let fixture =
        rusqlite::Connection::open(home.path().join(super::super::DATABASE_FILE)).unwrap();
    fixture
        .execute_batch(
            "PRAGMA ignore_check_constraints=ON; UPDATE provider_self_checks SET tools=2;",
        )
        .unwrap();
    assert!(
        store.read_check("model").unwrap().is_none(),
        "a fixture bypassing SQLite CHECK cannot enable tools"
    );
}
