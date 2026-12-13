use super::*;

use tempfile::tempdir;
use time::Duration;

use crate::event::{EventMeta, USAGE_RECORDED_VERSION, UsageRecorded};
use crate::provider::Usage;
use crate::store::UsageFilter;
use crate::store::test_support::{SESSION, TASK, WORKSPACE, meta};
use crate::telemetry::TraceStatus;

mod dashboard;

fn observed(
    index: u32,
    session_id: &str,
    task_id: &str,
    provider: &str,
    model: &str,
    usage: Usage,
    basis: CacheInputAccounting,
) -> TaskTelemetry {
    let event = UsageRecorded {
        step: 1,
        provider: provider.into(),
        model: model.into(),
        estimated_input: Some(113),
        usage: usage.clone(),
        meta: EventMeta {
            v: USAGE_RECORDED_VERSION,
            task_id: Some(task_id.into()),
            ..meta(session_id, u64::from(index))
        },
    };
    let span = TraceSpan {
        id: event.meta.id,
        parent_id: None,
        start: event.meta.ts,
        end: event.meta.ts + Duration::seconds(1),
        status: TraceStatus::Success,
        error_kind: None,
        kind: TraceKind::Model {
            usage,
            cache_accounting: basis,
        },
    };
    TaskTelemetry {
        compactions: Vec::new(),
        usage: vec![event],
        spans: vec![span],
    }
}

#[test]
fn first_model_call_after_memory_replacement_keeps_the_session_and_sequence() {
    use crate::store::{ExplicitMemory, MemoryScope};
    let home = tempdir().unwrap();
    let folder = tempdir().unwrap();
    let ws = dunce::canonicalize(folder.path()).unwrap();
    let session = crate::tool::new_tool_id();
    let now = time::OffsetDateTime::UNIX_EPOCH;
    let mut memory = ExplicitMemory::open_at(home.path(), &ws).unwrap();
    let saved = memory
        .remember(MemoryScope::Workspace, "Short updates", now)
        .unwrap();
    assert!(
        memory
            .supersede(&session, saved.id, &saved.content, "Longer updates", now)
            .unwrap()
    );
    let mut store = Store::open_at(home.path()).unwrap();
    assert!(store.session(&session).unwrap().unwrap().provider.is_none());
    for (step, model) in [(1, "first"), (2, "next")] {
        let batch = observed(
            step,
            &session,
            TASK,
            "fixture",
            model,
            Usage::default(),
            CacheInputAccounting::Unknown,
        );
        store
            .append_task_telemetry(&session, TASK, &ws, batch)
            .unwrap();
    }
    let row = store.session(&session).unwrap().unwrap();
    assert_eq!(row.provider.as_deref(), Some("fixture"));
    assert_eq!(row.model.as_deref(), Some("first"));
    let events = store.events(&session).unwrap();
    assert!(matches!(
        events.as_slice(),
        [
            Event::MemorySuperseded(_),
            Event::UsageRecorded(_),
            Event::UsageRecorded(_)
        ]
    ));
    assert_eq!(events[2].meta().seq, 3);
}

