use super::*;
use crate::store::{UsageAxis, UsageGroupKey};
use serde_json::{Value, json};

fn physical_fixture_root(temp: &tempfile::TempDir) -> std::path::PathBuf {
    dunce::canonicalize(temp.path()).unwrap()
}

#[test]
fn passive_usage_reader_does_not_create_a_profile_recover_a_task_or_migrate_its_database() {
    use crate::store::read_usage_page;
    use crate::store::test_support::{session_record, task_record};
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp).join("data");
    assert!(
        read_usage_page(&home, UsageAxis::Model, None)
            .unwrap()
            .groups
            .is_empty()
    );
    assert!(!home.exists());
    let store = Store::open_at(&home).unwrap();
    store
        .upsert_session(&session_record(SESSION, WORKSPACE))
        .unwrap();
    store.insert_task(&task_record(SESSION)).unwrap();
    drop(store);
    assert!(
        read_usage_page(&home, UsageAxis::Task, None)
            .unwrap()
            .groups
            .is_empty()
    );
    let database = rusqlite::Connection::open(home.join(crate::store::DATABASE_FILE)).unwrap();
    let status: String = database
        .query_row("SELECT status FROM tasks", [], |row| row.get(0))
        .unwrap();
    assert_eq!(status, "running");
    database
        .execute(
            "INSERT INTO schema_migrations(version,applied_at) VALUES(999,'future')",
            [],
        )
        .unwrap();
    assert!(matches!(
        read_usage_page(&home, UsageAxis::Task, None),
        Err(StoreError::FutureSchema { found: 999, .. })
    ));
    assert_eq!(
        database
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        999
    );
}

#[test]
fn dashboard_groups_exact_reported_counts_and_preserves_unknowns_across_reopen() {
    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    for (index, (session, provider, input, read, write, output, total, basis)) in [
        (
            "first",
            "relay-a",
            100,
            20,
            None,
            Some(0),
            Some(i64::MAX as u64),
            CacheInputAccounting::Inclusive,
        ),
        (
            "first",
            "relay-b",
            130,
            50,
            Some(20),
            None,
            None,
            CacheInputAccounting::Uncached,
        ),
        (
            "second",
            "relay-a",
            1000,
            8,
            None,
            None,
            Some(i64::MAX as u64),
            CacheInputAccounting::Unknown,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let usage = Usage {
            input: Some(input),
            cached_input: Some(read),
            cache_write_input: write,
            output,
            total,
            ..Usage::default()
        };
        let mut batch = observed(
            100 + index as u32,
            session,
            "task",
            provider,
            "same-model",
            usage,
            basis,
        );
        if index == 1 {
            batch.usage[0].estimated_input = None;
        }
        store
            .append_task_telemetry(session, "task", Path::new(WORKSPACE), batch)
            .unwrap();
    }
    drop(store);
    let store = Store::open_at(home.path()).unwrap();
    let groups = |axis| {
        serde_json::to_value(store.usage_page(axis, None).unwrap()).unwrap()["groups"].clone()
    };
    let sessions = groups(UsageAxis::Session);
    let first = &sessions[0];
    assert_eq!(first["key"], json!({"by":"session","session":"first"}));
    assert_eq!(first["calls"], 2);
    assert_eq!(
        first["actual"]["input"],
        json!({"tokens":"230","reports":2})
    );
    assert_eq!(first["actual"]["output"], json!({"tokens":"0","reports":1}));
    assert!(first["actual"].get("reasoning_output").is_none());
    assert_eq!(
        first["estimated_input"],
        json!({"tokens":"113","reports":1})
    );
    assert_eq!(
        first["cache_hit"],
        json!({"fraction":70.0 / 300.0,"reports":2})
    );
    assert!(sessions[1]["cache_hit"].is_null());
    let tasks = groups(UsageAxis::Task);
    assert_eq!(tasks.as_array().unwrap().len(), 2);
    assert_eq!(
        tasks[1]["key"],
        json!({"by":"task","session":"second","task":"task"})
    );
    let models = groups(UsageAxis::Model);
    assert_eq!(models.as_array().unwrap().len(), 2);
    assert_eq!(
        models[0]["key"],
        json!({"by":"model","provider":"relay-a","model":"same-model"})
    );
    assert_eq!(
        models[0]["actual"]["total"],
        json!({"tokens":"18446744073709551614","reports":2})
    );
    assert_eq!(models[0]["cache_hit"], json!({"fraction":0.2,"reports":1}));
    assert_eq!(models[1]["estimated_input"], Value::Null);
    let wire = models.to_string();
    assert!(!wire.contains(WORKSPACE));
    assert!(!wire.contains("attributes_json"));
}

#[test]
fn a_pre_span_database_keeps_its_counts_without_migrating_or_guessing_cache_accounting() {
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp);
    let mut database = rusqlite::Connection::open(home.join(crate::store::DATABASE_FILE)).unwrap();
    crate::store::migrate::migrate_to(&mut database, 1).unwrap();
    database.execute("INSERT INTO usage_records(id,session_id,provider,model,input,cached_input,created_at) VALUES('old','s','p','m',9,3,'now')",[]).unwrap();
    let page = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(page.groups[0].actual["input"].tokens, 9);
    assert!(page.groups[0].cache_hit.is_none());
    assert_eq!(
        database
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| row
                .get::<_, u32>(
                0
            ))
            .unwrap(),
        1
    );
}

