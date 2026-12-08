//! The queryable tool-call projection built from messages and events.
//!
//! Messages and events are the append-only facts. This table is a derived
//! projection: it can be refreshed without changing either source.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde::de::value::{Error as ValueError, StrDeserializer};
use serde_json::Value;
use time::format_description::well_known::Rfc3339;

use super::{Store, StoreError, StoredMessage, UNKNOWN_TOOL_RESULT_CONTENT, redact_args};
use crate::context::tool_output::ArtifactStore;
use crate::event::{Event, project_provider_state, project_tool_arguments};
use crate::permission::{DecisionKind, DenyReason};
use crate::session::Part;
use crate::tool::{ResultKind, ToolErrorCode};

const STATUS_FINISHED: &str = "finished";
const STATUS_DENIED: &str = "denied";
const STATUS_UNKNOWN: &str = "unknown";
const DECISION_PENDING: &str = "pending";

/// One row of `tool_calls`, derived from the complete message and lifecycle events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallRecord {
    /// Original provider call ID, scoped to `session_id`.
    pub id: String,
    pub session_id: String,
    pub task_id: String,
    pub tool: String,
    /// Arguments without file bodies and with the same redaction as durable events.
    pub args: Value,
    /// Supported provider replay metadata, never the complete raw Part.
    pub provider_state: Option<Value>,
    /// `allow`, `ask_user`, `deny`, or `pending` when no permission event was recorded.
    pub decision: String,
    /// `finished`, `denied`, or `unknown`; nonterminal calls are not persisted.
    pub status: String,
    pub result_kind: Option<ResultKind>,
    /// Set for `artifact` results using the T09 tool-call-to-artifact mapping.
    pub artifact_path: Option<PathBuf>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// The tool error code, permission reason, or `result_unknown`.
    pub error: Option<String>,
}

#[derive(Debug)]
struct CallFacts {
    id: String,
    message_id: String,
    order: u64,
    tool: String,
    args: Value,
    provider_state: Option<Value>,
    task_ids: BTreeSet<String>,
    decision: Option<DecisionKind>,
    deny_reason: Option<DenyReason>,
    started_at: Option<String>,
    finished_at: Option<String>,
    result_kind: Option<ResultKind>,
    result_is_error: bool,
    result_error_code: Option<ToolErrorCode>,
    message_result: Option<RecordedResult>,
}

#[derive(Debug)]
struct RecordedResult {
    created_at: String,
    outcome: RecordedOutcome,
}

#[derive(Debug)]
enum RecordedOutcome {
    MissingAfterRecovery,
    Error(Option<ToolErrorCode>),
    Success,
}

impl Store {
    /// Return the terminal tool-call projection for a session from durable facts.
    ///
    /// Arguments and the complete provider state come from `messages`. A
    /// recorded terminal event supplies the outcome when present; otherwise a
    /// recorded tool-result message distinguishes a known result from recovery.
    /// Proposed and running calls never freeze an intermediate row.
    pub fn sync_tool_calls(&mut self, session_id: &str) -> Result<Vec<ToolCallRecord>, StoreError> {
        let messages = self.session_messages(session_id)?;
        let events = self.events(session_id)?;
        let workspace = PathBuf::from(
            self.session(session_id)?
                .ok_or_else(|| StoreError::SessionNotFound(session_id.to_owned()))?
                .workspace,
        );
        let artifact_store = self.artifacts();
        let mut records = project_records(session_id, &messages, &events, &workspace)?;
        for record in &mut records {
            attach_artifact(record, session_id, artifact_store.as_ref())?;
        }

        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for record in &records {
            if let Some(existing) = read_tool_call(&transaction, session_id, &record.id)? {
                if &existing != record {
                    return Err(StoreError::ToolCallChanged(record.id.clone()));
                }
                continue;
            }
            let args_json = serde_json::to_string(&record.args)?;
            let provider_state_json = record
                .provider_state
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let result_kind = record.result_kind.map(result_kind_text);
            let artifact_path = record
                .artifact_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned());
            transaction.execute(
                "INSERT INTO tool_calls
                 (id, session_id, task_id, tool, args_json, provider_state_json,
                  decision, status, result_kind, artifact_path, started_at, finished_at, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    record.id.as_str(),
                    record.session_id.as_str(),
                    record.task_id.as_str(),
                    record.tool.as_str(),
                    args_json.as_str(),
                    provider_state_json.as_deref(),
                    record.decision.as_str(),
                    record.status.as_str(),
                    result_kind,
                    artifact_path.as_deref(),
                    record.started_at.as_deref(),
                    record.finished_at.as_deref(),
                    record.error.as_deref(),
                ],
            )?;
        }
        transaction.commit()?;
        Ok(records)
    }

    /// Read every tool call of a session.
    pub fn session_tool_calls(&self, session_id: &str) -> Result<Vec<ToolCallRecord>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT id, session_id, task_id, tool, args_json, provider_state_json,
                    decision, status, result_kind, artifact_path, started_at, finished_at, error
             FROM tool_calls WHERE session_id = ?1 ORDER BY rowid",
        )?;
        let rows = statement.query_map([session_id], raw_tool_call_from_row)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(stored_tool_call(row?)?);
        }
        Ok(records)
    }

    /// Read a tool call by its original provider ID within a session.
    pub fn tool_call(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Option<ToolCallRecord>, StoreError> {
        read_tool_call(&self.conn, session_id, id)
    }

    fn artifacts(&self) -> Option<ArtifactStore> {
        self.path.parent().map(ArtifactStore::at)
    }
}

