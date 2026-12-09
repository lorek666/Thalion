//! The conversation history is data that gets stored, so it must round-trip.

use serde_json::json;

use super::*;

#[test]
fn the_history_round_trips_through_json() {
    let history = vec![
        Message {
            role: Role::User,
            parts: vec![Part::Text("sort these by type".to_owned())],
            interrupted: false,
        },
        Message {
            role: Role::Assistant,
            parts: vec![
                Part::Text("Moving them now.".to_owned()),
                Part::ToolCall(ToolCall {
                    id: "call-1".to_owned(),
                    name: "move_files".to_owned(),
                    args: json!({ "moves": [{ "from": "a.jpg", "to": "jpg/a.jpg" }], "on_conflict": "skip" }),
                    provider_state: None,
                }),
            ],
            interrupted: false,
        },
        Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                tool_call_id: "call-1".to_owned(),
                content: "moved 1".to_owned(),
                is_error: false,
            }],
            interrupted: false,
        },
        // Cut off by the user: kept, and marked as incomplete.
        Message {
            role: Role::Assistant,
            parts: vec![Part::Text("Half an ans".to_owned())],
            interrupted: true,
        },
    ];
    let text = serde_json::to_string(&history).expect("serializes");
    let back: Vec<Message> = serde_json::from_str(&text).expect("deserializes");
    assert_eq!(back, history);
}

#[test]
fn provider_state_survives_a_message_round_trip() {
    let raw = r#"[{"role":"assistant","parts":[{"tool_call":{"id":"call-1","name":"echo","args":{"text":"hi"},"provider_state":{"functionCall":{"name":"echo","args":{"text":"hi"}},"thoughtSignature":"sig-abc"}}}],"interrupted":false}]"#;
    let history: Vec<Message> =
        serde_json::from_str(raw).expect("an old message with state deserializes");
    let text = serde_json::to_string(&history).expect("serializes");
    let stored: serde_json::Value = serde_json::from_str(&text).expect("one JSON value");
    assert_eq!(
        stored[0]["parts"][0]["tool_call"]["provider_state"],
        json!({
            "functionCall": { "name": "echo", "args": { "text": "hi" } },
            "thoughtSignature": "sig-abc"
        })
    );
    let back: Vec<Message> = serde_json::from_str(&text).expect("deserializes");
    assert_eq!(back, history);
}

#[test]
fn provider_state_message_round_trip_keeps_the_complete_raw_part() {
    let body = "complete-private-file-body-61e85a";
    let signature = "signature-exact-cf2381";
    let history = vec![Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(ToolCall {
            id: "call-1".to_owned(),
            name: "write_file".to_owned(),
            args: json!({ "path": "notes.txt", "content": body }),
            provider_state: Some(json!({
                "functionCall": {
                    "name": "write_file",
                    "args": { "path": "notes.txt", "content": body }
                },
                "thoughtSignature": signature
            })),
        })],
        interrupted: false,
    }];

    let encoded = serde_json::to_string(&history).expect("message history serializes");
    assert!(encoded.contains(body));
    assert!(encoded.contains(signature));
    let decoded: Vec<Message> = serde_json::from_str(&encoded).expect("history deserializes");
    assert_eq!(decoded, history);
}

#[test]
fn old_messages_without_provider_state_read_as_none() {
    let raw = r#"[{"role":"assistant","parts":[{"tool_call":{"id":"call-1","name":"echo","args":{}}}],"interrupted":false}]"#;
    let history: Vec<Message> = serde_json::from_str(raw).expect("an old message deserializes");
    let text = serde_json::to_string(&history).expect("serializes");
    assert!(
        !text.contains("provider_state"),
        "None must be omitted: {text}"
    );
}

#[test]
fn context_window_ids_are_stable_ulid_strings() {
    let first = ContextWindowId::new();
    let second = ContextWindowId::new();
    assert_ne!(first, second);
    assert_eq!(first.as_str().len(), 26);
    assert!(
        first
            .as_str()
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
    );

    let encoded = serde_json::to_string(&first).expect("a window id serializes");
    assert_eq!(encoded, format!("\"{}\"", first.as_str()));
    let decoded: ContextWindowId =
        serde_json::from_str(&encoded).expect("a window id deserializes");
    assert_eq!(decoded, first);

    let legacy = ContextWindowId::from("cw-2");
    assert_eq!(legacy.as_str(), "cw-2");
    assert_eq!(legacy.to_string(), "cw-2");
}

#[test]
fn new_and_unknown_limit_kinds_remain_readable() {
    let exhausted: LimitKind =
        serde_json::from_value(json!("compaction_exhausted")).expect("a known limit deserializes");
    assert_eq!(exhausted, LimitKind::CompactionExhausted);
    assert_eq!(
        serde_json::to_value(exhausted).expect("a known limit serializes"),
        json!("compaction_exhausted")
    );

    let future: LimitKind =
        serde_json::from_value(json!("future_limit")).expect("an unknown limit stays readable");
    assert_eq!(future, LimitKind::Unknown);

    let end: TaskEndKind = serde_json::from_value(json!("compaction_exhausted"))
        .expect("the task end kind uses the same limit value");
    assert_eq!(end, TaskEndKind::Limit(LimitKind::CompactionExhausted));
    assert_eq!(
        serde_json::from_value::<TaskEndKind>(json!("network"))
            .expect("known provider errors stay errors"),
        TaskEndKind::Error(ProviderErrorKind::Network)
    );
    assert_eq!(
        serde_json::from_value::<TaskEndKind>(json!("steps")).expect("limits stay limits"),
        TaskEndKind::Limit(LimitKind::Steps)
    );
    assert_eq!(
        serde_json::from_value::<TaskEndKind>(json!("future_limit"))
            .expect("unknown limits stay readable"),
        TaskEndKind::Limit(LimitKind::Unknown)
    );
}

#[test]
fn t18_scoped_session_id_preserves_timestamp_and_requires_the_exact_writer_scope() {
    let nonce = Ulid::from_parts(1_234_567, 987_654).to_string();
    let other_nonce = Ulid::from_parts(1_234_567, 987_655).to_string();
    let a = "7".repeat(64);
    let b = "8".repeat(64);
    let id = cli_scoped_session_id(&a, &nonce).unwrap();
    assert_eq!(Ulid::from_string(&id).unwrap().timestamp_ms(), 1_234_567);
    assert_eq!(
        cli_scoped_session_id(&a, &nonce).as_deref(),
        Some(id.as_str())
    );
    assert_ne!(
        cli_scoped_session_id(&a, &other_nonce).as_deref(),
        Some(id.as_str())
    );
    assert_ne!(
        cli_scoped_session_id(&b, &nonce).as_deref(),
        Some(id.as_str())
    );
    assert_ne!(id, nonce);
    assert!(cli_scoped_session_id(&a, "unproven-previous-id").is_none());
    assert!(cli_scoped_session_id(&"Q".repeat(64), &nonce).is_none());
}