#[test]
fn t12_aggregates_token_weighted_known_accounting_without_treating_missing_as_zero() {
    use CacheInputAccounting::{Inclusive, Uncached, Unknown};
    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    let ws = Path::new(WORKSPACE);
    for (index, session, task, provider, model, input, read, write, basis) in [
        (
            40,
            SESSION,
            "a",
            "anthropic",
            "common",
            Some(30),
            Some(50),
            Some(20),
            Uncached,
        ),
        (
            41,
            SESSION,
            "b",
            "openai-compatible",
            "common",
            Some(100),
            Some(20),
            None,
            Inclusive,
        ),
        (
            42,
            "second",
            "a",
            "gemini",
            "separate",
            Some(300),
            Some(0),
            None,
            Inclusive,
        ),
        (
            43,
            SESSION,
            "unknown",
            "openai-compatible",
            "common",
            Some(5),
            Some(5),
            None,
            Unknown,
        ),
        (
            44,
            SESSION,
            "missing-write",
            "anthropic",
            "common",
            Some(40),
            Some(22),
            None,
            Uncached,
        ),
        (
            45,
            SESSION,
            "zero",
            "gemini",
            "common",
            Some(0),
            Some(0),
            None,
            Inclusive,
        ),
        (
            46,
            SESSION,
            "inconsistent",
            "openai-compatible",
            "common",
            Some(10),
            Some(9),
            Some(2),
            Inclusive,
        ),
        (
            47,
            SESSION,
            "missing-read",
            "gemini",
            "common",
            Some(900),
            None,
            None,
            Inclusive,
        ),
    ] {
        store
            .append_task_telemetry(
                session,
                task,
                ws,
                observed(
                    index,
                    session,
                    task,
                    provider,
                    model,
                    Usage {
                        input,
                        cached_input: read,
                        cache_write_input: write,
                        ..Usage::default()
                    },
                    basis,
                ),
            )
            .unwrap();
    }
    let rate = |session_id, task_id, model| {
        store
            .cache_hit_rate(UsageFilter {
                session_id,
                task_id,
                model,
            })
            .unwrap()
    };
    assert_eq!(rate(Some(SESSION), Some("a"), None), Some(0.5));
    assert_eq!(
        rate(None, Some("a"), None),
        Some(0.125),
        "sum counts, not percentages"
    );
    assert_eq!(rate(Some(SESSION), None, None), Some(0.35));
    assert_eq!(rate(None, None, Some("separate")), Some(0.0));
    assert_eq!(rate(None, None, Some("common")), Some(0.35));
    for missing in [
        "unknown",
        "missing-write",
        "zero",
        "inconsistent",
        "missing-read",
    ] {
        assert_eq!(
            rate(None, Some(missing), None),
            None,
            "must not invent rate for {missing}"
        );
    }
    let rows = store
        .usage_records(UsageFilter {
            session_id: None,
            task_id: None,
            model: Some("common"),
        })
        .unwrap();
    assert_eq!(rows.len(), 7, "exclude from ratio, not from raw usage");
    let read_zero = store
        .usage_records(UsageFilter {
            session_id: Some("second"),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(read_zero[0].actual.cached_input, Some(0));
    assert_eq!(read_zero[0].actual.cache_write_input, None);
}

fn with_tool_child(batch: &mut TaskTelemetry) {
    let model = &batch.spans[0];
    batch.spans.push(TraceSpan {
        id: meta(SESSION, 99).id,
        parent_id: Some(model.id),
        start: model.end,
        end: model.end + Duration::seconds(1),
        status: TraceStatus::Error,
        error_kind: Some("permission_denied"),
        kind: TraceKind::Tool {
            name: Some("read_file".into()),
        },
    });
}

#[test]
fn t12_usage_event_span_and_parent_are_committed_together_or_not_at_all() {
    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    let fixture = || {
        let mut result = observed(
            61,
            SESSION,
            TASK,
            "gemini",
            "typed-model",
            Usage {
                input: Some(200),
                cached_input: Some(0),
                output: Some(17),
                total: Some(217),
                ..Usage::default()
            },
            CacheInputAccounting::Inclusive,
        );
        with_tool_child(&mut result);
        result
    };
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_child BEFORE INSERT ON spans
         WHEN NEW.name='tool_call' BEGIN SELECT RAISE(ABORT,'injected child insert'); END;",
        )
        .unwrap();
    assert!(
        store
            .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), fixture())
            .is_err()
    );
    assert!(store.session(SESSION).unwrap().is_none());
    assert!(store.events(SESSION).unwrap().is_empty());
    assert!(store.trace_spans(SESSION, None).unwrap().is_empty());
    assert!(
        store
            .usage_records(UsageFilter::default())
            .unwrap()
            .is_empty()
    );
    store.conn.execute_batch("DROP TRIGGER fail_child").unwrap();
    store
        .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), fixture())
        .unwrap();
    assert!(
        store
            .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), fixture())
            .is_err(),
        "duplicate event ID must not duplicate any measurement"
    );
    drop(store);

    let reopened = Store::open_at(home.path()).unwrap();
    let events = reopened.events(SESSION).unwrap();
    let spans = reopened.trace_spans(SESSION, Some(TASK)).unwrap();
    let rows = reopened.usage_records(UsageFilter::default()).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(spans.len(), 2);
    assert_eq!(rows.len(), 1);
    let model = spans.iter().find(|span| span.name == "model_call").unwrap();
    let tool = spans.iter().find(|span| span.name == "tool_call").unwrap();
    assert_eq!(rows[0].id, events[0].meta().id.to_string());
    assert_eq!(rows[0].id, model.id);
    assert_eq!(tool.parent_id.as_deref(), Some(model.id.as_str()));
    assert_eq!(tool.status, "error");
    assert_eq!(tool.error_kind.as_deref(), Some("permission_denied"));
    assert_eq!(model.cache_hit, Some(false));
    assert_eq!(model.tokens, Some(217));
    assert!(
        model
            .end_ts
            .as_ref()
            .is_some_and(|end| end.as_str() >= model.start_ts.as_str())
    );
    assert_eq!(
        model.attributes.as_ref().unwrap()["gen_ai.usage.input_tokens"],
        200
    );
}

