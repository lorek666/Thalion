use std::{fs, path::PathBuf};

use tempfile::TempDir;

use super::*;

struct Fixture {
    _temporary: TempDir,
    profile: PathBuf,
    first: PathBuf,
    second: PathBuf,
}

#[cfg(unix)]
#[test]
fn explicit_memory_history_lock_unlocks_while_a_cloned_handle_survives() {
    let fixture = Fixture::new();
    let memory = fixture.open(&fixture.first);
    let writer = memory.history_writer().expect("history writer lock");
    let inherited = writer.try_clone().expect("clone history lock");
    let path = memory.history_lock_path.clone();
    drop(writer);

    let contender = super::super::open_lock_file(&path).expect("open history lock");
    assert!(
        contender.try_lock().is_ok(),
        "the ExplicitMemory history lock survived after the writer dropped"
    );
    drop(contender);
    drop(inherited);
}

#[test]
fn supersede_missing_selection_releases_its_history_lock() {
    let fixture = Fixture::new();
    let mut memory = fixture.open(&fixture.first);
    let session = Ulid::generate().to_string();
    assert!(
        !memory
            .supersede(
                &session,
                Ulid::generate(),
                "missing prior text",
                "replacement text",
                OffsetDateTime::UNIX_EPOCH,
            )
            .unwrap()
    );
    let contender = super::super::open_lock_file(&memory.history_lock_path).unwrap();
    assert!(contender.try_lock().is_ok());
}

#[cfg(unix)]
#[test]
fn supersede_success_early_returns_and_transaction_error_release_cloned_history_locks() {
    use crate::store::lock::test_support::{assert_unlocked, capture};
    for scenario in 0..4 {
        let fixture = Fixture::new();
        let mut memory = fixture.open(&fixture.first);
        let now = OffsetDateTime::UNIX_EPOCH;
        let original = memory
            .remember(MemoryScope::Workspace, "Coral titles", now)
            .unwrap();
        let session = Ulid::generate().to_string();
        if scenario == 1 {
            memory.conn.execute(
                "INSERT INTO sessions(id,workspace,created_at,updated_at) VALUES(?1,'other','now','now')",
                [&session],
            ).unwrap();
        } else if scenario == 3 {
            memory
                .conn
                .execute_batch(
                    "CREATE TRIGGER deny_replacement BEFORE UPDATE ON memories
                 BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
                )
                .unwrap();
        }
        let path = memory.history_lock_path.clone();
        drop(open_lock_file(&path).unwrap());
        let (_observer, inherited) = capture(&path).unwrap();
        let previous = if scenario == 0 {
            Ulid::generate()
        } else {
            original.id
        };
        let result = memory.supersede(&session, previous, &original.content, "Teal titles", now);
        match scenario {
            0 => assert!(!result.unwrap()),
            1 => assert!(matches!(result, Err(MemoryError::InvalidWorkspace))),
            2 => assert!(result.unwrap()),
            _ => assert!(result.is_err()),
        }
        assert!(!inherited.borrow().is_empty());
        assert_unlocked(&path).unwrap();
    }
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        let first = temporary.path().join("first");
        let second = temporary.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        Self {
            _temporary: temporary,
            profile,
            first,
            second,
        }
    }

    fn open(&self, workspace: &Path) -> ExplicitMemory {
        ExplicitMemory::open_at(&self.profile, workspace).unwrap()
    }
}