#[test]
fn dashboard_pages_whole_groups_without_skipping_legacy_unassigned_tasks() {
    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    assert!(
        store
            .usage_page(UsageAxis::Task, None)
            .unwrap()
            .groups
            .is_empty()
    );
    store
        .upsert_session(&crate::store::test_support::session_record(
            "only", WORKSPACE,
        ))
        .unwrap();
    for index in 0..27 {
        let task = (index > 0).then(|| format!("task-{index:02}"));
        let event = Event::UsageRecorded(UsageRecorded {
            step: 1,
            provider: "relay".into(),
            model: "fixture".into(),
            estimated_input: None,
            usage: Usage::default(),
            meta: EventMeta {
                v: USAGE_RECORDED_VERSION,
                task_id: task,
                ..meta("only", 200 + index)
            },
        });
        store.append_event(event).unwrap();
    }
    let first = store.usage_page(UsageAxis::Task, None).unwrap();
    assert_eq!(first.groups.len(), 20);
    assert_eq!(
        first.groups[0].key,
        UsageGroupKey::Task {
            session: "only".into(),
            task: None
        }
    );
    let next = first.next.unwrap();
    assert_eq!(next, first.groups.last().unwrap().key);
    assert!(store.usage_page(UsageAxis::Session, Some(&next)).is_err());
    let second = store.usage_page(UsageAxis::Task, Some(&next)).unwrap();
    assert!(second.next.is_none());
    assert_eq!(second.groups.len(), 7);
    for (offset, group) in second.groups.iter().enumerate() {
        assert_eq!(
            group.key,
            UsageGroupKey::Task {
                session: "only".into(),
                task: Some(format!("task-{:02}", 20 + offset))
            }
        );
        assert_eq!(group.calls, 1);
        assert!(
            group.actual.is_empty() && group.estimated_input.is_none() && group.cache_hit.is_none()
        );
    }
}

fn append_fixture_usage(store: &mut Store, index: u32, input: u64) {
    let usage = Usage {
        input: Some(input),
        ..Usage::default()
    };
    let batch = observed(
        index,
        SESSION,
        TASK,
        "fixture-provider",
        "fixture-model",
        usage,
        CacheInputAccounting::Unknown,
    );
    store
        .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), batch)
        .unwrap();
}

fn fixture_inventory(home: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
    std::fs::read_dir(home)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), std::fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn cold_wal_dashboard_reads_persisted_usage_without_changing_profile_files() {
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp);
    let mut writer = Store::open_at(&home).unwrap();
    append_fixture_usage(&mut writer, 320, 15);
    drop(writer);
    let before = fixture_inventory(&home);
    assert!(!home.join("thalion.db-wal").exists());
    assert!(!home.join("thalion.db-shm").exists());

    for _ in 0..2 {
        let page = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
        assert_eq!(page.groups.len(), 1);
        let group = &page.groups[0];
        assert_eq!(group.calls, 1);
        assert_eq!(group.actual["input"].tokens, 15);
        let after = fixture_inventory(&home);
        assert_eq!(
            before.keys().collect::<Vec<_>>(),
            after.keys().collect::<Vec<_>>()
        );
        assert!(before == after, "the dashboard changed a profile file");
    }
}