#[test]
fn t12_projection_redacts_labels_before_sql_and_rejects_unsigned_overflow() {
    const FAKE_KEY: &str = "sk-FAKEleak0123456789abcdef";
    const ENV_VALUE: &str = "t12-fixture-environment-value";
    const PRIVATE_SSH: &str = "/home/twelve-fixture/.ssh/id_ed25519";
    const OUT_PATH: &str = "/path-outside-fixture/not-part-of-workspace";
    let home = tempdir().unwrap();
    let ws = Path::new(WORKSPACE);
    let mut store = Store::open_at(home.path()).unwrap();
    let private_label = format!("{FAKE_KEY} {PRIVATE_SSH} {OUT_PATH}");
    let private_provider = format!("ENV_LABEL={ENV_VALUE}");
    let fixture = observed(
        70,
        SESSION,
        TASK,
        &private_provider,
        &private_label,
        Usage {
            input: Some(9),
            cached_input: Some(1),
            ..Usage::default()
        },
        CacheInputAccounting::Inclusive,
    );
    store
        .append_task_telemetry(SESSION, TASK, ws, fixture)
        .unwrap();
    let result = store.usage_records(UsageFilter::default()).unwrap();
    assert_eq!(result[0].provider, "ENV_LABEL=[REDACTED]");
    assert_eq!(result[0].model, "[REDACTED] <ssh-path> <outside>");
    let events = store.events(SESSION).unwrap();
    let value = serde_json::to_value(&events[0]).unwrap();
    assert_eq!(value["provider"], result[0].provider);
    assert_eq!(value["model"], result[0].model);
    let span = store.trace_spans(SESSION, Some(TASK)).unwrap();
    assert!(
        span[0]
            .attributes
            .as_ref()
            .unwrap()
            .get("gen_ai.request.model")
            .is_none()
    );
    for f in ["thalion.db", "thalion.db-wal", "thalion.db-shm"] {
        let path = home.path().join(f);
        if path.exists() {
            let bytes = std::fs::read(path).unwrap();
            for marker in [FAKE_KEY, ENV_VALUE, PRIVATE_SSH, OUT_PATH] {
                assert!(
                    !bytes
                        .windows(marker.len())
                        .any(|part| part == marker.as_bytes())
                );
            }
        }
    }
    let invalid = observed(
        71,
        SESSION,
        "overflow",
        "gemini",
        "valid",
        Usage {
            input: Some(u64::MAX),
            ..Usage::default()
        },
        CacheInputAccounting::Inclusive,
    );
    assert!(matches!(
        store.append_task_telemetry(SESSION, "overflow", ws, invalid),
        Err(StoreError::UsageCountOutOfRange)
    ));
    assert_eq!(store.events(SESSION).unwrap().len(), 1);
    assert_eq!(store.trace_spans(SESSION, None).unwrap().len(), 1);
    assert_eq!(
        store.usage_records(UsageFilter::default()).unwrap().len(),
        1
    );
}

