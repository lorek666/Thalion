use super::*;

fn names(input: &[&str]) -> Vec<String> {
    input.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn private_directory_revalidates_order_version_and_local_policy() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let partition = mcp_account_partition("account-a").unwrap();
    let allowed = names(&["mail__calendar", "mail__inbox"]);
    let published = names(&["mail__calendar", "mail__inbox"]);
    assert!(McpPrivateDirectoryCache::open_read_only_at(&root).is_err());
    assert_eq!(root.read_dir().unwrap().count(), 0);
    let mut cache = McpPrivateDirectoryCache::open_at(&root).unwrap();
    assert_eq!(cache.load("mail", &partition, "1", &allowed).unwrap(), None);
    cache
        .save("mail", &partition, "1", &allowed, &published)
        .unwrap();
    assert!(
        cache
            .save(
                "mail",
                &partition,
                "1",
                &allowed,
                &names(&["mail__inbox", "mail__calendar"])
            )
            .is_err()
    );
    assert!(
        cache
            .save("mail", &partition, "1", &allowed, &names(&["mail__other"]))
            .is_err()
    );
    drop(cache);

    let cache = McpPrivateDirectoryCache::open_read_only_at(&root).unwrap();
    assert_eq!(
        cache.load("mail", &partition, "1", &allowed).unwrap(),
        Some(published)
    );
    assert_eq!(cache.load("mail", &partition, "2", &allowed).unwrap(), None);
    assert_eq!(
        cache.load("other", &partition, "1", &allowed).unwrap(),
        None
    );
    assert_eq!(
        cache
            .load("mail", &partition, "1", &names(&["mail__calendar"]))
            .unwrap(),
        None
    );
}

#[test]
fn private_directory_evicts_oldest_and_rejects_oversized_records() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let mut cache = McpPrivateDirectoryCache::open_at(&root).unwrap();
    for index in 0..=MAX_DIRECTORIES {
        let partition = format!("{index:064x}");
        cache.save("mail", &partition, "1", &[], &[]).unwrap();
    }
    assert_eq!(
        cache
            .load("mail", &format!("{:064x}", 0), "1", &[])
            .unwrap(),
        None
    );
    assert_eq!(
        cache
            .load("mail", &format!("{:064x}", 1), "1", &[])
            .unwrap(),
        Some(vec![])
    );
    cache
        .save("mail", &format!("{:064x}", 1), "1", &[], &[])
        .unwrap();
    cache
        .save(
            "mail",
            &format!("{:064x}", MAX_DIRECTORIES + 1),
            "1",
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(
        cache
            .load("mail", &format!("{:064x}", 1), "1", &[])
            .unwrap(),
        Some(vec![])
    );
    assert_eq!(
        cache
            .load("mail", &format!("{:064x}", 2), "1", &[])
            .unwrap(),
        None
    );

    let large: Vec<_> = (0..MAX_NAMES)
        .map(|index| format!("mail__{index:03}_{}", "x".repeat(80)))
        .collect();
    assert!(matches!(
        cache.save(
            "mail",
            &format!("{:064x}", MAX_DIRECTORIES + 1),
            "1",
            &large,
            &large
        ),
        Err(PrivateMcpDirectoryError::InvalidSnapshot)
    ));
}

#[test]
fn private_directory_accepts_the_full_qualified_label_and_rejects_unknown_names() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let service = "s".repeat(96);
    let label = format!("{service}__{}", "t".repeat(256));
    let partition = mcp_account_partition("account-a").unwrap();
    let mut cache = McpPrivateDirectoryCache::open_at(&root).unwrap();
    let labels = vec![label];
    cache
        .save(&service, &partition, "1", &labels, &labels)
        .unwrap();
    drop(cache);
    let cache = McpPrivateDirectoryCache::open_read_only_at(&root).unwrap();
    assert_eq!(
        cache.load(&service, &partition, "1", &labels).unwrap(),
        Some(labels)
    );
    assert_eq!(
        cache
            .load(&service, &partition, "1", &names(&["other"]))
            .unwrap(),
        None
    );
}

#[test]
fn private_directory_rejects_tampered_or_oversized_snapshots() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let partition = mcp_account_partition("account-a").unwrap();
    let allowed = names(&["mail__calendar", "mail__inbox"]);
    let mut cache = McpPrivateDirectoryCache::open_at(&root).unwrap();
    cache
        .save("mail", &partition, "1", &allowed, &allowed)
        .unwrap();
    assert_eq!(
        cache
            .conn
            .query_row("PRAGMA trusted_schema", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(
        cache
            .conn
            .execute("UPDATE private_mcp_directories SET names=X'00'", [])
            .is_err()
    );
    for invalid in [
        "not json".to_owned(),
        "[\"mail__inbox\",\"mail__calendar\"]".into(),
        "[\"mail__other\"]".into(),
        "[\"mail__inbox\",\"mail__inbox\"]".into(),
        format!("[\"{}\"]", "x".repeat(MAX_RECORD_BYTES)),
    ] {
        cache
            .conn
            .execute("UPDATE private_mcp_directories SET names=?1", [invalid])
            .unwrap();
        assert_eq!(cache.load("mail", &partition, "1", &allowed).unwrap(), None);
    }
    assert!(!root.join("mcp-public-directory-v1.db").exists());
    assert!(!root.join("thalion.db").exists());
    assert!(McpPrivateDirectoryCache::open_at(Path::new("relative-profile")).is_err());
}

#[cfg(unix)]
#[test]
fn private_directory_never_follows_a_database_symlink() {
    let fixture = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(fixture.path()).unwrap();
    let target = root.join("target.db");
    std::fs::write(&target, b"unchanged").unwrap();
    std::os::unix::fs::symlink(&target, root.join(FILE)).unwrap();
    assert!(McpPrivateDirectoryCache::open_at(&root).is_err());
    assert!(McpPrivateDirectoryCache::open_read_only_at(&root).is_err());
    assert_eq!(std::fs::read(target).unwrap(), b"unchanged");
}

#[test]
fn account_partition_uses_the_keyring_account_rules() {
    for invalid in [
        "",
        " account",
        "a b",
        "a/b",
        "a\\b",
        "a\u{2003}b",
        "a\n",
        &"x".repeat(257),
    ] {
        assert!(crate::store::validate_mcp_account(invalid).is_err());
        assert!(matches!(
            mcp_account_partition(invalid),
            Err(PrivateMcpDirectoryError::InvalidBinding)
        ));
    }
    for account in ["user@example.test", "本机账号", &"x".repeat(256)] {
        assert!(crate::store::validate_mcp_account(account).is_ok());
        assert_eq!(mcp_account_partition(account).unwrap().len(), 64);
    }
}
