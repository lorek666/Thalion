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
