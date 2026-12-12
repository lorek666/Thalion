//! Local typed model/tool traces. This module has no exporter.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{TransactionBehavior, params};
use serde_json::{Map, Value, json};
use time::format_description::well_known::Rfc3339;

use crate::event::Event;
use crate::provider::CacheInputAccounting;
use crate::telemetry::{TaskTelemetry, TraceKind, TraceSpan, redact};

use super::events::append_event_in_transaction;
use super::usage::{sqlite_count, unsigned_field};
use super::{Store, StoreError};

const CACHE_ACCOUNTING: &str = "thalion.cache.input_accounting";

/// A span and its sanitized, local-only attributes.
pub struct StoredSpan {
    pub id: String,
    pub task_id: Option<String>,
    pub parent_id: Option<String>,
    pub name: String,
    pub start_ts: String,
    pub end_ts: Option<String>,
    pub status: String,
    pub error_kind: Option<String>,
    pub tokens: Option<u64>,
    pub cache_hit: Option<bool>,
    pub attributes: Option<Value>,
}

impl Store {
    /// Commit only this completed task's telemetry, not private session messages.
    /// The transaction is deliberately outside tool execution and approvals.
    pub fn append_task_telemetry(
        &mut self,
        session_id: &str,
        task_id: &str,
        workspace: &Path,
        observations: TaskTelemetry,
    ) -> Result<(), StoreError> {
        if observations.usage.is_empty()
            && observations.compactions.is_empty()
            && observations.spans.is_empty()
        {
            return Ok(());
        }
        validate(session_id, task_id, &observations)?;
        let first = observations
            .spans
            .iter()
            .map(|span| span.start)
            .min()
            .ok_or(StoreError::InvalidTelemetryBatch)?;
        let last = observations
            .spans
            .iter()
            .map(|span| span.end)
            .max()
            .ok_or(StoreError::InvalidTelemetryBatch)?;
        let usage = observations
            .usage
            .last()
            .ok_or(StoreError::InvalidTelemetryBatch)?;
        let _writer = self.history_writer()?;
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // New CLI sessions need a workspace for the canonical event writer.
        // Telemetry must not replace a pre-existing session's title or workspace.
        let written = transaction.execute(
            "INSERT INTO sessions (id,workspace,provider,model,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at,
               provider=COALESCE(sessions.provider,excluded.provider),
               model=COALESCE(sessions.model,excluded.model)
             WHERE sessions.workspace=excluded.workspace",
            params![
                session_id,
                workspace.to_string_lossy(),
                redact(&usage.provider, workspace),
                redact(&usage.model, workspace),
                first.format(&Rfc3339)?,
                last.format(&Rfc3339)?,
            ],
        )?;
        if written != 1 {
            return Err(StoreError::InvalidTelemetryBatch);
        }
        let mut last_sequence = HashMap::new();
        let mut events: Vec<_> = observations
            .usage
            .into_iter()
            .map(Event::UsageRecorded)
            .chain(observations.compactions.into_iter().map(Event::Compacted))
            .collect();
        events.sort_by_key(|event| event.meta().seq);
        for event in &mut events {
            append_event_in_transaction(&transaction, event, &mut last_sequence)?;
        }
        for span in observations.spans {
            let (name, tokens, cache_hit, attributes) = project_span(span.kind, workspace);
            transaction.execute(
                "INSERT INTO spans
                 (id,session_id,task_id,parent_id,name,start_ts,end_ts,status,error_kind,tokens,cache_hit,attributes_json)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    span.id.to_string(), session_id, task_id, span.parent_id.map(|id| id.to_string()),
                    name, span.start.format(&Rfc3339)?, span.end.format(&Rfc3339)?, span.status.as_str(),
                    span.error_kind, sqlite_count(tokens)?, cache_hit, serde_json::to_string(&attributes)?,
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Read persisted spans for a session or one task of that session.
    pub fn trace_spans(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> Result<Vec<StoredSpan>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT id,task_id,parent_id,name,start_ts,end_ts,status,error_kind,tokens,cache_hit,attributes_json
             FROM spans WHERE session_id=?1 AND (?2 IS NULL OR task_id=?2) ORDER BY start_ts,id",
        )?;
        let mut rows = statement.query(params![session_id, task_id])?;
        let mut spans = Vec::new();
        while let Some(row) = rows.next()? {
            let attributes = row
                .get::<_, Option<String>>(10)?
                .map(|value| serde_json::from_str(&value))
                .transpose()?;
            spans.push(StoredSpan {
                id: row.get(0)?,
                task_id: row.get(1)?,
                parent_id: row.get(2)?,
                name: row.get(3)?,
                start_ts: row.get(4)?,
                end_ts: row.get(5)?,
                status: row.get(6)?,
                error_kind: row.get(7)?,
                tokens: unsigned_field(row, 8)?,
                cache_hit: row.get(9)?,
                attributes,
            });
        }
        Ok(spans)
    }
}

fn validate(session_id: &str, task_id: &str, batch: &TaskTelemetry) -> Result<(), StoreError> {
    let mut usage = HashMap::new();
    for record in &batch.usage {
        if record.meta.session_id != session_id
            || record.meta.task_id.as_deref() != Some(task_id)
            || usage.insert(record.meta.id, &record.usage).is_some()
        {
            return Err(StoreError::InvalidTelemetryBatch);
        }
    }
    let mut ids: HashSet<_> = usage.keys().copied().collect();
    for compacted in &batch.compactions {
        if compacted.meta.session_id != session_id
            || compacted.meta.task_id.as_deref() != Some(task_id)
            || !ids.insert(compacted.meta.id)
        {
            return Err(StoreError::InvalidTelemetryBatch);
        }
    }
    let mut models = 0;
    for TraceSpan {
        id,
        parent_id,
        start,
        end,
        kind,
        ..
    } in &batch.spans
    {
        if end < start {
            return Err(StoreError::InvalidTelemetryBatch);
        }
        match kind {
            TraceKind::Model { usage: actual, .. }
                if parent_id.is_none() && usage.get(id).copied() == Some(actual) =>
            {
                models += 1
            }
            TraceKind::Tool { .. }
                if parent_id.is_some_and(|parent| usage.contains_key(&parent)) => {}
            _ => return Err(StoreError::InvalidTelemetryBatch),
        }
    }
    if models == usage.len() {
        Ok(())
    } else {
        Err(StoreError::InvalidTelemetryBatch)
    }
}

fn project_span(
    kind: TraceKind,
    workspace: &Path,
) -> (&'static str, Option<u64>, Option<bool>, Map<String, Value>) {
    let mut attributes = Map::new();
    match kind {
        TraceKind::Tool { name } => {
            attributes.insert("gen_ai.operation.name".into(), json!("execute_tool"));
            if let Some(name) = name {
                attributes.insert("gen_ai.tool.name".into(), json!(redact(&name, workspace)));
            }
            ("tool_call", None, None, attributes)
        }
        TraceKind::Model {
            usage,
            cache_accounting,
        } => {
            attributes.insert("gen_ai.operation.name".into(), json!("chat"));
            let inclusive_input = match cache_accounting {
                CacheInputAccounting::Inclusive => usage.input,
                CacheInputAccounting::Uncached => usage
                    .input
                    .zip(usage.cached_input)
                    .zip(usage.cache_write_input)
                    .and_then(|((input, read), write)| input.checked_add(read)?.checked_add(write)),
                CacheInputAccounting::Unknown => None,
            };
            if let Some(input) = inclusive_input {
                attributes.insert("gen_ai.usage.input_tokens".into(), json!(input));
            }
            if let Some(output) = usage.output {
                attributes.insert("gen_ai.usage.output_tokens".into(), json!(output));
            }
            let tag = match cache_accounting {
                CacheInputAccounting::Inclusive => Some("inclusive"),
                CacheInputAccounting::Uncached => Some("uncached"),
                CacheInputAccounting::Unknown => None,
            };
            if let Some(tag) = tag {
                attributes.insert(CACHE_ACCOUNTING.into(), json!(tag));
            }
            (
                "model_call",
                usage.total,
                usage.cached_input.map(|tokens| tokens > 0),
                attributes,
            )
        }
    }
}

pub(super) fn cache_accounting(attributes: String) -> Option<CacheInputAccounting> {
    let values: Map<String, Value> = serde_json::from_str(&attributes).ok()?;
    match values.get(CACHE_ACCOUNTING)?.as_str()? {
        "inclusive" => Some(CacheInputAccounting::Inclusive),
        "uncached" => Some(CacheInputAccounting::Uncached),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