#[test]
fn t12_does_not_overwrite_existing_session_title_or_move_its_workspace() {
    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    let previous = crate::store::test_support::session_record(SESSION, WORKSPACE);
    store.upsert_session(&previous).unwrap();
    let make = |id| {
        observed(
            id,
            SESSION,
            TASK,
            "gemini",
            "model",
            Usage::default(),
            CacheInputAccounting::Inclusive,
        )
    };
    store
        .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), make(91))
        .unwrap();
    assert_eq!(
        store.session(SESSION).unwrap().unwrap().title,
        previous.title
    );
    assert!(matches!(
        store.append_task_telemetry(SESSION, TASK, Path::new("/somewhere-else"), make(92)),
        Err(StoreError::InvalidTelemetryBatch)
    ));
    assert_eq!(
        store.session(SESSION).unwrap().unwrap().workspace,
        WORKSPACE
    );
    assert_eq!(store.events(SESSION).unwrap().len(), 1);
}

#[test]
fn t14_persists_compaction_between_measurements_and_rolls_back_all_metadata_on_failure() {
    use crate::event::Compacted;
    use crate::session::ContextWindowId;

    let home = tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    let fixture = || {
        let measurement = |id| {
            observed(
                id,
                SESSION,
                TASK,
                "mock",
                "fixture",
                Usage::default(),
                CacheInputAccounting::Unknown,
            )
        };
        let mut batch = measurement(71);
        batch.usage[0].meta.seq = 11;
        let span_next = measurement(73);
        batch.usage.extend(span_next.usage);
        batch.usage[1].meta.seq = 17;
        batch.usage[1].step = 2;
        batch.spans.extend(span_next.spans);
        batch.compactions.push(Compacted {
            context_window_id: ContextWindowId::from("fixture-window"),
            before_tokens: 5_000,
            after_tokens: 1_000,
            meta: EventMeta {
                seq: 12,
                ..meta(SESSION, 72)
            },
        });
        batch
    };
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_t14_span BEFORE INSERT ON spans
         BEGIN SELECT RAISE(ABORT,'injected failure after both event types'); END;",
        )
        .unwrap();
    assert!(
        store
            .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), fixture())
            .is_err()
    );
    assert!(store.session(SESSION).unwrap().is_none());
    assert!(store.events(SESSION).unwrap().is_empty());
    assert!(
        store
            .usage_records(UsageFilter::default())
            .unwrap()
            .is_empty()
    );
    store
        .conn
        .execute_batch("DROP TRIGGER fail_t14_span")
        .unwrap();

    store
        .append_task_telemetry(SESSION, TASK, Path::new(WORKSPACE), fixture())
        .unwrap();
    let events = store.events(SESSION).unwrap();
    assert_eq!(
        events.iter().map(Event::kind).collect::<Vec<_>>(),
        ["usage_recorded", "compacted", "usage_recorded"]
    );
    assert_eq!(events[1].meta().id, meta(SESSION, 72).id);
    let keys = serde_json::to_value(&events[1]).unwrap();
    let fields = keys
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            "after_tokens",
            "before_tokens",
            "context_window_id",
            "id",
            "seq",
            "session_id",
            "task_id",
            "ts",
            "type",
            "v"
        ]
    );
    assert_eq!(store.trace_spans(SESSION, Some(TASK)).unwrap().len(), 2);
}
