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
