use super::*;
use crate::{
    provider::{CacheInputAccounting, Usage},
    telemetry::TraceSpan,
};
use time::OffsetDateTime;
use ulid::Ulid;

fn committed(type_: &str, extra: Value, marker: &str, v: u32) -> Event {
    let mut row = json!({"id":"00000000000000000000000001","session_id":format!("test-{marker}"),
        "task_id":format!("task-{marker}"),"seq":1,"ts":"2026-01-01T00:00:00Z","type":type_,"v":v});
    row.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(row).unwrap()
}
fn from_native(marker: &str) -> Vec<u8> {
    let start = committed(
        "session_started",
        json!({"workspace":format!("/fixture/{marker}"),
        "provider":marker,"model":marker}),
        marker,
        1,
    );
    let effort = committed(
        "tool_proposed",
        json!({"tool":marker,"tool_call_id":marker,"step":1,
        "args":{"body":marker},"provider_state":{"thoughtSignature":marker} }),
        marker,
        1,
    );
    let failed = committed(
        "error",
        json!({"kind":"timeout","message_key":marker}),
        marker,
        1,
    );
    let observed = [start, effort, failed];
    let events = observed
        .iter()
        .filter_map(|e| DiagnosticEvent::from_observed_event(e).unwrap())
        .collect::<Vec<_>>();
    let recent = observed
        .iter()
        .filter_map(|e| DiagnosticIssue::from_observed_event(e).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 2);
    assert_eq!(recent, &[DiagnosticIssue::Timeout]);
    let archive = DiagnosticArchive::build(DiagnosticSnapshot {
        events: Some(&events),
        recent_errors: Some(&recent),
        ..Default::default()
    })
    .unwrap();
    archive.0
}
#[test]
fn already_scoped_typed_native_events_drop_all_unapproved_values() {
    let original = from_native("base");
    for variant in 0..32 {
        let marker = format!("synthetic-private-{variant}-sk-test-FAKE");
        let candidate = from_native(&marker);
        assert_eq!(candidate, original);
        assert!(
            !candidate
                .windows(marker.len())
                .any(|s| s == marker.as_bytes())
        );
    }
    assert_eq!(
        checked_json(json!({"unexpected":"sk-test-FAKE"})),
        Err(DiagnosticError::ArchiveFailed)
    );
}
#[test]
fn unknown_native_version_never_becomes_an_ordinary_empty_observation() {
    let v3 = committed(
        "error",
        json!({"kind":"timeout","message_key":"fixture"}),
        "fake",
        3,
    );
    assert_eq!(
        DiagnosticEvent::from_observed_event(&v3).err(),
        Some(DiagnosticError::InvalidSnapshot)
    );
    assert_eq!(
        DiagnosticIssue::from_observed_event(&v3),
        Err(DiagnosticError::InvalidSnapshot)
    );
    let usage = committed(
        "usage_recorded",
        json!({"step":1,"provider":"fake","model":"fake"}),
        "fake",
        2,
    );
    assert!(
        DiagnosticEvent::from_observed_event(&usage)
            .unwrap()
            .is_none()
    );
    let item = committed(
        "assistant_delta",
        json!({"text":"synthetic only"}),
        "fake",
        1,
    );
    assert!(
        DiagnosticEvent::from_observed_event(&item)
            .unwrap()
            .is_none()
    );
}
#[test]
fn current_task_telemetry_projection_is_bounded_in_input_order_and_drops_all_labels() {
    let make = |i| {
        let kind = match i {
            2 | 129 => TraceKind::Tool {
                name: Some("synthetic-unused-name".into()),
            },
            _ => TraceKind::Model {
                usage: Usage::default(),
                cache_accounting: CacheInputAccounting::Unknown,
            },
        };
        TraceSpan {
            id: Ulid::from_parts(i, 0),
            parent_id: None,
            start: OffsetDateTime::UNIX_EPOCH,
            end: OffsetDateTime::UNIX_EPOCH,
            status: if i == 129 {
                TraceStatus::Cancelled
            } else {
                TraceStatus::Success
            },
            error_kind: None,
            kind,
        }
    };
    let telemetry = TaskTelemetry {
        spans: (0..130).map(make).collect(),
        ..Default::default()
    };
    let seen = DiagnosticCall::from_recent_telemetry(&telemetry);
    assert_eq!(seen.len(), 128);
    assert_eq!(
        seen.first(),
        Some(&DiagnosticCall::Tool(DiagnosticStatus::Success))
    );
    assert_eq!(
        seen.last(),
        Some(&DiagnosticCall::Tool(DiagnosticStatus::Cancelled))
    );
    assert_eq!(seen[1], DiagnosticCall::Model(DiagnosticStatus::Success));
}

fn archive_file(archive: &DiagnosticArchive, name: &str) -> Value {
    let mut zip = zip::ZipArchive::new(Cursor::new(&archive.0)).unwrap();
    serde_json::from_reader(zip.by_name(name).unwrap()).unwrap()
}