#[test]
fn live_wal_dashboard_reads_committed_usage_without_seeing_an_open_write() {
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp);
    let mut writer = Store::open_at(&home).unwrap();
    writer
        .conn
        .pragma_update(None, "wal_autocheckpoint", 0)
        .unwrap();
    writer
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let database = home.join(crate::store::DATABASE_FILE);
    let checkpointed = std::fs::read(&database).unwrap();
    append_fixture_usage(&mut writer, 321, 16);
    assert!(
        std::fs::metadata(home.join("thalion.db-wal"))
            .unwrap()
            .len()
            > 0
    );
    assert!(checkpointed == std::fs::read(&database).unwrap());

    let pending = writer.conn.transaction().unwrap();
    assert_eq!(
        pending
            .execute("UPDATE usage_records SET input=99", [])
            .unwrap(),
        1
    );
    let page = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(page.groups.len(), 1);
    let group = &page.groups[0];
    assert_eq!(group.calls, 1);
    assert_eq!(group.actual["input"].tokens, 16);
    pending.rollback().unwrap();
    assert!(checkpointed == std::fs::read(&database).unwrap());
}

#[test]
fn usage_reader_refuses_an_incomplete_wal_pair_without_creating_a_sidecar() {
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp);
    let mut writer = Store::open_at(&home).unwrap();
    append_fixture_usage(&mut writer, 322, 21);
    drop(writer);
    std::fs::write(home.join("thalion.db-wal"), []).unwrap();
    let before = fixture_inventory(&home);

    let result = crate::store::read_usage_page(&home, UsageAxis::Session, None);
    assert!(before == fixture_inventory(&home));
    assert!(result.is_err());
}

#[test]
fn cold_usage_reader_treats_uri_punctuation_in_the_profile_as_path_bytes() {
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp).join("local #usage %2F 统计");
    let mut writer = Store::open_at(&home).unwrap();
    append_fixture_usage(&mut writer, 323, 22);
    drop(writer);
    let before = fixture_inventory(&home);

    let page = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(page.groups[0].actual["input"].tokens, 22);
    assert!(before == fixture_inventory(&home));
}

#[cfg(unix)]
#[test]
fn usage_reader_resolves_the_host_profile_root_for_live_and_cold_snapshots() {
    let temp = tempdir().unwrap();
    let root = physical_fixture_root(&temp);
    let profile = root.join("physical");
    let alias = root.join("alias");
    std::fs::create_dir(&profile).unwrap();
    std::os::unix::fs::symlink(&profile, &alias).unwrap();
    let mut writer = Store::open_at(profile.join("data")).unwrap();
    append_fixture_usage(&mut writer, 326, 26);
    let home = alias.join("data");

    let live = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(live.groups[0].actual["input"].tokens, 26);
    drop(writer);
    let before = fixture_inventory(&home);
    let cold = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(cold.groups[0].actual["input"].tokens, 26);
    assert_eq!(before, fixture_inventory(&home));

    let database = profile.join("data").join(crate::store::DATABASE_FILE);
    let moved_database = database.with_extension("fixture");
    std::fs::rename(&database, &moved_database).unwrap();
    std::os::unix::fs::symlink(&moved_database, &database).unwrap();
    assert!(matches!(
        crate::store::read_usage_page(&home, UsageAxis::Session, None),
        Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput
    ));
}

#[test]
fn usage_reader_defers_to_profile_open_or_close_in_progress() {
    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp);
    let mut writer = Store::open_at(&home).unwrap();
    append_fixture_usage(&mut writer, 324, 24);
    drop(writer);
    let before = fixture_inventory(&home);

    let opening = crate::store::lock_database_open(&home).unwrap();
    let result = crate::store::read_usage_page(&home, UsageAxis::Session, None);
    drop(opening);
    assert!(matches!(
        result,
        Err(crate::store::StoreError::UsageSnapshotUnavailable)
    ));
    assert!(before == fixture_inventory(&home));
    let page = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(page.groups[0].actual["input"].tokens, 24);
}

