use time::OffsetDateTime;

use crate::event::{EVENT_VERSION, Event, EventMeta, UserMessage};
use crate::store::{SessionRecord, TaskRecord, TaskStatus};

pub(crate) const SESSION: &str = "session-1";
pub(crate) const TASK: &str = "task-1";
pub(crate) const WORKSPACE: &str = "/workspace";

pub(crate) fn timestamp() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_796_428_800).expect("fixed timestamp")
}

pub(crate) fn meta(session_id: &str, index: u64) -> EventMeta {
    EventMeta {
        v: EVENT_VERSION,
        id: format!("01ARZ3NDEKTSV4RRFFQ69G5{:03}", index % 1000)
            .parse()
            .expect("valid ULID"),
        session_id: session_id.to_owned(),
        task_id: Some(TASK.to_owned()),
        ts: timestamp(),
        seq: 0,
    }
}

pub(crate) fn session_record(id: &str, workspace: &str) -> SessionRecord {
    SessionRecord {
        id: id.to_owned(),
        title: Some("Test session".to_owned()),
        workspace: workspace.to_owned(),
        provider: Some("relay".to_owned()),
        model: Some("m1".to_owned()),
        created_at: "2026-12-08T00:00:00Z".to_owned(),
        updated_at: "2026-12-08T00:00:00Z".to_owned(),
    }
}

pub(crate) fn task_record(session_id: &str) -> TaskRecord {
    TaskRecord {
        id: TASK.to_owned(),
        session_id: session_id.to_owned(),
        user_message_id: "msg-1".to_owned(),
        status: TaskStatus::Running,
        outcome_detail: None,
        steps: 0,
        started_at: "2026-12-08T00:00:00Z".to_owned(),
        finished_at: None,
    }
}

pub(crate) fn user_message(index: u64, text: &str) -> Event {
    Event::UserMessage(UserMessage {
        message_id: format!("msg-{index}"),
        chars: text.len() as u64,
        meta: meta(SESSION, index),
    })
}
