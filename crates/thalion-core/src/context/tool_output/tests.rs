use std::fs;
use std::path::Path;

use super::{
    ARTIFACT_LIMIT_BYTES, ARTIFACT_STORE_THRESHOLD_BYTES, ArtifactReadError, ArtifactStore,
    INLINE_LIMIT_BYTES, grade_tool_result,
};
use crate::context::budget::TokenEstimator;
use crate::session::{Message, Part, Role};
use crate::tool::{ResultKind, ToolResult};

fn tool_result(content: &str) -> ToolResult {
    ToolResult {
        content: content.to_owned(),
        is_error: false,
        error_code: None,
        artifact_id: None,
    }
}

fn grade(
    store: &ArtifactStore,
    session_id: &str,
    tool_call_id: &str,
    content: &str,
    workspace: &Path,
) -> super::GradedToolResult {
    grade_tool_result(
        session_id,
        tool_call_id,
        tool_result(content),
        store,
        workspace,
    )
    .expect("grading should succeed")
}

fn tool_message(content: &str) -> Message {
    Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "call".to_owned(),
            content: content.to_owned(),
            is_error: false,
        }],
        interrupted: false,
    }
}

#[test]
fn exact_byte_thresholds_and_utf8_boundaries() {
    let store = ArtifactStore::default();
    let workspace = std::env::temp_dir();

    let small = "a".repeat(ARTIFACT_STORE_THRESHOLD_BYTES - 1);
    let inline = grade(&store, "session", "small", &small, &workspace);
    assert_eq!(inline.kind, ResultKind::Inline);
    assert_eq!(inline.result.content, small);
    assert_eq!(inline.bytes, (ARTIFACT_STORE_THRESHOLD_BYTES - 1) as u64);

    let at_threshold = "z".repeat(ARTIFACT_STORE_THRESHOLD_BYTES);
    let exact = grade(&store, "session", "threshold", &at_threshold, &workspace);
    assert_eq!(exact.kind, ResultKind::Inline);
    assert_eq!(exact.result.content, at_threshold);
    assert!(exact.result.artifact_id.is_none());
    let archived = grade(
        &store,
        "session",
        "above",
        &"z".repeat(ARTIFACT_STORE_THRESHOLD_BYTES + 1),
        &workspace,
    );
    assert!(archived.result.artifact_id.is_some());
    assert_eq!(
        archived.result.content.len(),
        ARTIFACT_STORE_THRESHOLD_BYTES + 1
    );

    let at_inline_limit = "b".repeat(INLINE_LIMIT_BYTES);
    let inline_at_limit = grade(
        &store,
        "session",
        "inline-limit",
        &at_inline_limit,
        &workspace,
    );
    assert_eq!(inline_at_limit.kind, ResultKind::Artifact);
    assert!(inline_at_limit.result.artifact_id.is_some());
    assert_eq!(inline_at_limit.result.content, at_inline_limit);

    let medium_chinese = "你文档中间内容仍完整可见。".repeat(300);
    let medium = grade(&store, "session", "medium", &medium_chinese, &workspace);
    assert!(medium_chinese.len() > 2_048);
    assert!(medium_chinese.len() < INLINE_LIMIT_BYTES);
    assert_eq!(medium.kind, ResultKind::Artifact);
    let medium_artifact_id = medium
        .result
        .artifact_id
        .as_deref()
        .expect("medium results should be recoverable");
    assert_eq!(medium.result.content, medium_chinese);
    assert_eq!(
        store
            .read("session", medium_artifact_id, 0, medium_chinese.len())
            .unwrap(),
        medium_chinese.as_bytes()
    );

    let at_artifact_limit = "c".repeat(ARTIFACT_LIMIT_BYTES);
    let at_limit = grade(
        &store,
        "session",
        "artifact-limit",
        &at_artifact_limit,
        &workspace,
    );
    assert_eq!(at_limit.kind, ResultKind::Artifact);
    assert!(at_limit.result.artifact_id.is_some());
    assert_eq!(at_limit.result.content, at_artifact_limit);

    let over_artifact_limit = "d".repeat(ARTIFACT_LIMIT_BYTES + 1);
    let stored = grade(
        &store,
        "session",
        "over-artifact-limit",
        &over_artifact_limit,
        &workspace,
    );
    assert_eq!(stored.kind, ResultKind::Artifact);
    assert!(stored.result.artifact_id.is_some());
    assert!(
        stored
            .result
            .content
            .contains(&format!("{} bytes", ARTIFACT_LIMIT_BYTES + 1))
    );
    assert_eq!(stored.bytes, stored.result.content.len() as u64);

    let multibyte = "你".repeat(INLINE_LIMIT_BYTES / "你".len() + 1_000);
    let stored = grade(&store, "session", "multibyte", &multibyte, &workspace);
    assert_eq!(stored.kind, ResultKind::Artifact);
    let id = stored
        .result
        .artifact_id
        .expect("large text should be recoverable");
    let first_page = store.read("session", &id, 0, 4_096).unwrap();
    assert!(!String::from_utf8(first_page).unwrap().contains('\u{fffd}'));
}