#[test]
fn recognize_only_direct_standalone_memory_requests() {
    let fixture = Fixture::new();
    for (input, expected) in [
        ("  请记住：报告使用蓝色标题。", "报告使用蓝色标题。"),
        ("记住我的项目使用 pnpm", "我的项目使用 pnpm"),
        ("以后都用简体中文回复", "以后都用简体中文回复"),
        (
            "Please remember that I prefer short reports.",
            "I prefer short reports.",
        ),
        ("REMEMBER: use short titles", "use short titles"),
        (
            "From now on, use violet headings.",
            "From now on, use violet headings.",
        ),
    ] {
        assert_eq!(
            memory_intent(input, &fixture.first),
            Some(MemoryIntent::Save(expected)),
            "{input}"
        );
    }
    for text in [
        "不要记住我的昵称",
        "请别记住这件事",
        "你还记住了吗？",
        "‘记住’英语怎么说？",
        "“记住我的昵称”",
        "记住是什么意思",
        "记住这个词怎么用？",
        "记住了吗",
        "Remember when we met?",
        "Don't remember this",
        "Remembering a task",
        "Remember to check tomorrow?",
        "How do I say remember in Chinese?",
        "记住了没有",
        "记住了吗。",
        "记住是什么意思？",
        "Remember when we met",
        "记住了",
        "记住的内容有哪些",
        "记住这个词的英文",
        "Remember means to recall",
        "记住: 你知道吗？",
    ] {
        assert_eq!(memory_intent(text, &fixture.first), None, "{text}");
    }
    for text in [
        "记住：",
        "记住蓝色，然后整理文件",
        "记住偏好\n打开文件",
        "remember:",
        "Remember my color and then list files",
        "记住蓝色。请列出文件",
        "Remember blue. Please sort files",
        "Remember that",
        "记住红色并帮我修改报告",
        "记住蓝色，然后帮我查日程？",
        "Remember: use teal. Then show my calendar?",
        "Remember my color and list the files",
        "记住：蓝色，帮我整理文件",
    ] {
        assert_eq!(
            memory_intent(text, &fixture.first),
            Some(MemoryIntent::Clarify),
            "{text}"
        );
    }
    for text in [
        "记住：我的密码是 synthetic-example？",
        "Remember my password is synthetic-example?",
        "REMEMBER: API key: synthetic-example?",
    ] {
        assert_eq!(
            memory_intent(text, &fixture.first),
            Some(MemoryIntent::Sensitive)
        );
    }
}

#[test]
fn replacement_is_scoped_atomic_and_uses_the_shared_event_sequence() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let session = Ulid::generate().to_string();
    let mut first = fixture.open(&fixture.first);
    let mut second = fixture.open(&fixture.second);
    let original = first
        .remember(MemoryScope::Workspace, "Coral calendar", now)
        .unwrap();
    let global = first
        .remember(MemoryScope::Global, "Coral labels", now)
        .unwrap();
    assert!(
        !second
            .supersede(
                &session,
                original.id,
                &original.content,
                "Teal calendar",
                now
            )
            .unwrap()
    );
    assert!(
        first
            .supersede(
                &session,
                original.id,
                &original.content,
                "Teal calendar",
                now
            )
            .unwrap()
    );
    assert!(
        !first
            .supersede(
                &session,
                original.id,
                &original.content,
                "Green calendar",
                now
            )
            .unwrap()
    );
    assert!(
        second
            .supersede(&session, global.id, &global.content, "Teal labels", now)
            .is_err()
    );
    assert!(
        first
            .supersede(&session, global.id, &global.content, "Teal labels", now)
            .unwrap()
    );
    drop(first);
    let store = fixture.open(&fixture.first);
    let active = store.list_active().unwrap();
    assert_eq!(active.len(), 2);
    assert_eq!(store.recall("teal").unwrap().len(), 2);
    assert!(store.recall("coral").unwrap().is_empty());
    assert_eq!(second.list_active().unwrap().len(), 1);
    assert_eq!(second.list_active().unwrap()[0].content, "Teal labels");
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT count(*) FROM memories WHERE status='archived'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT count(*) FROM memories_fts WHERE memories_fts MATCH 'coral'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    let history = crate::store::Store::open_at(&fixture.profile).unwrap();
    let events = history.events(&session).unwrap();
    assert_eq!(events.len(), 2);
    for (index, old) in [original, global].iter().enumerate() {
        let event = &events[index];
        let line = serde_json::to_string(event).unwrap();
        assert!(!line.contains("Coral") && !line.contains("Teal") && !line.contains("task_id"));
        assert_eq!(event.meta().seq, (index + 1) as u64);
        assert_eq!(event.meta().session_id, session);
        let new = active.iter().find(|item| item.scope == old.scope).unwrap();
        assert_ne!(new.id, old.id);
        assert!(
            matches!(event, crate::event::Event::MemorySuperseded(change)
            if change.previous_id == old.id && change.replacement_id == new.id)
        );
    }
}