#[test]
fn native_observations_keep_bounded_session_events_and_the_latest_eight_known_errors() {
    let mut session = DiagnosticObservations::new("test-current".into());
    let empty = session.build(None).unwrap();
    assert_eq!(
        archive_file(&empty, "events.json")["signals"]["reported_errors"],
        "not_observed"
    );
    assert_eq!(
        archive_file(&empty, "trace.json")["coverage"],
        "unavailable"
    );

    for seq in 1..=140 {
        let (kind, data) = match seq {
            1 => (
                "session_started",
                json!({"workspace":"/synthetic","provider":"private","model":"private"}),
            ),
            2..=12 => ("error", json!({"kind":"timeout","message_key":"early"})),
            13..=20 => ("error", json!({"kind":"network","message_key":"late"})),
            _ => ("assistant_delta", json!({"text":"private synthetic text"})),
        };
        let mut event = committed(kind, data, "current", EVENT_VERSION);
        event.meta_mut().seq = seq;
        session.observe(&event);
    }
    let archive = session.build(None).unwrap();
    assert_eq!(
        archive_file(&archive, "events.json")["signals"]["starts"],
        "one"
    );
    let errors = archive_file(&archive, "recent-errors.json");
    assert_eq!(errors["signals"]["timeout"], "not_observed");
    assert_eq!(errors["signals"]["connection"], "many");

    for seq in 141..=280 {
        let mut event = committed(
            "error",
            json!({"kind":"network","message_key":"private synthetic key"}),
            "current",
            EVENT_VERSION,
        );
        event.meta_mut().seq = seq;
        session.observe(&event);
    }

    let archive = session.build(None).unwrap();
    let events = archive_file(&archive, "events.json");
    let errors = archive_file(&archive, "recent-errors.json");
    assert_eq!(events["signals"]["starts"], "not_observed");
    assert_eq!(events["signals"]["reported_errors"], "many");
    assert_eq!(errors["signals"]["timeout"], "not_observed");
    assert_eq!(errors["signals"]["connection"], "many");
}

#[test]
fn native_observations_reject_wrong_session_reordered_or_unrecognized_events() {
    let error = json!({"kind":"timeout","message_key":"synthetic"});
    for rejected in [
        committed("error", error.clone(), "another", EVENT_VERSION),
        committed("error", error.clone(), "current", EVENT_VERSION),
        committed("error", error.clone(), "current", EVENT_VERSION + 100),
    ] {
        let mut session = DiagnosticObservations::new("test-current".into());
        session.observe(&committed("error", error.clone(), "current", EVENT_VERSION));
        let mut rejected = rejected;
        if rejected.meta().session_id != "test-current" || rejected.meta().v != EVENT_VERSION {
            rejected.meta_mut().seq = 2;
        }
        session.observe(&rejected);
        assert_eq!(
            session.build(None).err(),
            Some(DiagnosticError::InvalidSnapshot)
        );
    }
}

#[test]
fn observed_trace_distinguishes_unavailable_empty_and_bounded_commits() {
    let mut session = DiagnosticObservations::new("test-current".into());
    session.observe_committed_calls([]);
    let archive = session.build(None).unwrap();
    let trace = archive_file(&archive, "trace.json");
    assert_eq!(trace["coverage"], "observed_rows_only");
    assert_eq!(trace["signals"]["model_call"]["error"], "not_observed");

    session.observe_committed_calls([DiagnosticCall::Model(DiagnosticStatus::Error)]);
    session.observe_committed_calls(std::iter::repeat_n(
        DiagnosticCall::Tool(DiagnosticStatus::Success),
        MAX_DIAGNOSTIC_OBSERVATIONS,
    ));
    let archive = session.build(None).unwrap();
    let trace = archive_file(&archive, "trace.json");
    assert_eq!(trace["signals"]["model_call"]["error"], "not_observed");
    assert_eq!(trace["signals"]["tool_call"]["success"], "many");
}

#[test]
fn memory_replacement_does_not_change_the_diagnostic_archive() {
    let mut session = DiagnosticObservations::new("test-current".into());
    let before = session.build(None).unwrap();
    let mut replacement = committed(
        "memory_superseded",
        json!({"previous_id": Ulid::from_parts(1, 1), "replacement_id": Ulid::from_parts(1, 2)}),
        "current",
        EVENT_VERSION,
    );
    replacement.meta_mut().task_id = None;
    session.observe(&replacement);
    assert_eq!(session.build(None).unwrap().0, before.0);
}

#[test]
fn identical_diagnostic_snapshot_produces_identical_archive_bytes_and_hash() {
    let first = DiagnosticArchive::build(DiagnosticSnapshot::default()).unwrap();
    let second = DiagnosticArchive::build(DiagnosticSnapshot::default()).unwrap();

    assert_eq!(first.0, second.0);
    assert_eq!(sha256(&first.0), sha256(&second.0));
}