#[test]
fn settings_connection_releases_the_last_wal_after_usage_readers_finish() {
    use std::sync::{Barrier, mpsc};
    use std::time::Duration;

    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp);
    let mut writer = Store::open_at(&home).unwrap();
    let settings = crate::store::LanguagePreferences::open_at(&home).unwrap();
    append_fixture_usage(&mut writer, 325, 25);
    drop(writer);

    let reader = std::fs::File::open(home.join(crate::store::DATABASE_OPEN_LOCK)).unwrap();
    reader.lock_shared().unwrap();
    let ready = Barrier::new(2);
    let (closed, finished) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            ready.wait();
            drop(settings);
            closed.send(()).unwrap();
        });
        ready.wait();
        let closing = finished.recv_timeout(Duration::from_millis(100));
        let sidecars_exist =
            home.join("thalion.db-wal").is_file() && home.join("thalion.db-shm").is_file();
        drop(reader);
        assert_eq!(closing, Err(mpsc::RecvTimeoutError::Timeout));
        assert!(sidecars_exist);
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let before = fixture_inventory(&home);
    assert!(!home.join("thalion.db-wal").exists());
    assert!(!home.join("thalion.db-shm").exists());
    let page = crate::store::read_usage_page(&home, UsageAxis::Session, None).unwrap();
    assert_eq!(page.groups[0].actual["input"].tokens, 25);
    assert!(before == fixture_inventory(&home));
}

#[cfg(unix)]
#[test]
fn readonly_historical_wal_profile_can_be_read_without_sidecars_or_lock_files() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    struct RestoreMode<'a> {
        path: &'a Path,
        old: Permissions,
    }

    impl Drop for RestoreMode<'_> {
        fn drop(&mut self) {
            // This only changes permissions on this test's fixture, before TempDir cleans it up.
            let _ = fs::set_permissions(self.path, self.old.clone());
        }
    }

    let temp = tempdir().unwrap();
    let home = physical_fixture_root(&temp).join("historical");
    fs::create_dir(&home).unwrap();
    let database = home.join(crate::store::DATABASE_FILE);
    let mut writer = rusqlite::Connection::open(&database).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    crate::store::migrate::migrate_to(&mut writer, 1).unwrap();
    writer
        .execute(
            "INSERT INTO usage_records(id,session_id,provider,model,input,cached_input,created_at)
             VALUES('old','s','fixture-provider','fixture-model',23,4,'now')",
            [],
        )
        .unwrap();
    drop(writer);

    let before = fixture_inventory(&home);
    assert_eq!(
        before.keys().map(|key| key.as_os_str()).collect::<Vec<_>>(),
        [database.file_name().unwrap()]
    );
    let database_permissions = fs::metadata(&database).unwrap().permissions();
    let home_permissions = fs::metadata(&home).unwrap().permissions();
    let verify = {
        let _restore_database = RestoreMode {
            path: &database,
            old: database_permissions.clone(),
        };
        fs::set_permissions(&database, Permissions::from_mode(0o400)).unwrap();
        let _restore_home = RestoreMode {
            path: &home,
            old: home_permissions.clone(),
        };
        fs::set_permissions(&home, Permissions::from_mode(0o500)).unwrap();
        crate::store::read_usage_page(&home, UsageAxis::Session, None)
    };

    assert_eq!(
        fs::metadata(&home).unwrap().permissions().mode(),
        home_permissions.mode()
    );
    assert_eq!(
        fs::metadata(&database).unwrap().permissions().mode(),
        database_permissions.mode()
    );
    assert!(
        before == fixture_inventory(&home),
        "the dashboard changed the historical fixture"
    );
    let page = verify.unwrap();
    assert_eq!(page.groups.len(), 1);
    let group = &page.groups[0];
    assert_eq!(group.calls, 1);
    assert_eq!(group.actual["input"].tokens, 23);
    assert!(group.cache_hit.is_none());
}
