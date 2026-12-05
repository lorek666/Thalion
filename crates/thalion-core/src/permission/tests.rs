//! `approval_digest` binds a user's approval to exactly one tool call.

use serde_json::json;
use sha2::{Digest, Sha256};

use super::*;

const SCHEMA: &str = "abababababababababababababababababababababababababababababababab";

fn digest(tool: &str, schema: &str, args: Value, paths: &[&str]) -> String {
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    approval_digest(tool, schema, &args, &paths)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(unix)]
#[test]
fn non_utf8_unix_paths_with_distinct_bytes_give_different_digests() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let first = PathBuf::from(OsString::from_vec(b"a\xFF".to_vec()));
    let second = PathBuf::from(OsString::from_vec(b"a\xFE".to_vec()));

    assert_ne!(
        approval_digest("tool", SCHEMA, &json!({}), &[first]),
        approval_digest("tool", SCHEMA, &json!({}), &[second]),
    );
}

#[cfg(windows)]
#[test]
fn windows_paths_with_distinct_unpaired_surrogates_give_different_digests() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let first = PathBuf::from(OsString::from_wide(&[b'a' as u16, 0xD800]));
    let second = PathBuf::from(OsString::from_wide(&[b'a' as u16, 0xD801]));

    assert_ne!(
        approval_digest("tool", SCHEMA, &json!({}), &[first]),
        approval_digest("tool", SCHEMA, &json!({}), &[second]),
    );
}

#[test]
fn the_same_call_gives_the_same_digest_whatever_the_key_order() {
    let first = digest(
        "write_file",
        SCHEMA,
        json!({ "path": "a.txt", "content": "hi", "moves": [{ "to": "b", "from": "a" }] }),
        &["/workspace/a.txt"],
    );
    let reordered = digest(
        "write_file",
        SCHEMA,
        json!({ "moves": [{ "from": "a", "to": "b" }], "content": "hi", "path": "a.txt" }),
        &["/workspace/a.txt"],
    );
    assert_eq!(first, reordered);
    assert_eq!(first.len(), 64);
    assert!(first.is_ascii());
    assert!(
        first
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase())
    );
}

#[test]
fn any_changed_argument_or_path_gives_a_different_digest() {
    let base = digest(
        "write_file",
        SCHEMA,
        json!({ "path": "a.txt", "content": "hi" }),
        &["/workspace/a.txt"],
    );
    let others = [
        (
            "another content",
            digest(
                "write_file",
                SCHEMA,
                json!({ "path": "a.txt", "content": "ho" }),
                &["/workspace/a.txt"],
            ),
        ),
        (
            "an added argument",
            digest(
                "write_file",
                SCHEMA,
                json!({ "path": "a.txt", "content": "hi", "extra": 1 }),
                &["/workspace/a.txt"],
            ),
        ),
        (
            "another path argument",
            digest(
                "write_file",
                SCHEMA,
                json!({ "path": "b.txt", "content": "hi" }),
                &["/workspace/b.txt"],
            ),
        ),
        (
            "another target path",
            digest(
                "write_file",
                SCHEMA,
                json!({ "path": "a.txt", "content": "hi" }),
                &["/workspace/b.txt"],
            ),
        ),
        (
            "an extra target path",
            digest(
                "write_file",
                SCHEMA,
                json!({ "path": "a.txt", "content": "hi" }),
                &["/workspace/a.txt", "/workspace/b.txt"],
            ),
        ),
        (
            "another tool",
            digest(
                "edit_file",
                SCHEMA,
                json!({ "path": "a.txt", "content": "hi" }),
                &["/workspace/a.txt"],
            ),
        ),
        (
            "another schema",
            digest(
                "write_file",
                &SCHEMA.replace('a', "c"),
                json!({ "path": "a.txt", "content": "hi" }),
                &["/workspace/a.txt"],
            ),
        ),
    ];
    let digests: Vec<String> = others.iter().map(|(_, other)| other.clone()).collect();
    for (what, other) in &others {
        assert_ne!(
            &base, other,
            "a change of {what} must give a different digest"
        );
    }
    for (index, other) in digests.iter().enumerate() {
        assert!(
            !digests[..index].contains(other),
            "cases must differ from each other"
        );
    }
}

#[test]
fn the_digest_is_sha256_of_the_canonical_json() {
    // Canonical JSON: compact, object keys sorted, and paths encoded by platform.
    #[cfg(unix)]
    let canonical = format!(
        "{{\"args\":{{\"content\":\"hi\",\"path\":\"a.txt\"}},\"paths\":[{{\"encoding\":\"unix-bytes\",\"length\":16,\"value\":\"2f776f726b73706163652f612e747874\"}}],\"schema_sha256\":\"{SCHEMA}\",\"tool\":\"write_file\"}}"
    );
    #[cfg(windows)]
    let canonical = format!(
        "{{\"args\":{{\"content\":\"hi\",\"path\":\"a.txt\"}},\"paths\":[{{\"encoding\":\"windows-utf16\",\"length\":16,\"value\":\"002f0077006f0072006b00730070006100630065002f0061002e007400780074\"}}],\"schema_sha256\":\"{SCHEMA}\",\"tool\":\"write_file\"}}"
    );
    let expected = hex(&Sha256::digest(canonical.as_bytes()));
    assert_eq!(
        digest(
            "write_file",
            SCHEMA,
            json!({ "path": "a.txt", "content": "hi" }),
            &["/workspace/a.txt"]
        ),
        expected
    );
}

#[test]
fn special_characters_and_numbers_keep_their_exact_meaning() {
    // Strings that JSON has to escape, and numbers with different spellings.
    let quoted = digest(
        "write_file",
        SCHEMA,
        json!({ "content": "a\"b\\c\nd\u{1}" }),
        &[],
    );
    let same = digest(
        "write_file",
        SCHEMA,
        json!({ "content": "a\"b\\c\nd\u{1}" }),
        &[],
    );
    assert_eq!(quoted, same);
    let integer = digest("write_file", SCHEMA, json!({ "limit": 10 }), &[]);
    let decimal = digest("write_file", SCHEMA, json!({ "limit": 10.0 }), &[]);
    assert_ne!(integer, decimal);
    // "ab" and "a\u0062" are the same string, so they must give the same digest.
    assert_eq!(
        digest("t", SCHEMA, json!({ "s": "ab" }), &[]),
        digest("t", SCHEMA, json!({ "s": "a\u{0062}" }), &[])
    );
}
