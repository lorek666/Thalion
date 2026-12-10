use super::*;
use crate::store::{UsageAxis, UsageGroupKey};
use serde_json::{Value, json};

// The macOS temp root may be an alias. Pass only the physical fixture path to the read-only store.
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