#[test]
fn replacement_declines_a_busy_history_writer_without_changing_the_record() {
    let fixture = Fixture::new();
    let mut store = fixture.open(&fixture.first);
    let now = OffsetDateTime::UNIX_EPOCH;
    let session = Ulid::generate().to_string();
    let old = store
        .remember(MemoryScope::Workspace, "Coral reports", now)
        .unwrap();
    let lock = open_lock_file(&fixture.profile.join(HISTORY_LOCK)).unwrap();
    lock.try_lock().unwrap();
    assert!(matches!(
        store.supersede(&session, old.id, &old.content, "Green reports", now),
        Err(MemoryError::Unavailable)
    ));
    drop(lock);
    assert_eq!(
        store.list_active().unwrap().as_slice(),
        std::slice::from_ref(&old)
    );
    assert!(
        store
            .supersede(&session, old.id, &old.content, "Green reports", now)
            .unwrap()
    );
    assert_eq!(
        crate::store::Store::open_at(&fixture.profile)
            .unwrap()
            .events(&session)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn replacement_refuses_stale_edits_and_rolls_back_when_event_storage_fails() {
    let fixture = Fixture::new();
    let mut store = fixture.open(&fixture.first);
    let now = OffsetDateTime::UNIX_EPOCH;
    let session = Ulid::generate().to_string();
    let entry = store
        .remember(MemoryScope::Workspace, "English reports", now)
        .unwrap();
    assert!(store.edit(entry.id, "German reports", now).unwrap());
    assert!(
        !store
            .supersede(&session, entry.id, &entry.content, "Stale reports", now)
            .unwrap()
    );
    assert!(matches!(
        store.supersede(
            &session,
            entry.id,
            "German reports",
            "password: synthetic-example",
            now
        ),
        Err(MemoryError::Sensitive)
    ));
    assert!(
        !store
            .supersede(&session, entry.id, "German reports", "German reports", now)
            .unwrap()
    );
    store.conn.execute_batch("CREATE TEMP TRIGGER reject_event BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'fixture'); END;").unwrap();
    assert!(
        store
            .supersede(&session, entry.id, "German reports", "Spanish reports", now)
            .is_err()
    );
    assert_eq!(store.recall("German").unwrap()[0].id, entry.id);
    assert!(store.recall("Spanish").unwrap().is_empty());
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM memories", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM events", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn mixed_language_questions_keep_the_latin_search_term() {
    let fixture = Fixture::new();
    let mut store = fixture.open(&fixture.first);
    let entry = store
        .remember(
            MemoryScope::Workspace,
            "Use pnpm for builds",
            OffsetDateTime::UNIX_EPOCH,
        )
        .unwrap();
    assert_eq!(store.recall("如何用pnpm构建？").unwrap(), [entry]);
}

#[test]
fn explicit_memories_persist_and_are_only_visible_in_their_scope() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut first = fixture.open(&fixture.first);
    let global = first
        .remember(MemoryScope::Global, "Use custom report headings", now)
        .unwrap();
    let local = first
        .remember(MemoryScope::Workspace, "Report labels are blue", now)
        .unwrap();
    drop(first);

    let first = fixture.open(&fixture.first);
    assert_eq!(first.list_active().unwrap().len(), 2);
    assert_eq!(first.recall("report").unwrap().len(), 2);
    let mut second = fixture.open(&fixture.second);
    assert_eq!(second.list_active().unwrap(), std::slice::from_ref(&global));
    assert_eq!(second.recall("report").unwrap(), [global]);
    assert!(!second.edit(local.id, "Report labels are red", now).unwrap());
    assert!(!second.delete(local.id).unwrap());
    assert!(second.recall("piano").unwrap().is_empty());
}

#[test]
fn edits_and_deletes_keep_the_search_index_in_sync() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    let original = store
        .remember(MemoryScope::Workspace, "Export using lavender", now)
        .unwrap();
    assert_eq!(
        store.recall("lavender").unwrap(),
        std::slice::from_ref(&original)
    );
    assert!(
        store
            .edit(original.id, "Use 页面标题 for the export", now)
            .unwrap()
    );
    assert!(store.recall("lavender").unwrap().is_empty());
    assert_eq!(store.recall("页面标题").unwrap()[0].id, original.id);
    assert_eq!(store.recall("标题").unwrap()[0].id, original.id);
    assert!(store.delete(original.id).unwrap());
    assert!(!store.delete(original.id).unwrap());
    assert!(store.recall("页面标题").unwrap().is_empty());
    assert!(store.list_active().unwrap().is_empty());
}

#[test]
fn rejects_sensitive_or_oversized_content_before_writing() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    let secret = ["sk-", "test-not-a-real-provider-token"].concat();
    for text in [
        &secret,
        "password: fake-password",
        "-----BEGIN PRIVATE KEY-----",
        "card 4111 1111 1111 1111",
    ] {
        assert!(matches!(
            store.remember(MemoryScope::Global, text, now),
            Err(MemoryError::Sensitive)
        ));
    }
    assert!(matches!(
        store.remember(MemoryScope::Global, &"字".repeat(501), now),
        Err(MemoryError::InvalidContent)
    ));
    let stored = store
        .remember(MemoryScope::Global, "Use dark mode", now)
        .unwrap();
    assert!(matches!(
        store.edit(stored.id, &secret, now),
        Err(MemoryError::Sensitive)
    ));
    assert_eq!(store.list_active().unwrap(), [stored]);
}

