use super::*;

fn physical_fixture_root(fixture: &tempfile::TempDir) -> std::path::PathBuf {
    dunce::canonicalize(fixture.path()).unwrap()
}

fn names(input: &[&str]) -> Vec<String> {
    input.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn public_directory_survives_reopen_without_crossing_server_version_or_local_policy() {
    let fixture = tempfile::tempdir().unwrap();
    let root = physical_fixture_root(&fixture);
    let allowed = names(&["scan", "lookup"]);
    let published = names(&["lookup", "scan"]);
    assert!(PublicMcpDirectoryCache::open_read_only_at(&root).is_err());
    assert_eq!(root.read_dir().unwrap().count(), 0);
    let mut cache = PublicMcpDirectoryCache::open_at(&root).unwrap();
    assert_eq!(cache.load("library", "1.2.3", &allowed).unwrap(), None);
    cache
        .save("library", "1.2.3", &allowed, &published)
        .unwrap();
    cache.save("catalog", "1.2.3", &allowed, &[]).unwrap();
    drop(cache);

    let cache = PublicMcpDirectoryCache::open_read_only_at(&root).unwrap();
    assert_eq!(
        cache.load("library", "1.2.3", &allowed).unwrap(),
        Some(published)
    );
    assert_eq!(cache.load("library", "1.2.4", &allowed).unwrap(), None);
    assert_eq!(cache.load("other", "1.2.3", &allowed).unwrap(), None);
    assert_eq!(
        cache.load("library", "1.2.3", &names(&["lookup"])).unwrap(),
        None
    );
    assert_eq!(
        cache.load("catalog", "1.2.3", &allowed).unwrap(),
        Some(vec![])
    );
    assert!(!root.join(super::super::DATABASE_FILE).exists());
}

#[test]
fn invalid_directory_data_never_replaces_the_latest_complete_snapshot() {
    let fixture = tempfile::tempdir().unwrap();
    let root = physical_fixture_root(&fixture);
    let allowed = names(&["scan", "lookup"]);
    let mut cache = PublicMcpDirectoryCache::open_at(&root).unwrap();
    cache
        .save("library", "2", &allowed, &names(&["scan"]))
        .unwrap();
    for rejected in [
        names(&["other"]),
        names(&["scan", "scan"]),
        names(&["scan", "lookup"]),
    ] {
        assert!(cache.save("library", "2", &allowed, &rejected).is_err());
    }
    assert_eq!(
        cache.load("library", "2", &allowed).unwrap(),
        Some(names(&["scan"]))
    );
    cache
        .conn
        .execute(
            "UPDATE public_mcp_directories SET names=?1",
            ["[\"other\"]"],
        )
        .unwrap();
    assert_eq!(cache.load("library", "2", &allowed).unwrap(), None);
    cache
        .conn
        .execute(
            "UPDATE public_mcp_directories SET names=?1",
            ["not a snapshot"],
        )
        .unwrap();
    assert_eq!(cache.load("library", "2", &allowed).unwrap(), None);
}

#[test]
fn cache_evicts_the_oldest_entries_and_refuses_oversized_records() {
    let fixture = tempfile::tempdir().unwrap();
    let root = physical_fixture_root(&fixture);
    let mut cache = PublicMcpDirectoryCache::open_at(&root).unwrap();
    for index in 0..=MAX_DIRECTORIES {
        cache
            .save(&format!("service{index}"), "1", &[], &[])
            .unwrap();
    }
    assert_eq!(cache.load("service0", "1", &[]).unwrap(), None);
    assert_eq!(cache.load("service1", "1", &[]).unwrap(), Some(vec![]));
    assert_eq!(cache.load("service128", "1", &[]).unwrap(), Some(vec![]));

    let long_names: Vec<_> = (0..MAX_NAMES)
        .map(|index| format!("{index:03}-{}", "a".repeat(90)))
        .collect();
    assert!(matches!(
        cache.save("large", "1", &long_names, &long_names),
        Err(PublicMcpDirectoryError::InvalidSnapshot)
    ));
    assert_eq!(cache.load("large", "1", &long_names).unwrap(), None);
}

#[test]
fn replacing_and_disabling_a_directory_invalidate_old_cache_entries() {
    let fixture = tempfile::tempdir().unwrap();
    let root = physical_fixture_root(&fixture);
    let allowed = names(&["lookup"]);
    let mut cache = PublicMcpDirectoryCache::open_at(&root).unwrap();
    cache.save("library", "1", &allowed, &allowed).unwrap();
    cache.save("library", "2", &allowed, &allowed).unwrap();
    assert_eq!(cache.load("library", "1", &allowed).unwrap(), None);
    assert_eq!(
        cache.load("library", "2", &allowed).unwrap(),
        Some(allowed.clone())
    );
    cache.save("catalog", "2", &allowed, &[]).unwrap();
    cache.remove("library").unwrap();
    cache.remove("library").unwrap();
    assert_eq!(cache.load("library", "2", &allowed).unwrap(), None);
    assert_eq!(cache.load("catalog", "2", &allowed).unwrap(), Some(vec![]));
}
