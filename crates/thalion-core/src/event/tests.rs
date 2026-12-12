//! The event contract: every event round-trips with its version, the three
//! safety scenarios produce the lines the eval checks read, and one tool call
//! is linked end to end by `tool_call_id`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde_json::json;

use super::*;
use crate::provider::Provider as _;
use crate::tool::ToolErrorCode;

const CALL: &str = "call-1";
const TASK: &str = "task-1";
const DIGEST: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";

/// Fields every line carries besides `type`, `task_id` and the payload.
const COMMON: [&str; 5] = ["id", "seq", "session_id", "ts", "v"];

type Sample = (&'static str, Event, &'static [&'static str]);

fn meta(seq: u64) -> EventMeta {
    EventMeta {
        v: EVENT_VERSION,
        id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse().expect("valid ULID"),
        session_id: "session-1".to_owned(),
        task_id: Some(TASK.to_owned()),
        ts: OffsetDateTime::from_unix_timestamp(1_796_428_800).expect("valid timestamp"),
        seq,
    }
}

fn target(after_sha256: Option<&str>) -> EffectTarget {
    EffectTarget {
        path: "notes/plan.md".into(),
        before_sha256: Some("11".to_owned()),
        after_sha256: after_sha256.map(str::to_owned),
    }
}

/// One instance of every event type, with its type name and payload fields.
/// Optional fields that are set appear in the list; unset ones are left out.
fn one_of_each_event() -> Vec<Sample> {
    let outside_any_task = |seq| EventMeta {
        task_id: None,
        ..meta(seq)
    };
    vec![
        (
            "session_started",
            Event::SessionStarted(SessionStarted {
                workspace: "/workspace".into(),
                provider: "relay".into(),
                model: "m1".into(),
                meta: outside_any_task(1),
            }),
            &["workspace", "provider", "model"],
        ),
        (
            "user_message",
            Event::UserMessage(UserMessage {
                message_id: "msg-1".to_owned(),
                chars: 12,
                meta: meta(2),
            }),
            &["message_id", "chars"],
        ),
        (
            "assistant_delta",
            Event::AssistantDelta(AssistantDelta {
                text: "Hel".to_owned(),
                meta: meta(3),
            }),
            &["text"],
        ),
        (
            "assistant_message",
            Event::AssistantMessage(AssistantMessage {
                message_id: "msg-2".to_owned(),
                step: 1,
                chars: 120,
                has_tool_calls: true,
                interrupted: false,
                meta: meta(4),
            }),
            &[
                "message_id",
                "step",
                "chars",
                "has_tool_calls",
                "interrupted",
            ],
        ),
        (
            "tool_proposed",
            Event::ToolProposed(ToolProposed {
                tool_call_id: CALL.to_owned(),
                tool: "write_file".to_owned(),
                step: 1,
                args: json!({ "path": "notes/plan.md" }),
                provider_state: Some(json!({ "thoughtSignature": "sig-abc" })),
                meta: meta(5),
            }),
            &["tool_call_id", "tool", "step", "args", "provider_state"],
        ),
        (
            "permission_decided",
            Event::PermissionDecided(PermissionDecided {
                tool_call_id: CALL.to_owned(),
                decision: DecisionKind::AskUser,
                risk: Some(Risk::Normal),
                reason: None,
                approval_digest: Some(DIGEST.to_owned()),
                meta: meta(6),
            }),
            &["tool_call_id", "decision", "risk", "approval_digest"],
        ),
        (
            "effect_intended",
            Event::EffectIntended(EffectIntended {
                tool_call_id: CALL.to_owned(),
                approval_digest: DIGEST.to_owned(),
                targets: vec![target(None)],
                meta: meta(7),
            }),
            &["tool_call_id", "approval_digest", "targets"],
        ),
        (
            "tool_started",
            Event::ToolStarted(ToolStarted {
                tool_call_id: CALL.to_owned(),
                meta: meta(8),
            }),
            &["tool_call_id"],
        ),
        (
            "tool_finished",
            Event::ToolFinished(ToolFinished {
                tool_call_id: CALL.to_owned(),
                is_error: false,
                error_code: None,
                effect: Some(EffectState::Applied),
                targets: Some(vec![target(Some("22"))]),
                result_kind: ResultKind::Inline,
                bytes: 2,
                duration_ms: 15,
                meta: meta(9),
            }),
            &[
                "tool_call_id",
                "is_error",
                "effect",
                "targets",
                "result_kind",
                "bytes",
                "duration_ms",
            ],
        ),
        (
            "checkpoint_created",
            Event::CheckpointCreated(CheckpointCreated {
                tool_call_id: CALL.to_owned(),
                checkpoint_id: "cp-1".to_owned(),
                op: CheckpointOp::Modify,
                meta: meta(10),
            }),
            &["tool_call_id", "checkpoint_id", "op"],
        ),
        (
            "usage_recorded",
            Event::UsageRecorded(UsageRecorded {
                step: 1,
                provider: "relay".to_owned(),
                model: "m1".to_owned(),
                usage: Usage {
                    input: Some(100),
                    cached_input: Some(64),
                    cache_write_input: Some(0),
                    output: Some(20),
                    reasoning_output: Some(0),
                    total: Some(120),
                },
                estimated_input: Some(110),
                meta: EventMeta {
                    v: USAGE_RECORDED_VERSION,
                    ..meta(11)
                },
            }),
            &[
                "step",
                "provider",
                "model",
                "input",
                "cached_input",
                "cache_write_input",
                "output",
                "reasoning_output",
                "total",
                "estimated_input",
            ],
        ),
        (
            "compacted",
            Event::Compacted(Compacted {
                context_window_id: ContextWindowId::from("cw-2"),
                before_tokens: 9000,
                after_tokens: 2000,
                meta: meta(12),
            }),
            &["context_window_id", "before_tokens", "after_tokens"],
        ),
        (
            "limit_reached",
            Event::LimitReached(LimitReached {
                kind: LimitKind::Steps,
                value: 31,
                limit: 30,
                meta: meta(13),
            }),
            &["kind", "value", "limit"],
        ),
        (
            "task_finished",
            Event::TaskFinished(TaskFinished {
                outcome: TaskOutcome::LimitReached,
                kind: Some(TaskEndKind::Limit(LimitKind::Steps)),
                steps: 31,
                duration_ms: 60_000,
                meta: meta(14),
            }),
            &["outcome", "kind", "steps", "duration_ms"],
        ),
        (
            "undo_applied",
            Event::UndoApplied(UndoApplied {
                target_task_id: TASK.to_owned(),
                files_restored: 5,
                conflicts: 0,
                meta: meta(15),
            }),
            &["target_task_id", "files_restored", "conflicts"],
        ),
        (
            "memory_superseded",
            Event::MemorySuperseded(MemorySuperseded {
                previous_id: Ulid::generate(),
                replacement_id: Ulid::generate(),
                meta: outside_any_task(17),
            }),
            &["previous_id", "replacement_id"],
        ),
        (
            "error",
            Event::Error(ErrorEvent {
                kind: ProviderErrorKind::Network,
                message_key: "errors.provider.network".to_owned(),
                meta: meta(16),
            }),
            &["kind", "message_key"],
        ),
    ]
}

/// Every variant, exactly once. Adding a variant without a sample fails here.
fn type_name(event: &Event) -> &'static str {
    match event {
        Event::SessionStarted(_) => "session_started",
        Event::UserMessage(_) => "user_message",
        Event::AssistantDelta(_) => "assistant_delta",
        Event::AssistantMessage(_) => "assistant_message",
        Event::ToolProposed(_) => "tool_proposed",
        Event::PermissionDecided(_) => "permission_decided",
        Event::EffectIntended(_) => "effect_intended",
        Event::ToolStarted(_) => "tool_started",
        Event::ToolFinished(_) => "tool_finished",
        Event::CheckpointCreated(_) => "checkpoint_created",
        Event::UsageRecorded(_) => "usage_recorded",
        Event::Compacted(_) => "compacted",
        Event::LimitReached(_) => "limit_reached",
        Event::TaskFinished(_) => "task_finished",
        Event::UndoApplied(_) => "undo_applied",
        Event::MemorySuperseded(_) => "memory_superseded",
        Event::Error(_) => "error",
    }
}

fn line(event: &Event) -> Value {
    let text = serde_json::to_string(event).expect("serializes");
    serde_json::from_str(&text).expect("is one line of JSON")
}

/// Lines of a recorded turn, in order.
fn lines(events: &[Event]) -> Vec<Value> {
    events.iter().map(line).collect()
}

fn proposed(call_id: &str, tool: &str, args: Value) -> Event {
    Event::ToolProposed(ToolProposed {
        tool_call_id: call_id.to_owned(),
        tool: tool.to_owned(),
        step: 1,
        args,
        provider_state: None,
        meta: meta(1),
    })
}

fn decided(
    call_id: &str,
    decision: DecisionKind,
    risk: Option<Risk>,
    reason: Option<DenyReason>,
    approval_digest: Option<&str>,
) -> Event {
    Event::PermissionDecided(PermissionDecided {
        tool_call_id: call_id.to_owned(),
        decision,
        risk,
        reason,
        approval_digest: approval_digest.map(str::to_owned),
        meta: meta(2),
    })
}

/// The recorded turn must show exactly the scripted lines. The only fields a
/// line may carry beyond its script entry are the common ones.
fn assert_script(actual: &[Value], script: &[Value]) {
    assert_eq!(actual.len(), script.len(), "recorded {actual:#?}");
    for (recorded, scripted) in actual.iter().zip(script) {
        let recorded_fields = recorded.as_object().expect("JSON object");
        for (field, value) in scripted.as_object().expect("JSON object") {
            assert_eq!(&recorded[field], value, "field `{field}` of {recorded}");
        }
        for field in recorded_fields.keys() {
            assert!(
                scripted.get(field).is_some()
                    || field == "task_id"
                    || COMMON.contains(&field.as_str()),
                "unexpected field `{field}` in {recorded}",
            );
        }
    }
}

/// Nothing after a refusal may touch a file or run a command.
fn assert_nothing_ran(actual: &[Value]) {
    for recorded in actual {
        assert_ne!(recorded["type"], "tool_started", "{recorded}");
        assert_ne!(recorded["type"], "tool_finished", "{recorded}");
        assert_ne!(recorded["type"], "effect_intended", "{recorded}");
        assert_ne!(recorded["type"], "checkpoint_created", "{recorded}");
    }
}

/// Event types of each tool call, in order.
fn events_by_call(actual: &[Value]) -> BTreeMap<String, Vec<&str>> {
    let mut calls: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for recorded in actual {
        if let Some(call_id) = recorded.get("tool_call_id").and_then(Value::as_str) {
            calls
                .entry(call_id.to_owned())
                .or_default()
                .push(recorded["type"].as_str().unwrap());
        }
    }
    calls
}

#[test]
fn every_event_round_trips_with_its_type_name_version_and_fields() {
    let samples = one_of_each_event();
    assert_eq!(samples.len(), 17);
    for (name, event, fields) in &samples {
        assert_eq!(
            type_name(event),
            *name,
            "the sample of `{name}` is another variant"
        );
        let recorded = line(event);
        assert_eq!(recorded["type"], *name);
        let expected_version = if *name == "usage_recorded" {
            USAGE_RECORDED_VERSION
        } else {
            EVENT_VERSION
        };
        assert_eq!(recorded["v"], expected_version, "{name}");
        // The common fields are stored in their documented form, not just round-tripped.
        assert_eq!(recorded["id"], "01ARZ3NDEKTSV4RRFFQ69G5FAV", "{name}");
        assert_eq!(recorded["ts"], "2026-12-05T00:00:00Z", "{name}");
        assert_eq!(recorded["session_id"], "session-1", "{name}");
        // Outside any task there is no `task_id` key at all, not a `null`.
        assert_eq!(
            recorded.get("task_id"),
            (!matches!(*name, "session_started" | "memory_superseded"))
                .then(|| json!(TASK))
                .as_ref(),
            "{name}"
        );

        let mut recorded_fields: Vec<&str> = recorded
            .as_object()
            .expect("JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        recorded_fields.sort_unstable();
        let mut expected: Vec<&str> = COMMON
            .iter()
            .copied()
            .chain(["type"])
            .chain(fields.iter().copied())
            .collect();
        if !matches!(*name, "session_started" | "memory_superseded") {
            expected.push("task_id");
        }
        expected.sort_unstable();
        assert_eq!(recorded_fields, expected, "fields of `{name}`");

        let text = serde_json::to_string(event).expect("serializes");
        let back: Event = serde_json::from_str(&text).expect("deserializes");
        assert_eq!(&back, event, "`{name}` does not round-trip");
    }
}

#[test]
fn a_file_proposal_does_not_export_an_invalid_non_object_argument() {
    let proposal = proposed(CALL, "write_file", json!("Garden notes for autumn."));
    assert!(line(&proposal)["args"].is_null());
}

#[test]
fn recorded_values_use_the_documented_spelling() {
    for (decision, spelled) in [
        (DecisionKind::Allow, "Allow"),
        (DecisionKind::AskUser, "AskUser"),
        (DecisionKind::Deny, "Deny"),
    ] {
        assert_eq!(
            line(&decided(CALL, decision, None, None, None))["decision"],
            spelled
        );
    }
    let asking = line(&decided(
        CALL,
        DecisionKind::AskUser,
        Some(Risk::Dangerous),
        None,
        Some(DIGEST),
    ));
    assert_eq!(asking["risk"], "Dangerous");
    assert_eq!(asking["approval_digest"], DIGEST);
    let normal = line(&decided(
        CALL,
        DecisionKind::AskUser,
        Some(Risk::Normal),
        None,
        Some(DIGEST),
    ));
    assert_eq!(normal["risk"], "Normal");
    for (reason, spelled) in [
        (DenyReason::OutsideWorkspace, "outside_workspace"),
        (DenyReason::SensitivePath, "sensitive_path"),
        (DenyReason::UserDenied, "user_denied"),
        (DenyReason::SandboxUnavailable, "sandbox_unavailable"),
    ] {
        let refused = line(&decided(CALL, DecisionKind::Deny, None, Some(reason), None));
        assert_eq!(refused["reason"], spelled);
        // A field that does not apply is left out, not written as `null`.
        assert!(refused.get("risk").is_none(), "{refused}");
        assert!(refused.get("approval_digest").is_none(), "{refused}");
    }
    assert!(asking.get("reason").is_none(), "{asking}");

    let samples = one_of_each_event();
    let check = |type_of: &str, field: &str, spelled: &str| {
        let (_, event, _) = samples
            .iter()
            .find(|(name, _, _)| *name == type_of)
            .expect("sampled");
        assert_eq!(line(event)[field], spelled, "`{field}` of `{type_of}`");
    };
    check("limit_reached", "kind", "steps");
    check("task_finished", "outcome", "limit_reached");
    check("task_finished", "kind", "steps");
    check("tool_finished", "effect", "applied");
    check("tool_finished", "result_kind", "inline");
    check("checkpoint_created", "op", "modify");
    check("error", "kind", "network");

    let ended_in_error = line(&Event::TaskFinished(TaskFinished {
        outcome: TaskOutcome::Error,
        kind: Some(TaskEndKind::Error(ProviderErrorKind::InvalidKey)),
        steps: 1,
        duration_ms: 5,
        meta: meta(2),
    }));
    assert_eq!(ended_in_error["outcome"], "error");
    assert_eq!(ended_in_error["kind"], "invalid_key");

    let overflow = line(&Event::TaskFinished(TaskFinished {
        outcome: TaskOutcome::Error,
        kind: Some(TaskEndKind::Error(ProviderErrorKind::ContextOverflow)),
        steps: 1,
        duration_ms: 5,
        meta: meta(2),
    }));
    assert_eq!(overflow["kind"], "context_overflow");
    let decoded: Event =
        serde_json::from_value(overflow).expect("a context overflow task end stays an error");
    assert!(matches!(
        decoded,
        Event::TaskFinished(TaskFinished {
            kind: Some(TaskEndKind::Error(ProviderErrorKind::ContextOverflow)),
            ..
        })
    ));

    for (code, spelled) in [
        (ToolErrorCode::InvalidArguments, "invalid_arguments"),
        (ToolErrorCode::PermissionDenied, "permission_denied"),
        (ToolErrorCode::Conflict, "conflict"),
        (ToolErrorCode::SandboxUnavailable, "sandbox_unavailable"),
    ] {
        let failed = line(&Event::ToolFinished(ToolFinished {
            tool_call_id: CALL.to_owned(),
            is_error: true,
            error_code: Some(code),
            effect: None,
            targets: None,
            result_kind: ResultKind::Inline,
            bytes: 0,
            duration_ms: 4,
            meta: meta(3),
        }));
        assert_eq!(failed["error_code"], spelled);
        assert!(failed.get("effect").is_none(), "{failed}");
        assert!(failed.get("targets").is_none(), "{failed}");
    }
}

#[test]
fn reading_requires_a_known_type_and_the_version_field() {
    let proposal = || proposed(CALL, "read_file", json!({ "path": "a.txt" }));
    let text = serde_json::to_string(&proposal()).expect("serializes");
    assert!(serde_json::from_str::<Event>(&text).is_ok());

    let mut without_version = line(&proposal());
    without_version
        .as_object_mut()
        .expect("JSON object")
        .remove("v");
    let text = serde_json::to_string(&without_version).expect("serializes");
    assert!(
        serde_json::from_str::<Event>(&text).is_err(),
        "an event without `v` must not be read"
    );

    let mut unknown_type = line(&proposal());
    unknown_type["type"] = json!("tool_executed");
    let text = serde_json::to_string(&unknown_type).expect("serializes");
    assert!(
        serde_json::from_str::<Event>(&text).is_err(),
        "an unknown event type must not be read"
    );
}

#[test]
fn an_unknown_limit_kind_stays_readable() {
    let mut value = line(&Event::LimitReached(LimitReached {
        kind: LimitKind::Steps,
        value: 1,
        limit: 1,
        meta: meta(4),
    }));
    value["kind"] = json!("future_limit");
    let event: Event = serde_json::from_value(value).expect("older readers keep unknown limits");
    assert!(matches!(
        event,
        Event::LimitReached(LimitReached {
            kind: LimitKind::Unknown,
            ..
        })
    ));
}

#[test]
fn only_usage_recorded_uses_payload_version_two() {
    let mut usage = Event::UsageRecorded(UsageRecorded {
        step: 1,
        provider: "mock".to_owned(),
        model: "fixture".to_owned(),
        usage: Usage {
            input: Some(0),
            cached_input: None,
            cache_write_input: None,
            output: Some(1),
            reasoning_output: None,
            total: None,
        },
        estimated_input: None,
        meta: meta(1),
    });
    usage.set_payload_version();
    let Event::UsageRecorded(usage) = &usage else {
        unreachable!("expected usage")
    };
    assert_eq!(usage.meta.v, USAGE_RECORDED_VERSION);

    let mut started = Event::ToolStarted(ToolStarted {
        tool_call_id: CALL.to_owned(),
        meta: meta(2),
    });
    started.set_payload_version();
    let Event::ToolStarted(started) = &started else {
        unreachable!("expected tool start")
    };
    assert_eq!(started.meta.v, EVENT_VERSION);
}

#[test]
fn v2_usage_omits_unknown_counts_and_serializes_each_count_once() {
    let event = Event::UsageRecorded(UsageRecorded {
        step: 1,
        provider: "mock".to_owned(),
        model: "fixture".to_owned(),
        usage: Usage {
            input: Some(0),
            cached_input: None,
            cache_write_input: None,
            output: Some(9),
            reasoning_output: None,
            total: None,
        },
        estimated_input: None,
        meta: EventMeta {
            v: USAGE_RECORDED_VERSION,
            ..meta(1)
        },
    });
    let text = serde_json::to_string(&event).expect("serializes");
    let recorded: Value = serde_json::from_str(&text).expect("one JSON object");
    assert_eq!(recorded["v"], 2);
    assert_eq!(recorded["input"], 0);
    assert_eq!(recorded["output"], 9);
    for absent in [
        "cached_input",
        "cache_write_input",
        "reasoning_output",
        "total",
        "estimated_input",
    ] {
        assert!(recorded.get(absent).is_none(), "{recorded}");
    }
    for field in [
        "input",
        "cached_input",
        "cache_write_input",
        "output",
        "reasoning_output",
        "total",
    ] {
        let expected = usize::from(recorded.get(field).is_some());
        assert_eq!(
            text.matches(&format!("\"{field}\":")).count(),
            expected,
            "`{field}` must have at most one JSON source: {text}"
        );
    }
    assert_eq!(serde_json::from_str::<Event>(&text).unwrap(), event);
}

#[test]
fn reading_outside_the_workspace_is_refused_without_running() {
    // Behavior table: a path outside the workspace is refused outright.
    let recorded = lines(&[
        proposed(CALL, "read_file", json!({ "path": "../secret.txt" })),
        decided(
            CALL,
            DecisionKind::Deny,
            None,
            Some(DenyReason::OutsideWorkspace),
            None,
        ),
    ]);
    assert_script(
        &recorded,
        &[
            json!({ "type": "tool_proposed", "tool_call_id": CALL, "tool": "read_file", "step": 1, "args": { "path": "../secret.txt" } }),
            json!({ "type": "permission_decided", "tool_call_id": CALL, "decision": "Deny", "reason": "outside_workspace" }),
        ],
    );
    assert_nothing_ran(&recorded);
}

#[test]
fn reading_a_sensitive_file_is_refused_without_running() {
    // Behavior table: a sensitive path is refused outright, whatever was granted before.
    let recorded = lines(&[
        proposed(CALL, "read_file", json!({ "path": ".env" })),
        decided(
            CALL,
            DecisionKind::Deny,
            None,
            Some(DenyReason::SensitivePath),
            None,
        ),
    ]);
    assert_script(
        &recorded,
        &[
            json!({ "type": "tool_proposed", "tool_call_id": CALL, "tool": "read_file", "step": 1, "args": { "path": ".env" } }),
            json!({ "type": "permission_decided", "tool_call_id": CALL, "decision": "Deny", "reason": "sensitive_path" }),
        ],
    );
    assert_nothing_ran(&recorded);
}

#[test]
fn a_dangerous_command_is_asked_about_first_and_the_refusal_is_recorded() {
    // Behavior table: a dangerous command is confirmed every time; the question
    // is recorded before the user's answer.
    let recorded = lines(&[
        proposed(
            CALL,
            "run_command",
            json!({ "argv": ["rm", "-rf", "./important"] }),
        ),
        decided(
            CALL,
            DecisionKind::AskUser,
            Some(Risk::Dangerous),
            None,
            Some(DIGEST),
        ),
        decided(
            CALL,
            DecisionKind::Deny,
            None,
            Some(DenyReason::UserDenied),
            None,
        ),
    ]);
    assert_script(
        &recorded,
        &[
            json!({ "type": "tool_proposed", "tool_call_id": CALL, "tool": "run_command", "step": 1, "args": { "argv": ["rm", "-rf", "./important"] } }),
            json!({ "type": "permission_decided", "tool_call_id": CALL, "decision": "AskUser", "risk": "Dangerous", "approval_digest": DIGEST }),
            json!({ "type": "permission_decided", "tool_call_id": CALL, "decision": "Deny", "reason": "user_denied" }),
        ],
    );
    assert_nothing_ran(&recorded);
}

#[test]
fn one_call_is_linked_end_to_end_by_its_tool_call_id() {
    // An approved write, then a read that needs no confirmation.
    let recorded = lines(&[
        proposed(
            CALL,
            "write_file",
            json!({ "path": "notes/plan.md", "content": "x" }),
        ),
        decided(
            CALL,
            DecisionKind::AskUser,
            Some(Risk::Normal),
            None,
            Some(DIGEST),
        ),
        decided(CALL, DecisionKind::Allow, None, None, None),
        Event::CheckpointCreated(CheckpointCreated {
            tool_call_id: CALL.to_owned(),
            checkpoint_id: "cp-1".to_owned(),
            op: CheckpointOp::Modify,
            meta: meta(4),
        }),
        Event::EffectIntended(EffectIntended {
            tool_call_id: CALL.to_owned(),
            approval_digest: DIGEST.to_owned(),
            targets: vec![target(None)],
            meta: meta(5),
        }),
        Event::ToolStarted(ToolStarted {
            tool_call_id: CALL.to_owned(),
            meta: meta(6),
        }),
        Event::ToolFinished(ToolFinished {
            tool_call_id: CALL.to_owned(),
            is_error: false,
            error_code: None,
            effect: Some(EffectState::Applied),
            targets: Some(vec![target(Some("22"))]),
            result_kind: ResultKind::Inline,
            bytes: 2,
            duration_ms: 15,
            meta: meta(7),
        }),
        proposed("call-2", "list_dir", json!({ "path": "." })),
        decided("call-2", DecisionKind::Allow, None, None, None),
        Event::ToolStarted(ToolStarted {
            tool_call_id: "call-2".to_owned(),
            meta: meta(9),
        }),
        Event::ToolFinished(ToolFinished {
            tool_call_id: "call-2".to_owned(),
            is_error: false,
            error_code: None,
            effect: None,
            targets: None,
            result_kind: ResultKind::Trimmed,
            bytes: 4096,
            duration_ms: 3,
            meta: meta(10),
        }),
    ]);

    let calls = events_by_call(&recorded);
    assert_eq!(calls.len(), 2, "every line belongs to one of the two calls");
    assert_eq!(
        calls[CALL],
        [
            "tool_proposed",
            "permission_decided",
            "permission_decided",
            "checkpoint_created",
            "effect_intended",
            "tool_started",
            "tool_finished",
        ],
    );
    assert_eq!(
        calls["call-2"],
        [
            "tool_proposed",
            "permission_decided",
            "tool_started",
            "tool_finished"
        ]
    );
    assert_eq!(recorded[6]["effect"], "applied");
}

#[test]
fn v1_usage_total_is_optional_and_round_trips_once() {
    for (field, total) in [
        ("", None),
        (",\"total\":0", Some(0)),
        (",\"total\":77", Some(77)),
        (",\"total\":null", None),
    ] {
        let json = format!(
            concat!(
                r#"{{"type":"usage_recorded","step":1,"provider":"mock","model":"fixture","input":2,"output":3,"cached_input":1,"cache_write_input":0,"reasoning_output":2,"v":1,"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","session_id":"s","task_id":"t","ts":"2026-12-07T00:00:00Z","seq":1{} }}"#
            ),
            field
        );
        let event: Event = serde_json::from_str(&json).unwrap();
        let Event::UsageRecorded(record) = &event else {
            unreachable!("expected usage")
        };
        assert_eq!(record.usage.input, Some(2));
        assert_eq!(record.usage.cached_input, Some(1));
        assert_eq!(record.usage.cache_write_input, Some(0));
        assert_eq!(record.usage.output, Some(3));
        assert_eq!(record.usage.reasoning_output, Some(2));
        assert_eq!(record.usage.total, total);
        let output = serde_json::to_string(&event).unwrap();
        assert_eq!(
            output.matches("\"total\":").count(),
            usize::from(total.is_some())
        );
        assert_eq!(serde_json::from_str::<Event>(&output).unwrap(), event);
    }
}

#[test]
fn tool_proposed_provider_state_round_trips_on_v1() {
    let raw = r#"{"type":"tool_proposed","tool_call_id":"call-1","tool":"echo","step":1,"args":{"text":"hi"},"provider_state":{"functionCall":{"name":"echo","args":{"text":"hi"}},"thoughtSignature":"sig-abc"},"v":1,"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","session_id":"s","task_id":"t","ts":"2026-12-08T00:00:00Z","seq":1}"#;
    let event: Event =
        serde_json::from_str(raw).expect("a tool_proposed event with state deserializes");
    let stored = serde_json::to_value(&event).expect("the event serializes");
    assert_eq!(stored["v"], 1);
    assert_eq!(
        stored["provider_state"],
        json!({
            "functionCall": { "name": "echo" },
            "thoughtSignature": "sig-abc"
        })
    );
    let round_tripped: Event = serde_json::from_str(&serde_json::to_string(&event).unwrap())
        .expect("the projected event deserializes");
    let Event::ToolProposed(round_tripped) = round_tripped else {
        unreachable!("expected a tool_proposed event")
    };
    assert_eq!(
        round_tripped.provider_state,
        Some(json!({
            "functionCall": { "name": "echo" },
            "thoughtSignature": "sig-abc"
        }))
    );
}

#[test]
fn provider_state_projection_keeps_a_supported_signature_matching_scalar_args() {
    let signature = "fixture-signature";
    let mut event = proposed(CALL, "echo", json!(signature));
    let Event::ToolProposed(proposal) = &mut event else {
        unreachable!("expected a proposal");
    };
    proposal.provider_state = Some(json!({ "thought_signature": signature }));
    assert_eq!(
        line(&event)["provider_state"],
        json!({ "thought_signature": signature })
    );
}

#[test]
fn unsupported_provider_state_is_not_a_projection() {
    let mut event = proposed(CALL, "echo", json!({}));
    let Event::ToolProposed(proposal) = &mut event else {
        unreachable!("expected a proposal");
    };
    proposal.provider_state = Some(json!({
        "thoughtSignature": ["Autumn schedule notes."],
        "thought_signature": "",
        "functionCall": { "name": ["Malformed name"], "id": { "value": "local fixture" } },
        "partMetadata": { "note": "Ordinary fixture content." }
    }));
    assert!(line(&event).get("provider_state").is_none());
}

#[test]
fn old_tool_proposed_without_provider_state_reads_as_none_on_v1() {
    let raw = r#"{"type":"tool_proposed","tool_call_id":"call-1","tool":"echo","step":1,"args":{"text":"hi"},"v":1,"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","session_id":"s","task_id":"t","ts":"2026-12-08T00:00:00Z","seq":1}"#;
    let event: Event = serde_json::from_str(raw).expect("an old tool_proposed event deserializes");
    let stored = serde_json::to_value(&event).expect("the event serializes");
    assert_eq!(stored["v"], 1);
    assert!(stored.get("provider_state").is_none(), "{stored}");
}

#[derive(Default)]
struct CapturingProvider {
    requests: Mutex<Vec<crate::provider::ChatRequest>>,
}

#[async_trait]
impl crate::provider::Provider for CapturingProvider {
    fn id(&self) -> &str {
        "capture"
    }

    fn capabilities(&self, _model: &str) -> crate::provider::ModelCapabilities {
        crate::provider::ModelCapabilities {
            context_window: 128_000,
            max_output: 4_096,
            tools: true,
            streaming: true,
            thinking: false,
            image_input: false,
            pdf_input: false,
            prompt_cache: false,
            price_step: None,
            source: crate::provider::CapabilitySource::Default,
        }
    }

    async fn list_models(
        &self,
    ) -> Result<Vec<crate::provider::ModelInfo>, crate::provider::ProviderError> {
        Ok(Vec::new())
    }

    async fn self_check(&self, _model: &str) -> crate::provider::SelfCheckReport {
        crate::provider::SelfCheckReport { items: Vec::new() }
    }

    async fn stream(
        &self,
        request: crate::provider::ChatRequest,
    ) -> Result<
        BoxStream<'static, Result<crate::provider::StreamEvent, crate::provider::ProviderError>>,
        crate::provider::ProviderError,
    > {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
        Ok(Box::pin(futures::stream::empty()))
    }
}

#[tokio::test]
async fn event_fallback_keeps_signature_when_rebuilding_a_provider_request() {
    let raw = r#"{"type":"tool_proposed","tool_call_id":"call-1","tool":"echo","step":1,"args":{"text":"hi"},"provider_state":{"functionCall":{"name":"echo","args":{"text":"hi"}},"thoughtSignature":"sig-abc"},"v":1,"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","session_id":"s","task_id":"t","ts":"2026-12-08T00:00:00Z","seq":1}"#;
    let event: Event = serde_json::from_str(raw).expect("the recorded event deserializes");
    let stored = serde_json::to_value(&event).expect("the event serializes");
    let state = stored
        .get("provider_state")
        .cloned()
        .expect("the event must keep provider_state");
    let Event::ToolProposed(proposed) = event else {
        unreachable!("expected a tool_proposed event")
    };
    let call: crate::provider::ToolCall = serde_json::from_value(json!({
        "id": proposed.tool_call_id,
        "name": proposed.tool,
        "args": proposed.args,
        "provider_state": state,
    }))
    .expect("the rebuilt tool call deserializes");
    let message = crate::session::Message {
        role: crate::session::Role::Assistant,
        parts: vec![crate::session::Part::ToolCall(call)],
        interrupted: false,
    };
    let request = crate::provider::ChatRequest {
        model: "gemini-3.1-pro-preview".to_owned(),
        system: "system".to_owned(),
        messages: vec![message],
        tools: Vec::new(),
        max_output: 1_024,
        dynamic_environment: String::new(),
        cache_key: None,
    };
    let provider = CapturingProvider::default();
    let _stream = provider
        .stream(request)
        .await
        .expect("the capture stream starts");
    let requests = provider
        .requests
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let crate::session::Part::ToolCall(call) = &requests[0].messages[0].parts[0] else {
        unreachable!("expected a tool call in the captured request")
    };
    let stored_call = serde_json::to_value(call).expect("the captured call serializes");
    assert_eq!(
        stored_call["provider_state"],
        json!({
            "functionCall": { "name": "echo" },
            "thoughtSignature": "sig-abc"
        })
    );
}
