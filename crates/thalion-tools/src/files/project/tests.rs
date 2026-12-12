use std::fs;

use super::*;

fn selected() -> (tempfile::TempDir, Dir) {
    let root = tempfile::tempdir().unwrap();
    let dir = Dir::open_ambient_dir(root.path(), cap_std::ambient_authority()).unwrap();
    (root, dir)
}

#[test]
fn project_memory_prefers_thalion_and_ignores_invalid_utf8() {
    let (root, dir) = selected();
    fs::write(root.path().join("AGENTS.md"), "fallback").unwrap();
    assert_eq!(read_project(&dir, root.path()).text, "fallback");
    fs::write(root.path().join("THALION.md"), "preferred").unwrap();
    assert_eq!(read_project(&dir, root.path()).text, "preferred");
    fs::write(root.path().join("THALION.md"), [0xff, 0xfe]).unwrap();
    assert_eq!(read_project(&dir, root.path()).text, "fallback");
}

#[test]
fn project_memory_is_bounded_before_it_enters_the_prefix() {
    let (root, dir) = selected();
    let path = root.path().join("THALION.md");
    fs::write(&path, "字".repeat(MAX_PROJECT_MEMORY_BYTES)).unwrap();
    let loaded = read_project(&dir, root.path());
    assert!(loaded.truncated);
    assert_eq!(loaded.text, "字".repeat(MAX_PROJECT_MEMORY_BYTES / 3));
    assert!(loaded.text.len() <= MAX_PROJECT_MEMORY_BYTES);
    assert!(loaded.text.is_char_boundary(loaded.text.len()));
    fs::write(&path, "a".repeat(MAX_PROJECT_MEMORY_BYTES)).unwrap();
    let exact = read_project(&dir, root.path());
    assert_eq!(exact.text.len(), MAX_PROJECT_MEMORY_BYTES);
    assert!(!exact.truncated);
}

#[test]
fn project_memory_skips_non_regular_files_links_and_sensitive_data() {
    let (root, dir) = selected();
    let path = root.path().join("THALION.md");
    fs::create_dir(&path).unwrap();
    assert!(read_project(&dir, root.path()).text.is_empty());
    fs::remove_dir(&path).unwrap();
    fs::write(&path, "password: synthetic-example").unwrap();
    assert!(read_project(&dir, root.path()).text.is_empty());
    fs::write(&path, "ordinary notes").unwrap();
    fs::hard_link(&path, root.path().join("notes.txt")).unwrap();
    assert!(read_project(&dir, root.path()).text.is_empty());
    #[cfg(unix)]
    {
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("notes.txt", &path).unwrap();
        assert!(read_project(&dir, root.path()).text.is_empty());
    }
}