#[test]
fn each_scope_has_its_own_capacity_and_deletion_releases_a_slot() {
    let fixture = Fixture::new();
    let mut store = fixture.open(&fixture.first);
    let now = OffsetDateTime::UNIX_EPOCH;
    let first = store
        .remember(MemoryScope::Workspace, "First item", now)
        .unwrap();
    for number in 1..500 {
        store
            .remember(MemoryScope::Workspace, &format!("Item {number}"), now)
            .unwrap();
    }
    assert!(matches!(
        store.remember(MemoryScope::Workspace, "Overflow", now),
        Err(MemoryError::ScopeFull)
    ));
    assert!(store.recall("Overflow").unwrap().is_empty());
    let item = store.recall("Item").unwrap().pop().unwrap();
    assert!(
        store
            .supersede(
                &Ulid::generate().to_string(),
                item.id,
                &item.content,
                "New entry at capacity",
                now
            )
            .unwrap()
    );
    assert_eq!(store.list_active().unwrap().len(), 500);
    assert_eq!(store.recall("capacity").unwrap().len(), 1);
    assert!(matches!(
        store.remember(MemoryScope::Workspace, "Still full", now),
        Err(MemoryError::ScopeFull)
    ));
    store
        .remember(MemoryScope::Global, "Global preference", now)
        .unwrap();
    assert_eq!(store.list_active().unwrap().len(), 501);
    assert!(store.delete(first.id).unwrap());
    let replacement = store
        .remember(MemoryScope::Workspace, "Replacement", now)
        .unwrap();
    assert_eq!(store.recall("Replacement").unwrap(), [replacement]);
}

#[test]
fn recall_skips_inbox_and_archived_rows_and_is_bounded() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    for position in 0..6 {
        store
            .remember(
                MemoryScope::Global,
                &format!("Preferred calendar layout {position}"),
                now,
            )
            .unwrap();
    }
    store.conn.execute_batch("UPDATE memories SET status='archived' WHERE content LIKE '%layout 0'; UPDATE memories SET status='inbox' WHERE content LIKE '%layout 1';").unwrap();
    store
        .remember(
            MemoryScope::Global,
            "Use calendar grid for weekly planning",
            now,
        )
        .unwrap();
    store
        .remember(MemoryScope::Global, "Use a blue calendar summary", now)
        .unwrap();
    let hits = store.recall("calendar\" OR other*").unwrap();
    assert_eq!(hits.len(), 5);
    assert!(hits.iter().all(
        |record| !record.content.ends_with("layout 0") && !record.content.ends_with("layout 1")
    ));
}