#[test]
fn artifact_id_and_path_map_back_to_the_tool_call() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = ArtifactStore::at(home.path());
    let content = "x".repeat(70_000);

    let stored = grade(&store, "session-1", "call-42", &content, workspace.path());
    let id = stored.result.artifact_id.clone().unwrap();
    let path = store
        .artifact_path_for_tool_call("session-1", "call-42")
        .expect("the tool call should map back to its artifact");

    assert!(path.starts_with(home.path().join("artifacts")));
    assert!(path.ends_with(format!("{id}.txt")));
    assert_eq!(fs::read(&path).unwrap(), content.as_bytes());
    assert!(
        store
            .artifact_path_for_tool_call("session-1", "another-call")
            .is_none()
    );
}

#[test]
fn artifacts_are_session_scoped_and_survive_restart() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let content = "x".repeat(70_000);
    let store = ArtifactStore::at(home.path());

    let stored = grade(&store, "session-1", "call-1", &content, workspace.path());
    let id = stored.result.artifact_id.unwrap();
    drop(store);

    let reopened = ArtifactStore::at(home.path());
    assert!(reopened.has_artifact("session-1"));
    assert!(!reopened.has_artifact("session-2"));
    assert_eq!(reopened.read("session-1", &id, 0, 4).unwrap(), b"xxxx");
    assert!(matches!(
        reopened.read("session-2", &id, 0, 4),
        Err(ArtifactReadError::NotFound)
    ));
}

#[test]
fn artifact_contents_are_redacted_before_disk_write() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = ArtifactStore::at(home.path());
    let content = format!(
        "sk-FAKE_T09\n/Users/alice/.ssh/id_ed25519\n{}",
        "x".repeat(70_000)
    );

    let stored = grade(
        &store,
        "session-1",
        "call-secret",
        &content,
        workspace.path(),
    );
    let id = stored.result.artifact_id.unwrap();
    let path = store
        .artifact_path_for_tool_call("session-1", "call-secret")
        .unwrap();
    let on_disk = fs::read_to_string(path).unwrap();

    assert!(!on_disk.contains("sk-FAKE_T09"));
    assert!(!on_disk.contains("/Users/alice/.ssh/id_ed25519"));
    assert!(on_disk.contains("[REDACTED]"));
    assert!(on_disk.contains("<ssh-path>"));

    let page = String::from_utf8(store.read("session-1", &id, 0, 256).unwrap()).unwrap();
    assert!(!page.contains("FAKE_T09"));
}

#[test]
fn artifact_ids_cannot_escape_the_session_directory() {
    let store = ArtifactStore::default();

    assert!(matches!(
        store.read("session-1", "../../etc/passwd", 0, 1),
        Err(ArtifactReadError::NotFound)
    ));
    assert!(matches!(
        store.read("session-1", "not-an-artifact", 0, 1),
        Err(ArtifactReadError::NotFound)
    ));
}

#[test]
fn budget_estimate_uses_the_graded_content() {
    let store = ArtifactStore::default();
    let workspace = std::env::temp_dir();
    let raw = "lorem ipsum ".repeat(6_000);
    let stored = grade(&store, "session", "budget", &raw, &workspace);
    assert_eq!(stored.kind, ResultKind::Artifact);

    let estimator = TokenEstimator::new();
    let raw_tokens = estimator.count_message(&tool_message(&raw));
    let graded_tokens = estimator.count_message(&tool_message(&stored.result.content));

    assert!(graded_tokens < raw_tokens);
    assert!(graded_tokens < 200);
}

#[test]
fn repeated_tool_call_cannot_publish_a_stale_artifact() {
    let home = tempfile::tempdir().unwrap();
    let store = ArtifactStore::at(home.path());
    let put = |text| store.store("session", "call", text, home.path());
    let id = put("first").unwrap();
    assert_eq!(put("first").unwrap(), id);
    assert!(
        put("different").is_err(),
        "conflicting output reported as stored"
    );
    assert_eq!(store.read("session", &id, 0, 10).unwrap(), b"first");
}
