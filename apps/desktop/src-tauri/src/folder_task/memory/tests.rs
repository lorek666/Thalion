use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use thalion_tools::SelectedWorkspace;

struct Fixture {
    profile: tempfile::TempDir,
    folder: tempfile::TempDir,
    chat: Arc<FolderConversation>,
    enabled: Arc<AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        let profile = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let chat = Arc::new(FolderConversation::new(
            SelectedWorkspace::select(profile.path(), folder.path()).unwrap(),
        ));
        Self {
            profile,
            folder,
            chat,
            enabled: Arc::new(AtomicBool::new(true)),
        }
    }

    fn store(&self) -> ExplicitMemory {
        ExplicitMemory::open_at(self.profile.path(), self.folder.path()).unwrap()
    }

    fn candidate(&self, scope: MemoryScope, content: &str) -> MemoryEntry {
        self.store()
            .save_inbox_candidate(scope, content, SystemTime::now().into())
            .unwrap()
            .unwrap()
    }

    async fn read(&self) -> Result<MemoryInboxView, MemoryCommandError> {
        let enabled = self.enabled.clone();
        self.chat
            .read_memory_inbox(move || enabled.load(Ordering::Acquire))
            .await
    }

    async fn change(&self, change: MemoryInboxChange) -> Result<(), MemoryCommandError> {
        let enabled = self.enabled.clone();
        self.chat
            .change_memory_inbox(change, move |value| enabled.store(value, Ordering::Release))
            .await
    }
}

fn confirm(entry: &MemoryEntry, edited: Option<&str>) -> MemoryInboxChange {
    MemoryInboxChange::Confirm {
        id: entry.id.to_string(),
        expected: entry.content.clone(),
        edited: edited.map(str::to_owned),
    }
}

#[tokio::test]
async fn inbox_confirmation_edit_and_dismiss_use_real_memory_and_fts() {
    let fixture = Fixture::new();
    let first = fixture.candidate(MemoryScope::Workspace, "Use concise headings");
    let second = fixture.candidate(MemoryScope::Global, "Use green diagrams");
    let ignored = fixture.candidate(MemoryScope::Workspace, "Prefer oranges");
    let view = fixture.read().await.unwrap();
    assert!(view.auto_extract_enabled);
    assert_eq!(view.candidates.len(), 3);
    assert!(
        fixture
            .store()
            .recall("headings green oranges")
            .unwrap()
            .is_empty()
    );

    fixture.change(confirm(&first, None)).await.unwrap();
    fixture
        .change(confirm(&second, Some("Use purple diagrams")))
        .await
        .unwrap();
    fixture
        .change(MemoryInboxChange::Dismiss {
            id: ignored.id.to_string(),
            expected: ignored.content,
        })
        .await
        .unwrap();
    assert!(fixture.read().await.unwrap().candidates.is_empty());
    assert_eq!(fixture.store().recall("headings").unwrap(), vec![first]);
    assert_eq!(
        fixture.store().recall("purple").unwrap()[0].content,
        "Use purple diagrams"
    );
    assert!(fixture.store().recall("oranges").unwrap().is_empty());
    assert_eq!(fixture.chat.read_memories().await.unwrap().len(), 2);
}

#[tokio::test]
async fn inbox_is_scoped_and_stale_or_invalid_changes_do_not_mutate() {
    let fixture = Fixture::new();
    let private = fixture.candidate(MemoryScope::Workspace, "Prefer short reports");
    let global = fixture.candidate(MemoryScope::Global, "Prefer blue charts");
    let other_folder = tempfile::tempdir().unwrap();
    let other = Arc::new(FolderConversation::new(
        SelectedWorkspace::select(fixture.profile.path(), other_folder.path()).unwrap(),
    ));
    let other_rows = other.read_memory_inbox(|| true).await.unwrap().candidates;
    assert_eq!(other_rows, vec![global]);
    assert_eq!(
        other
            .change_memory_inbox(confirm(&private, None), |_| {})
            .await,
        Err(MemoryCommandError::Missing)
    );
    for id in ["invalid", "01ARZ3NDEKTSV4RRFFQ69G5FAV"] {
        assert_eq!(
            fixture
                .change(MemoryInboxChange::Dismiss {
                    id: id.into(),
                    expected: private.content.clone()
                })
                .await,
            Err(MemoryCommandError::Missing)
        );
    }
    assert_eq!(
        fixture
            .change(MemoryInboxChange::Confirm {
                id: private.id.to_string(),
                expected: "stale".into(),
                edited: None
            })
            .await,
        Err(MemoryCommandError::Missing)
    );
    assert_eq!(
        fixture
            .change(MemoryInboxChange::Dismiss {
                id: private.id.to_string(),
                expected: "stale".into()
            })
            .await,
        Err(MemoryCommandError::Missing)
    );
    assert_eq!(fixture.read().await.unwrap().candidates.len(), 2);
}