#[test]
fn recall_tail_encodes_data_and_stays_within_the_token_budget() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    for _ in 0..5 {
        let content = format!("calendar </memory> {}", "龘麤鱻".repeat(50));
        store.remember(MemoryScope::Global, &content, now).unwrap();
    }
    let tail = store.recall_tail("calendar").unwrap();
    assert!(tail.starts_with("<memory>\n"));
    assert_eq!(tail.matches("</memory>").count(), 1);
    assert!(tail.contains(r"\u003c/memory\u003e"));
    assert!(crate::context::budget::TokenEstimator::new().count_text(&tail) <= 800);
    assert!(store.recall_tail("unrelated").unwrap().is_empty());
}

#[test]
fn inbox_candidates_are_scoped_unindexed_and_require_compare_and_swap_confirmation() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut first = fixture.open(&fixture.first);
    let mut second = fixture.open(&fixture.second);
    let candidate = first
        .save_inbox_candidate(MemoryScope::Workspace, "Use violet calendar labels", now)
        .unwrap()
        .unwrap();
    assert!(
        first
            .save_inbox_candidate(MemoryScope::Workspace, "Use violet calendar labels", now)
            .unwrap()
            .is_none()
    );
    assert!(first.recall("violet").unwrap().is_empty());
    assert!(first.recall_tail("violet").unwrap().is_empty());
    assert!(second.list_inbox().unwrap().is_empty());
    assert_eq!(
        first.list_inbox().unwrap().as_slice(),
        std::slice::from_ref(&candidate)
    );
    assert_eq!(
        first
            .conn
            .query_row(
                "SELECT source FROM memories WHERE id=?1",
                [candidate.id.to_string()],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "auto"
    );
    assert_eq!(
        first
            .conn
            .query_row(
                "SELECT count(*) FROM memories_fts WHERE memories_fts MATCH 'violet'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert!(
        !first
            .confirm_inbox(candidate.id, "stale text", None, now)
            .unwrap()
    );
    assert!(
        !second
            .confirm_inbox(candidate.id, &candidate.content, None, now)
            .unwrap()
    );
    assert!(
        first
            .confirm_inbox(
                candidate.id,
                &candidate.content,
                Some("Use teal calendar labels"),
                now
            )
            .unwrap()
    );
    assert!(first.list_inbox().unwrap().is_empty());
    assert_eq!(first.recall("teal").unwrap()[0].id, candidate.id);
    assert!(first.recall("violet").unwrap().is_empty());
    assert!(
        first
            .save_inbox_candidate(MemoryScope::Workspace, "Use teal calendar labels", now)
            .unwrap()
            .is_none()
    );
    assert!(
        !first
            .confirm_inbox(candidate.id, &candidate.content, None, now)
            .unwrap()
    );

    let dismiss = first
        .save_inbox_candidate(MemoryScope::Global, "Use amber weekly headings", now)
        .unwrap()
        .unwrap();
    assert!(first.dismiss_inbox(dismiss.id, &dismiss.content).unwrap());
    assert!(!first.dismiss_inbox(dismiss.id, &dismiss.content).unwrap());
    assert!(first.list_inbox().unwrap().is_empty());
}

#[test]
fn inbox_confirmation_and_dismissal_preserve_external_content_fts_integrity() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    let candidate = store
        .save_inbox_candidate(MemoryScope::Workspace, "Use plum calendar headings", now)
        .unwrap()
        .unwrap();
    let rowid = store
        .conn
        .query_row(
            "SELECT rowid FROM memories WHERE id=?1",
            [candidate.id.to_string()],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    // Match seed_inbox_eval: an unconfirmed external-content row may already have postings.
    store
        .conn
        .execute(
            "INSERT INTO memories_fts (rowid,content) VALUES (?1,?2)",
            rusqlite::params![rowid, candidate.content],
        )
        .unwrap();
    assert!(
        store
            .confirm_inbox(
                candidate.id,
                &candidate.content,
                Some("Use teal calendar headings"),
                now,
            )
            .unwrap()
    );
    assert!(store.recall("plum").unwrap().is_empty());
    assert_eq!(store.recall("teal").unwrap()[0].id, candidate.id);
    store
        .conn
        .execute(
            "INSERT INTO memories_fts (memories_fts,rank) VALUES ('integrity-check',1)",
            [],
        )
        .unwrap();

    let dismiss = store
        .save_inbox_candidate(MemoryScope::Workspace, "Use amber weekly headings", now)
        .unwrap()
        .unwrap();
    let rowid = store
        .conn
        .query_row(
            "SELECT rowid FROM memories WHERE id=?1",
            [dismiss.id.to_string()],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    store
        .conn
        .execute(
            "INSERT INTO memories_fts (rowid,content) VALUES (?1,?2)",
            rusqlite::params![rowid, dismiss.content],
        )
        .unwrap();
    assert!(store.dismiss_inbox(dismiss.id, &dismiss.content).unwrap());
    assert!(store.recall("amber").unwrap().is_empty());
    store
        .conn
        .execute(
            "INSERT INTO memories_fts (memories_fts,rank) VALUES ('integrity-check',1)",
            [],
        )
        .unwrap();
}

#[cfg(feature = "offline-eval")]
#[test]
fn seeded_inbox_confirmation_and_dismissal_keep_fts_synchronized() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    store.seed_inbox_eval().unwrap();
    let seeded = store.list_inbox().unwrap().pop().unwrap();
    assert!(
        store
            .confirm_inbox(
                seeded.id,
                &seeded.content,
                Some("Use teal calendar headings"),
                now,
            )
            .unwrap()
    );
    assert!(store.recall("plum").unwrap().is_empty());
    assert_eq!(store.recall("teal").unwrap()[0].id, seeded.id);
    store
        .conn
        .execute(
            "INSERT INTO memories_fts (memories_fts,rank) VALUES ('integrity-check',1)",
            [],
        )
        .unwrap();

    store.seed_inbox_eval().unwrap();
    let seeded = store.list_inbox().unwrap().pop().unwrap();
    assert!(store.dismiss_inbox(seeded.id, &seeded.content).unwrap());
    store
        .conn
        .execute(
            "INSERT INTO memories_fts (memories_fts,rank) VALUES ('integrity-check',1)",
            [],
        )
        .unwrap();
}

#[test]
fn confirming_an_edited_duplicate_discards_the_candidate_without_duplicating_active_memory() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    let existing = store
        .remember(MemoryScope::Workspace, "Use teal calendar headings", now)
        .unwrap();
    let candidate = store
        .save_inbox_candidate(MemoryScope::Workspace, "Use plum calendar headings", now)
        .unwrap()
        .unwrap();

    assert!(
        store
            .confirm_inbox(
                candidate.id,
                &candidate.content,
                Some("Use teal calendar headings"),
                now,
            )
            .unwrap()
    );
    assert!(store.list_inbox().unwrap().is_empty());
    let active = store.list_active().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, existing.id);
    assert_eq!(store.recall("teal").unwrap().len(), 1);
}

