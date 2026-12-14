use std::{path::Path, time::Duration};

use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use thalion_core::tool::{CancelToken, ToolErrorCode};

use super::*;

fn result(value: Value) -> CallToolResult {
    serde_json::from_value(value).expect("fixture must decode as an MCP tool result")
}

#[test]
fn server_error_returns_redacted_text_detail_to_the_caller() {
    let response = result(json!({
        "isError": true,
        "content": [{"type": "text", "text": "invalid input: expected a date; key sk-test-secret; file /etc/private.txt"}]
    }));

    let detail = match project_result(response, Path::new("/workspace")) {
        Outcome::RemoteError(detail) => detail,
        outcome => format!("unexpected projection: {outcome:?}"),
    };
    assert!(detail.contains("invalid input: expected a date"));
    assert!(!detail.contains("sk-test-secret"));
    assert!(!detail.contains("/etc/private.txt"));
}

#[test]
fn server_error_without_text_still_projects_an_error() {
    let response = result(json!({"isError": true, "content": []}));
    assert!(matches!(
        project_result(response, Path::new("/workspace")),
        Outcome::RemoteError(detail)
            if detail.contains("error without text details")
                && !detail.contains("empty successful response")
    ));
}

#[test]
fn server_error_detail_is_returned_as_an_error_for_the_agent() {
    let result = tool_result_from_outcome(Outcome::RemoteError("invalid date".to_owned()));
    assert!(result.is_error);
    assert_eq!(result.error_code, Some(ToolErrorCode::IoError));
    assert!(result.content.contains("mcp_server_error: invalid date"));
}

#[test]
fn structured_only_result_is_serialized_as_json_text() {
    let response = result(json!({
        "structuredContent": {"ok": true, "count": 3},
        "content": []
    }));

    assert!(matches!(
        project_result(response, Path::new("/workspace")),
        Outcome::Success(content)
            if content.contains("\"ok\":true") && content.contains("\"count\":3")
    ));
}

#[test]
fn text_result_does_not_repeat_accompanying_structured_content() {
    let response = result(json!({
        "structuredContent": {"ok": true, "count": 3},
        "content": [{"type": "text", "text": "visible result"}]
    }));

    assert!(matches!(
        project_result(response, Path::new("/workspace")),
        Outcome::Success(content)
            if content == "visible result"
                && !content.contains("Structured result")
                && !content.contains("\"count\":3")
    ));
}

#[test]
fn image_and_embedded_resource_only_results_get_safe_text_descriptions() {
    let response = result(json!({
        "content": [
            {"type": "image", "data": "Zml4dHVyZQ==", "mimeType": "image/png"},
            {"type": "resource", "resource": {
                "uri": "file:///private/fixture.txt",
                "mimeType": "text/plain",
                "text": "embedded body"
            }}
        ]
    }));

    assert!(matches!(
        project_result(response, Path::new("/workspace")),
        Outcome::Success(content)
            if content.contains("image content")
                && content.contains("embedded resource")
                && !content.contains("Zml4dHVyZQ==")
                && !content.contains("embedded body")
                && !content.contains("file:///private/fixture.txt")
    ));
}

#[test]
fn empty_result_is_a_success_with_a_text_projection() {
    let response = result(json!({"content": []}));
    assert!(matches!(
        project_result(response, Path::new("/workspace")),
        Outcome::Success(content) if content.contains("empty successful response")
    ));
}

#[tokio::test]
async fn same_service_calls_wait_for_the_active_call() {
    let (port, mut requests, _cleaned) = channel(Duration::from_secs(1));
    let first_cancel = CancelToken::new();
    let first_port = port.clone();
    let first = tokio::spawn(async move {
        first_port
            .invoke(
                CallToolRequestParams::new("first"),
                &first_cancel,
                Path::new("/workspace"),
            )
            .await
    });
    let first_call = requests.recv().await.expect("first call should be queued");

    let second_cancel = CancelToken::new();
    let second_port = port.clone();
    let second = tokio::spawn(async move {
        second_port
            .invoke(
                CallToolRequestParams::new("second"),
                &second_cancel,
                Path::new("/workspace"),
            )
            .await
    });
    tokio::task::yield_now().await;
    assert!(
        !second.is_finished(),
        "second call should wait for this service"
    );

    first_call
        .reply
        .send(Outcome::Success("first result".to_owned()))
        .expect("first caller is still waiting");
    assert_eq!(
        first.await.expect("first call task"),
        Outcome::Success("first result".into())
    );

    let second_call = tokio::time::timeout(Duration::from_secs(1), requests.recv())
        .await
        .expect("queued second call should reach the worker")
        .expect("second call should be queued");
    second_call
        .reply
        .send(Outcome::Success("second result".to_owned()))
        .expect("second caller is still waiting");
    assert_eq!(
        second.await.expect("second call task"),
        Outcome::Success("second result".into())
    );
}

#[tokio::test]
async fn time_limit_includes_waiting_for_the_service_queue() {
    let (port, mut requests, _cleaned) = channel(Duration::from_millis(20));
    let _active_call = port
        .active
        .clone()
        .acquire_owned()
        .await
        .expect("the fixture should reserve the service");

    let outcome = port
        .invoke(
            CallToolRequestParams::new("queued"),
            &CancelToken::new(),
            Path::new("/workspace"),
        )
        .await;
    assert_eq!(outcome, Outcome::Failure(ToolErrorCode::Timeout));
    assert!(
        requests.try_recv().is_err(),
        "timed-out call was never dispatched"
    );
}

#[test]
fn structured_result_json_is_not_interpreted_as_an_error() {
    let response = result(json!({
        "structuredContent": {"status": "failed", "reason": "validation"},
        "isError": false,
        "content": []
    }));
    assert!(matches!(
        project_result(response, Path::new("/workspace")),
        Outcome::Success(_)
    ));
}