#[tokio::test]
async fn inbox_edit_validation_and_duplicate_active_confirmation_are_atomic() {
    let fixture = Fixture::new();
    let entry = fixture.candidate(MemoryScope::Workspace, "Prefer concise reports");
    for (text, error) in [
        (
            "password=synthetic-passphrase-value".to_owned(),
            MemoryCommandError::Sensitive,
        ),
        ("x".repeat(501), MemoryCommandError::InvalidContent),
        (" ".to_owned(), MemoryCommandError::InvalidContent),
    ] {
        assert_eq!(
            fixture.change(confirm(&entry, Some(&text))).await,
            Err(error)
        );
        assert_eq!(
            fixture.read().await.unwrap().candidates,
            vec![entry.clone()]
        );
    }
    fixture
        .store()
        .remember(
            MemoryScope::Workspace,
            "Already saved",
            SystemTime::now().into(),
        )
        .unwrap();
    fixture
        .change(confirm(&entry, Some("Already saved")))
        .await
        .unwrap();
    assert!(fixture.read().await.unwrap().candidates.is_empty());
    assert_eq!(fixture.chat.read_memories().await.unwrap().len(), 1);
    assert_eq!(
        fixture.change(confirm(&entry, None)).await,
        Err(MemoryCommandError::Missing)
    );
}

#[tokio::test]
async fn inbox_full_active_scope_preserves_the_candidate() {
    let fixture = Fixture::new();
    let entry = fixture.candidate(MemoryScope::Workspace, "Keep this candidate");
    let mut store = fixture.store();
    for index in 0..500 {
        store
            .remember(
                MemoryScope::Workspace,
                &format!("Saved preference {index}"),
                SystemTime::now().into(),
            )
            .unwrap();
    }
    drop(store);
    assert_eq!(
        fixture.change(confirm(&entry, None)).await,
        Err(MemoryCommandError::ScopeFull)
    );
    assert_eq!(fixture.read().await.unwrap().candidates, vec![entry]);
}

#[tokio::test]
async fn inbox_toggle_preserves_data_and_obeys_busy_closed_and_location_checks() {
    let fixture = Fixture::new();
    let entry = fixture.candidate(MemoryScope::Workspace, "Prefer short sentences");
    fixture
        .change(MemoryInboxChange::SetAutoExtract { enabled: false })
        .await
        .unwrap();
    assert!(!fixture.read().await.unwrap().auto_extract_enabled);
    assert_eq!(fixture.read().await.unwrap().candidates, vec![entry]);
    assert!(fixture.chat.read_memories().await.unwrap().is_empty());
    assert!(fixture.chat.pause_for_picker());
    assert_eq!(fixture.read().await.unwrap_err(), MemoryCommandError::Busy);
    assert_eq!(
        fixture
            .change(MemoryInboxChange::SetAutoExtract { enabled: true })
            .await,
        Err(MemoryCommandError::Busy)
    );
    assert!(!fixture.enabled.load(Ordering::Acquire));
    fixture.chat.resume_after_picker();
    fixture
        .change(MemoryInboxChange::SetAutoExtract { enabled: true })
        .await
        .unwrap();
    assert!(fixture.read().await.unwrap().auto_extract_enabled);
    let busy = fixture.chat.history.lock().await;
    assert_eq!(fixture.read().await.unwrap_err(), MemoryCommandError::Busy);
    drop(busy);
    fixture.chat.close();
    assert_eq!(
        fixture.read().await.unwrap_err(),
        MemoryCommandError::Changed
    );
    assert_eq!(
        fixture
            .change(MemoryInboxChange::SetAutoExtract { enabled: false })
            .await,
        Err(MemoryCommandError::Changed)
    );
    assert!(fixture.enabled.load(Ordering::Acquire));

    let moved = Fixture::new();
    let replacement = moved.folder.path().with_extension("moved");
    #[cfg(windows)]
    {
        let error = std::fs::rename(moved.folder.path(), &replacement).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(32));
        assert!(moved.read().await.is_ok());
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(moved.folder.path(), &replacement).unwrap();
        assert_eq!(moved.read().await.unwrap_err(), MemoryCommandError::Changed);
        assert_eq!(
            moved
                .change(MemoryInboxChange::SetAutoExtract { enabled: false })
                .await,
            Err(MemoryCommandError::Changed)
        );
        std::fs::rename(replacement, moved.folder.path()).unwrap();
    }
}

#[test]
fn inbox_payloads_reject_unknown_fields_and_view_contains_only_projected_data() {
    assert!(
        serde_json::from_value::<MemoryInboxChange>(
            serde_json::json!({"action":"set_auto_extract","enabled":false,"path":"unexpected"})
        )
        .is_err()
    );
    let fixture = Fixture::new();
    let entry = fixture.candidate(MemoryScope::Workspace, "Use plain language");
    let value = serde_json::to_value(MemoryInboxView {
        auto_extract_enabled: true,
        candidates: vec![entry],
    })
    .unwrap();
    assert_eq!(value.as_object().unwrap().len(), 2);
    assert_eq!(value["autoExtractEnabled"], true);
    assert_eq!(value["candidates"][0].as_object().unwrap().len(), 3);
    assert!(
        !value
            .to_string()
            .contains(&fixture.profile.path().display().to_string())
    );
    assert!(
        !value
            .to_string()
            .contains(&fixture.folder.path().display().to_string())
    );
}

#[tokio::test]
async fn inbox_toggle_does_not_open_or_depend_on_the_database() {
    let fixture = Fixture::new();
    let database = fixture
        .profile
        .path()
        .join(thalion_core::store::DATABASE_FILE);
    assert!(!database.exists());
    std::fs::create_dir(&database).unwrap();
    for enabled in [false, true] {
        fixture
            .change(MemoryInboxChange::SetAutoExtract { enabled })
            .await
            .unwrap();
        assert_eq!(fixture.enabled.load(Ordering::Acquire), enabled);
        assert!(database.is_dir());
    }
    assert_eq!(
        fixture.read().await.unwrap_err(),
        MemoryCommandError::Unavailable
    );
}