#[test]
fn inbox_write_rolls_back_when_cancel_guard_changes_before_commit() {
    let fixture = Fixture::new();
    let mut store = fixture.open(&fixture.first);
    let checks = std::cell::Cell::new(0);
    let saved = store
        .save_inbox_candidate_guarded(
            MemoryScope::Workspace,
            "Must roll back after cancellation",
            OffsetDateTime::UNIX_EPOCH,
            || {
                let check = checks.get() + 1;
                checks.set(check);
                check < 3
            },
        )
        .unwrap();
    assert!(saved.is_none());
    assert!(store.list_inbox().unwrap().is_empty());
}

#[test]
fn inbox_rejects_sensitive_edits_and_has_a_separate_per_scope_limit() {
    let fixture = Fixture::new();
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut store = fixture.open(&fixture.first);
    let reserved = store
        .save_inbox_candidate(
            MemoryScope::Workspace,
            "Candidate reserved for confirmation",
            now,
        )
        .unwrap()
        .unwrap();
    assert!(matches!(
        store.save_inbox_candidate(
            MemoryScope::Workspace,
            "password: synthetic-inbox-secret",
            now
        ),
        Err(MemoryError::Sensitive)
    ));
    assert!(matches!(
        store.confirm_inbox(
            reserved.id,
            &reserved.content,
            Some("password: synthetic-edited-secret"),
            now
        ),
        Err(MemoryError::Sensitive)
    ));
    assert_eq!(
        store.list_inbox().unwrap().as_slice(),
        std::slice::from_ref(&reserved)
    );

    for index in 0..500 {
        store
            .remember(
                MemoryScope::Workspace,
                &format!("Active quota item {index}"),
                now,
            )
            .unwrap();
    }
    assert!(matches!(
        store.confirm_inbox(reserved.id, &reserved.content, None, now),
        Err(MemoryError::ScopeFull)
    ));
    assert_eq!(
        store.list_inbox().unwrap().as_slice(),
        std::slice::from_ref(&reserved)
    );
    for index in 0..499 {
        store
            .save_inbox_candidate(
                MemoryScope::Workspace,
                &format!("Inbox quota item {index}"),
                now,
            )
            .unwrap();
    }
    assert_eq!(store.list_inbox().unwrap().len(), 500);
    assert!(matches!(
        store.save_inbox_candidate(MemoryScope::Workspace, "Inbox quota overflow", now),
        Err(MemoryError::ScopeFull)
    ));
    let mut isolated = fixture.open(&fixture.second);
    for index in 0..MAX_INBOX_PER_SCOPE {
        isolated
            .save_inbox_candidate(
                MemoryScope::Workspace,
                &format!("Other workspace inbox item {index}"),
                now,
            )
            .unwrap();
    }
    assert!(matches!(
        isolated.save_inbox_candidate(MemoryScope::Workspace, "Other workspace overflow", now),
        Err(MemoryError::ScopeFull)
    ));
    assert_eq!(store.list_active().unwrap().len(), 500);
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT count(*) FROM memories WHERE status='inbox' AND scope=?1",
                [&store.workspace_scope],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        500
    );
}