fn project_records(
    session_id: &str,
    messages: &[StoredMessage],
    events: &[Event],
    workspace: &Path,
) -> Result<Vec<ToolCallRecord>, StoreError> {
    let mut facts = BTreeMap::<String, CallFacts>::new();
    let mut order = 0_u64;
    for message in messages {
        for part in &message.message.parts {
            match part {
                Part::ToolCall(call) => {
                    if facts.contains_key(&call.id) {
                        return Err(StoreError::DuplicateToolCall(call.id.clone()));
                    }
                    facts.insert(
                        call.id.clone(),
                        CallFacts {
                            id: call.id.clone(),
                            message_id: message.id.clone(),
                            order,
                            tool: call.name.clone(),
                            args: call.args.clone(),
                            provider_state: call.provider_state.clone(),
                            task_ids: BTreeSet::new(),
                            decision: None,
                            deny_reason: None,
                            started_at: None,
                            finished_at: None,
                            result_kind: None,
                            result_is_error: false,
                            result_error_code: None,
                            message_result: None,
                        },
                    );
                }
                Part::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                } => {
                    let Some(call) = facts.get_mut(tool_call_id) else {
                        return Err(StoreError::ToolResultBeforeCall(tool_call_id.clone()));
                    };
                    if call.message_result.is_some() {
                        return Err(StoreError::DuplicateToolResult(tool_call_id.clone()));
                    }
                    let outcome = if !is_error {
                        RecordedOutcome::Success
                    } else if content == UNKNOWN_TOOL_RESULT_CONTENT {
                        RecordedOutcome::MissingAfterRecovery
                    } else {
                        RecordedOutcome::Error(message_error_code(content))
                    };
                    call.message_result = Some(RecordedResult {
                        created_at: message.created_at.clone(),
                        outcome,
                    });
                }
                Part::Text(_) => {}
            }
            order = order.saturating_add(1);
        }
    }

    for event in events {
        match event {
            Event::AssistantMessage(message) => {
                let Some(task_id) = message.meta.task_id.as_ref() else {
                    continue;
                };
                for call in facts
                    .values_mut()
                    .filter(|call| call.message_id == message.message_id)
                {
                    call.task_ids.insert(task_id.clone());
                }
            }
            Event::ToolProposed(proposed) => {
                let call = facts.get_mut(&proposed.tool_call_id).ok_or_else(|| {
                    StoreError::ToolCallWithoutMessage(proposed.tool_call_id.clone())
                })?;
                add_task(&mut call.task_ids, proposed.meta.task_id.as_ref());
                if call.tool != proposed.tool {
                    return Err(StoreError::ToolNameMismatch(call.id.clone()));
                }
                if call.args.is_null() && !proposed.args.is_null() {
                    call.args = proposed.args.clone();
                }
                if call.provider_state.is_none() {
                    call.provider_state = proposed.provider_state.clone();
                }
            }
            Event::PermissionDecided(decided) => {
                let call = facts.get_mut(&decided.tool_call_id).ok_or_else(|| {
                    StoreError::ToolCallWithoutMessage(decided.tool_call_id.clone())
                })?;
                add_task(&mut call.task_ids, decided.meta.task_id.as_ref());
                call.decision = Some(decided.decision);
                call.deny_reason = decided.reason;
            }
            Event::ToolStarted(started) => {
                let call = facts.get_mut(&started.tool_call_id).ok_or_else(|| {
                    StoreError::ToolCallWithoutMessage(started.tool_call_id.clone())
                })?;
                add_task(&mut call.task_ids, started.meta.task_id.as_ref());
                if call.started_at.is_none() {
                    call.started_at = Some(timestamp(started.meta.ts)?);
                }
            }
            Event::ToolFinished(finished) => {
                let call = facts.get_mut(&finished.tool_call_id).ok_or_else(|| {
                    StoreError::ToolCallWithoutMessage(finished.tool_call_id.clone())
                })?;
                add_task(&mut call.task_ids, finished.meta.task_id.as_ref());
                call.finished_at = Some(timestamp(finished.meta.ts)?);
                call.result_kind = Some(finished.result_kind);
                call.result_is_error = finished.is_error;
                call.result_error_code = finished.error_code;
            }
            _ => {}
        }
    }

    let mut ordered = Vec::with_capacity(facts.len());
    for call in facts.into_values() {
        if call.task_ids.is_empty() {
            return Err(StoreError::ToolCallTaskMissing(call.id));
        }
        if call.task_ids.len() > 1 {
            return Err(StoreError::ToolCallTaskMismatch(call.id));
        }
        let task_id = call
            .task_ids
            .iter()
            .next()
            .cloned()
            .ok_or_else(|| StoreError::ToolCallTaskMissing(call.id.clone()))?;
        let (status, finished_at, error) = if let Some(finished_at) = call.finished_at {
            let error = call
                .result_is_error
                .then(|| result_error_text(call.result_error_code));
            (STATUS_FINISHED, Some(finished_at), error)
        } else if call.decision == Some(DecisionKind::Deny) {
            let error = call
                .deny_reason
                .map(deny_reason_text)
                .unwrap_or_else(|| "permission_denied".to_owned());
            (STATUS_DENIED, None, Some(error))
        } else if let Some(result) = call.message_result {
            let (status, error) = match result.outcome {
                RecordedOutcome::MissingAfterRecovery => {
                    (STATUS_UNKNOWN, Some("result_unknown".to_owned()))
                }
                RecordedOutcome::Error(code) => (STATUS_FINISHED, Some(result_error_text(code))),
                RecordedOutcome::Success => (STATUS_FINISHED, None),
            };
            (status, Some(result.created_at), error)
        } else {
            continue;
        };
        let decision = call.decision.map_or(DECISION_PENDING, decision_text);
        let args = project_tool_arguments(&call.tool, &call.args);
        ordered.push((
            call.order,
            ToolCallRecord {
                id: call.id.clone(),
                session_id: session_id.to_owned(),
                task_id,
                tool: call.tool,
                args: redact_args(args.as_ref(), workspace),
                provider_state: call
                    .provider_state
                    .as_ref()
                    .and_then(project_provider_state),
                decision: decision.to_owned(),
                status: status.to_owned(),
                result_kind: call.result_kind,
                artifact_path: None,
                started_at: call.started_at,
                finished_at,
                error,
            },
        ));
    }
    ordered.sort_by_key(|(order, _)| *order);
    let records = ordered.into_iter().map(|(_, record)| record).collect();
    Ok(records)
}

