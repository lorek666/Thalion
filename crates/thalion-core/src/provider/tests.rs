//! Provider-neutral replay state must survive JSON without becoming an input
//! to approval or any other business rule.

use serde_json::{Value, json};

use super::*;

fn provider_state() -> Value {
    json!({
        "functionCall": { "name": "echo", "args": { "text": "hi" } },
        "thoughtSignature": "sig-abc"
    })
}

#[test]
fn provider_state_round_trips_as_arbitrary_json() {
    for state in [
        provider_state(),
        json!([1, "two", { "three": 3 }]),
        json!("opaque"),
        json!(42),
        json!(true),
    ] {
        let text = format!(
            r#"{{"id":"call-1","name":"echo","args":{{"text":"hi"}},"provider_state":{}}}"#,
            serde_json::to_string(&state).expect("state serializes")
        );
        let call: ToolCall =
            serde_json::from_str(&text).expect("a call with provider state deserializes");
        let serialized = serde_json::to_value(&call).expect("the call serializes");
        assert_eq!(serialized["provider_state"], state);
        assert_eq!(call.id, "call-1");
        assert_eq!(call.name, "echo");
        assert_eq!(call.args, json!({ "text": "hi" }));
    }
}

#[test]
fn missing_provider_state_reads_as_none_and_is_not_serialized() {
    let call: ToolCall = serde_json::from_str(r#"{"id":"call-1","name":"echo","args":{}}"#)
        .expect("an old call deserializes");
    let serialized = serde_json::to_value(&call).expect("the call serializes");
    assert!(
        serialized.get("provider_state").is_none(),
        "None must be omitted: {serialized}"
    );
}

#[test]
fn a_null_provider_state_reads_as_none() {
    let call: ToolCall =
        serde_json::from_str(r#"{"id":"call-1","name":"echo","args":{},"provider_state":null}"#)
            .expect("a null provider state deserializes");
    let serialized = serde_json::to_value(&call).expect("the call serializes");
    assert!(serialized.get("provider_state").is_none(), "{serialized}");
}