struct BusyWaitRelease {
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl BusyWaitRelease {
    fn release(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

impl Drop for BusyWaitRelease {
    fn drop(&mut self) {
        self.release();
    }
}

fn install_virtual_busy_wait(
    store: &mut ExplicitMemory,
) -> (std::sync::mpsc::Receiver<()>, BusyWaitRelease) {
    let base = std::time::Instant::now();
    let elapsed = std::sync::Arc::new(std::sync::Mutex::new(std::time::Duration::ZERO));
    let clock = elapsed.clone();
    let sleeper = elapsed;
    let (busy_tx, busy_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let mut announced = false;
    super::super::busy::install_with(
        &mut store.conn,
        MEMORY_BUSY_TIMEOUT,
        move || base + *clock.lock().unwrap(),
        move |delay| {
            let virtual_elapsed = {
                let mut elapsed = sleeper.lock().unwrap();
                *elapsed += delay;
                *elapsed
            };
            if !announced && virtual_elapsed >= std::time::Duration::from_millis(40) {
                announced = true;
                busy_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("test releases the busy worker within five seconds");
            } else if announced {
                std::thread::yield_now();
            }
        },
    )
    .unwrap();
    (
        busy_rx,
        BusyWaitRelease {
            release: Some(release_tx),
        },
    )
}

#[test]
fn inbox_save_waits_for_a_short_concurrent_profile_write() {
    let fixture = Fixture::new();
    let mut contender = fixture.open(&fixture.first);
    let (busy_rx, mut release) = install_virtual_busy_wait(&mut contender);
    let (start_tx, start_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        start_rx.recv().unwrap();
        done_tx
            .send(contender.save_inbox_candidate(
                MemoryScope::Workspace,
                "Survives a short profile write lock",
                OffsetDateTime::UNIX_EPOCH,
            ))
            .unwrap();
    });
    let mut blocker = fixture.open(&fixture.first);
    let transaction = blocker
        .conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    start_tx.send(()).unwrap();
    busy_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("worker must hit SQLITE_BUSY and complete four virtual 10ms waits");
    assert!(matches!(
        done_rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    transaction.commit().unwrap();
    release.release();
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .is_some()
    );
    worker.join().unwrap();
}

#[test]
fn inbox_save_cancelled_while_waiting_for_profile_write_does_not_commit() {
    let fixture = Fixture::new();
    let mut contender = fixture.open(&fixture.first);
    let (busy_rx, mut release) = install_virtual_busy_wait(&mut contender);
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let (start_tx, start_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        start_rx.recv().unwrap();
        done_tx
            .send(contender.save_inbox_candidate_guarded(
                MemoryScope::Workspace,
                "Cancelled while waiting for the profile writer",
                OffsetDateTime::UNIX_EPOCH,
                || !worker_cancelled.load(std::sync::atomic::Ordering::SeqCst),
            ))
            .unwrap();
    });
    let mut blocker = fixture.open(&fixture.first);
    let transaction = blocker
        .conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    start_tx.send(()).unwrap();
    busy_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("worker must hit SQLITE_BUSY and complete four virtual 10ms waits");
    assert!(matches!(
        done_rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    let cancelled_at = std::time::Instant::now();
    cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
    transaction.commit().unwrap();
    release.release();
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert!(cancelled_at.elapsed() < std::time::Duration::from_secs(1));
    worker.join().unwrap();
    assert!(
        fixture
            .open(&fixture.first)
            .list_inbox()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn inbox_virtual_busy_wait_exhausts_the_unchanged_profile_budget() {
    let fixture = Fixture::new();
    let mut contender = fixture.open(&fixture.first);
    let base = std::time::Instant::now();
    let elapsed = std::sync::Arc::new(std::sync::Mutex::new(std::time::Duration::ZERO));
    let clock = elapsed.clone();
    let sleeper = elapsed.clone();
    super::super::busy::install_with(
        &mut contender.conn,
        MEMORY_BUSY_TIMEOUT,
        move || base + *clock.lock().unwrap(),
        move |delay| *sleeper.lock().unwrap() += delay,
    )
    .unwrap();
    let mut blocker = fixture.open(&fixture.first);
    let transaction = blocker
        .conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    assert!(matches!(
        contender.save_inbox_candidate(
            MemoryScope::Workspace,
            "Virtual retries still exhaust the profile writer budget",
            OffsetDateTime::UNIX_EPOCH,
        ),
        Err(MemoryError::Unavailable)
    ));
    assert_eq!(*elapsed.lock().unwrap(), MEMORY_BUSY_TIMEOUT);
    assert_eq!(MEMORY_BUSY_TIMEOUT, std::time::Duration::from_millis(250));
    transaction.commit().unwrap();
    assert!(contender.list_inbox().unwrap().is_empty());
}

#[test]
fn inbox_write_lock_wait_is_bounded_by_the_profile_timeout() {
    let fixture = Fixture::new();
    assert!(!sensitive_memory(
        "Ordinary bounded writer lock test content",
        &fixture.first
    ));
    let mut blocker = fixture.open(&fixture.first);
    let mut contender = fixture.open(&fixture.first);
    let transaction = blocker
        .conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    // Two connections contend on the same writer lock without timing thread startup.
    let started = std::time::Instant::now();
    let result = contender.save_inbox_candidate(
        MemoryScope::Workspace,
        "Writer lock should have a bounded wait",
        OffsetDateTime::UNIX_EPOCH,
    );
    let elapsed = started.elapsed();
    assert!(result.is_err());
    assert!(matches!(result, Err(MemoryError::Unavailable)));
    assert!(
        elapsed < std::time::Duration::from_millis(900),
        "elapsed: {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "elapsed: {elapsed:?}"
    );
    transaction.commit().unwrap();
    assert!(
        fixture
            .open(&fixture.first)
            .list_inbox()
            .unwrap()
            .is_empty()
    );
}