fn add_task(task_ids: &mut BTreeSet<String>, task_id: Option<&String>) {
    if let Some(task_id) = task_id {
        task_ids.insert(task_id.clone());
    }
}

fn attach_artifact(
    record: &mut ToolCallRecord,
    session_id: &str,
    artifacts: Option<&ArtifactStore>,
) -> Result<(), StoreError> {
    if record.result_kind != Some(ResultKind::Artifact) {
        return Ok(());
    }
    let path = artifacts
        .and_then(|store| store.artifact_path_for_tool_call(session_id, &record.id))
        .ok_or_else(|| StoreError::ArtifactMissing(record.id.clone()))?;
    record.artifact_path = Some(path);
    Ok(())
}

fn timestamp(value: time::OffsetDateTime) -> Result<String, StoreError> {
    value.format(&Rfc3339).map_err(StoreError::from)
}

fn decision_text(decision: DecisionKind) -> &'static str {
    match decision {
        DecisionKind::Allow => "allow",
        DecisionKind::AskUser => "ask_user",
        DecisionKind::Deny => "deny",
    }
}

fn deny_reason_text(reason: DenyReason) -> String {
    match reason {
        DenyReason::OutsideWorkspace => "outside_workspace",
        DenyReason::SensitivePath => "sensitive_path",
        DenyReason::UserDenied => "user_denied",
        DenyReason::SandboxUnavailable => "sandbox_unavailable",
    }
    .to_owned()
}

fn message_error_code(content: &str) -> Option<ToolErrorCode> {
    // Agent result messages prefix known errors with the serialized code.
    // Never copy arbitrary result text into the queryable error column.
    let prefix = content.split_once(": ").map_or(content, |(code, _)| code);
    ToolErrorCode::deserialize(StrDeserializer::<ValueError>::new(prefix)).ok()
}

fn result_error_text(code: Option<ToolErrorCode>) -> String {
    code.map(tool_error_text)
        .unwrap_or_else(|| "tool_error".to_owned())
}

fn tool_error_text(code: ToolErrorCode) -> String {
    match code {
        ToolErrorCode::InvalidArguments => "invalid_arguments",
        ToolErrorCode::NotFound => "not_found",
        ToolErrorCode::PermissionDenied => "permission_denied",
        ToolErrorCode::Conflict => "conflict",
        ToolErrorCode::NoMatch => "no_match",
        ToolErrorCode::AmbiguousMatch => "ambiguous_match",
        ToolErrorCode::BinaryFile => "binary_file",
        ToolErrorCode::TooLarge => "too_large",
        ToolErrorCode::Timeout => "timeout",
        ToolErrorCode::Cancelled => "cancelled",
        ToolErrorCode::SandboxUnavailable => "sandbox_unavailable",
        ToolErrorCode::IoError => "io_error",
    }
    .to_owned()
}

fn result_kind_text(kind: ResultKind) -> &'static str {
    match kind {
        ResultKind::Inline => "inline",
        ResultKind::Trimmed => "trimmed",
        ResultKind::Artifact => "artifact",
    }
}

fn parse_result_kind(value: &str) -> Result<ResultKind, StoreError> {
    serde_json::from_value(Value::String(value.to_owned())).map_err(StoreError::from)
}

struct RawToolCall {
    id: String,
    session_id: String,
    task_id: String,
    tool: String,
    args_json: String,
    provider_state_json: Option<String>,
    decision: String,
    status: String,
    result_kind: Option<String>,
    artifact_path: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    error: Option<String>,
}

fn raw_tool_call_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawToolCall> {
    Ok(RawToolCall {
        id: row.get(0)?,
        session_id: row.get(1)?,
        task_id: row.get(2)?,
        tool: row.get(3)?,
        args_json: row.get(4)?,
        provider_state_json: row.get(5)?,
        decision: row.get(6)?,
        status: row.get(7)?,
        result_kind: row.get(8)?,
        artifact_path: row.get(9)?,
        started_at: row.get(10)?,
        finished_at: row.get(11)?,
        error: row.get(12)?,
    })
}

fn stored_tool_call(raw: RawToolCall) -> Result<ToolCallRecord, StoreError> {
    let mut args = serde_json::from_str(&raw.args_json)?;
    if let Cow::Owned(projected) = project_tool_arguments(&raw.tool, &args) {
        args = projected;
    }
    let provider_state: Option<Value> = raw
        .provider_state_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let result_kind = raw
        .result_kind
        .as_deref()
        .map(parse_result_kind)
        .transpose()?;
    Ok(ToolCallRecord {
        id: raw.id,
        session_id: raw.session_id,
        task_id: raw.task_id,
        tool: raw.tool,
        args,
        provider_state: provider_state.as_ref().and_then(project_provider_state),
        decision: raw.decision,
        status: raw.status,
        result_kind,
        artifact_path: raw.artifact_path.map(PathBuf::from),
        started_at: raw.started_at,
        finished_at: raw.finished_at,
        error: raw.error,
    })
}

fn read_tool_call(
    conn: &rusqlite::Connection,
    session_id: &str,
    id: &str,
) -> Result<Option<ToolCallRecord>, StoreError> {
    let raw = conn
        .query_row(
            "SELECT id, session_id, task_id, tool, args_json, provider_state_json,
                    decision, status, result_kind, artifact_path, started_at, finished_at, error
             FROM tool_calls WHERE session_id = ?1 AND id = ?2",
            [session_id, id],
            raw_tool_call_from_row,
        )
        .optional()?;
    raw.map(stored_tool_call).transpose()
}

#[cfg(test)]
mod tests;
