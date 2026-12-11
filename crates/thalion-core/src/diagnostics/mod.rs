//! Finite local diagnostics. No provider, storage, network or desktop access.
mod observations;
mod save;

pub use observations::DiagnosticObservations;
pub use save::{DiagnosticPublication, PreparedDiagnostic};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
    path::Path,
};

use crate::{
    event::{EVENT_VERSION, Event, USAGE_RECORDED_VERSION},
    permission::DecisionKind,
    provider::ProviderErrorKind,
    session::TaskOutcome,
    telemetry::{TaskTelemetry, TraceKind, TraceStatus, redact},
    tool::{EffectState, ToolErrorCode},
};

/// Maximum number of already scoped observations supplied for each section.
pub const MAX_DIAGNOSTIC_OBSERVATIONS: usize = 128;
const RECENT_ERROR_LIMIT: usize = 8;
const ARCHIVE_LIMIT: usize = 8 * 1024;
const FILES: [&str; 5] = [
    "system.json",
    "capabilities.json",
    "events.json",
    "trace.json",
    "recent-errors.json",
];

/// Current approved model's known states. No model identifier or metadata.
#[derive(Clone, Copy, Default)]
pub struct DiagnosticCapabilities {
    /// Whether tool support was observed.
    pub tools: Option<bool>,
    /// Whether streaming support was observed.
    pub streaming: Option<bool>,
    /// Whether long-context support was observed.
    pub long_context: Option<bool>,
    /// Whether prompt-cache support was observed.
    pub prompt_cache: Option<bool>,
}

/// Denied actions and durable task outcomes only; no original event metadata.
#[derive(Clone, Copy)]
pub enum DiagnosticEvent {
    /// A session-start observation.
    SessionStarted,
    /// A denied tool action.
    PermissionDenied,
    /// One reported finished call.
    ToolFinished {
        is_error: bool,
        effect: Option<EffectState>,
    },
    /// One undo receipt, with booleans rather than exact counts.
    UndoApplied { restored: bool, conflict: bool },
    /// One completed task.
    TaskCompleted,
    /// One task that did not complete.
    TaskStopped,
    /// One reported provider error.
    ReportedError,
}

/// An existing completed span, reduced to kind and status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticCall {
    /// Model call.
    Model(DiagnosticStatus),
    /// Tool call.
    Tool(DiagnosticStatus),
}

/// Fixed call outcome classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticStatus {
    Success,
    Error,
    Cancelled,
}

/// A known error class with no message or raw provider code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticIssue {
    Timeout,
    Connection,
    Permission,
    OtherKnown,
}

/// Bounded observations from the host-validated current workspace/session/model.
/// The host must reject unproven provenance or changed identity before proceeding.
/// Each optional slice is in trusted source order; unavailable is not observed-empty.
#[derive(Clone, Copy, Default)]
pub struct DiagnosticSnapshot<'a> {
    /// The eligible matching model's observations, or unavailable.
    pub capabilities: Option<DiagnosticCapabilities>,
    /// Observed current-session events.
    pub events: Option<&'a [DiagnosticEvent]>,
    /// Observed completed model/tool spans.
    pub calls: Option<&'a [DiagnosticCall]>,
    /// Observed known errors in trusted order, oldest to newest.
    pub recent_errors: Option<&'a [DiagnosticIssue]>,
}

/// Fixed failure categories, without system error text, filenames or paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum DiagnosticError {
    #[error("invalid diagnostics snapshot")]
    InvalidSnapshot,
    #[error("unsupported diagnostics platform")]
    UnsupportedPlatform,
    #[error("could not form a diagnostics archive")]
    ArchiveFailed,
    #[error("unsupported diagnostics filename")]
    InvalidDestination,
    #[error("diagnostics destination already exists")]
    DestinationExists,
    #[error("could not prepare the diagnostics output")]
    SaveFailed,
    #[error("could not verify diagnostics staging cleanup")]
    CleanupFailed,
    #[error("could not confirm diagnostics publication")]
    PublicationUncertain,
    #[error("diagnostics published but cleanup or durability was not confirmed")]
    SavedWithCleanupIssue,
}

impl DiagnosticError {
    /// True if a new archive may be visible under the selected name.
    pub const fn may_have_written(self) -> bool {
        matches!(
            self,
            Self::PublicationUncertain | Self::SavedWithCleanupIssue
        )
    }
}

/// Validated archive bytes. Only the anchored local saver consumes this value.
pub struct DiagnosticArchive(Vec<u8>);

impl DiagnosticArchive {
    /// Construct from scoped typed observations. This performs no I/O.
    pub fn build(snapshot: DiagnosticSnapshot<'_>) -> Result<Self, DiagnosticError> {
        let bounded = [
            snapshot.events.map(<[_]>::len),
            snapshot.calls.map(<[_]>::len),
            snapshot.recent_errors.map(<[_]>::len),
        ];
        if bounded
            .into_iter()
            .flatten()
            .any(|len| len > MAX_DIAGNOSTIC_OBSERVATIONS)
        {
            return Err(DiagnosticError::InvalidSnapshot);
        }
        let os = match std::env::consts::OS {
            os @ ("macos" | "linux" | "windows") => os,
            _ => return Err(DiagnosticError::UnsupportedPlatform),
        };
        let sanitized = [
            json!({"app_version":env!("CARGO_PKG_VERSION"),"platform":os}),
            capability_json(snapshot.capabilities),
            event_json(snapshot.events),
            call_json(snapshot.calls),
            error_json(snapshot.recent_errors),
        ];
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::DEFAULT)
            .system(zip::System::Unix)
            .unix_permissions(0o600);
        let mut map = BTreeMap::new();
        for (name, data) in FILES.into_iter().zip(sanitized) {
            let data = checked_json(data)?;
            map.insert(name, sha256(&data));
            zip.start_file(name, options).map_err(archive_failed)?;
            zip.write_all(&data).map_err(archive_failed)?;
        }
        let manifest = checked_json(json!({"format":"thalion-local-diagnostics-v1","sha256":map}))?;
        zip.start_file("manifest.json", options)
            .map_err(archive_failed)?;
        zip.write_all(&manifest).map_err(archive_failed)?;
        let bytes = zip.finish().map_err(archive_failed)?.into_inner();
        if bytes.len() > ARCHIVE_LIMIT {
            return Err(DiagnosticError::ArchiveFailed);
        }
        Ok(Self(bytes))
    }
}

fn archive_failed<T>(_: T) -> DiagnosticError {
    DiagnosticError::ArchiveFailed
}
fn checked_json(mut input: Value) -> Result<Vec<u8>, DiagnosticError> {
    input.sort_all_objects();
    let mut text = serde_json::to_string(&input).map_err(archive_failed)?;
    text.push('\n');
    // No path is an allowed diagnostic value, even one in the workspace.
    let redacted = redact(&text, Path::new(""));
    if redacted != text {
        return Err(DiagnosticError::ArchiveFailed);
    }
    Ok(redacted.into_bytes())
}

fn sha256(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 15)]));
    }
    out
}

fn tri(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "supported",
        Some(false) => "unsupported",
        None => "unknown",
    }
}

fn capability_json(observed: Option<DiagnosticCapabilities>) -> Value {
    let capabilities = observed.unwrap_or_default();
    json!({
        "coverage":coverage(observed.is_some(), "authorized_model_only"),
        "tools":tri(capabilities.tools),
        "streaming":tri(capabilities.streaming),
        "long_context":tri(capabilities.long_context),
        "prompt_cache":tri(capabilities.prompt_cache),
    })
}
fn coverage(available: bool, observed: &'static str) -> &'static str {
    if available { observed } else { "unavailable" }
}
fn counts<const N: usize>(
    labels: [&'static str; N],
    data: [usize; N],
    known: bool,
) -> BTreeMap<&'static str, &'static str> {
    labels
        .into_iter()
        .zip(data.map(|n| match (known, n) {
            (false, _) => "unknown",
            (true, 0) => "not_observed",
            (true, 1) => "one",
            (true, 2..=4) => "few",
            (true, _) => "many",
        }))
        .collect()
}
fn event_json(events: Option<&[DiagnosticEvent]>) -> Value {
    let mut n = [0usize; 11];
    for &event in events.unwrap_or_default() {
        use DiagnosticEvent::*;
        match event {
            SessionStarted => n[0] += 1,
            PermissionDenied => n[1] += 1,
            ToolFinished { is_error, effect } => {
                n[2] += usize::from(is_error);
                match effect {
                    Some(EffectState::Applied) => n[3] += 1,
                    Some(EffectState::Partial) => n[4] += 1,
                    Some(EffectState::NoneApplied) => n[5] += 1,
                    None | Some(EffectState::Unknown) => (),
                }
            }
            UndoApplied { restored, conflict } => {
                n[6] += usize::from(restored);
                n[7] += usize::from(conflict);
            }
            TaskCompleted => n[8] += 1,
            TaskStopped => n[9] += 1,
            ReportedError => n[10] += 1,
        }
    }
    let labels = [
        "starts",
        "denials",
        "tool_errors",
        "applied",
        "partial",
        "no_effect",
        "undo_restores",
        "undo_conflicts",
        "completed",
        "stopped",
        "reported_errors",
    ];
    json!({"coverage":coverage(events.is_some(),"observed_rows_only"),"signals":counts(labels,n,events.is_some())})
}
fn call_json(calls: Option<&[DiagnosticCall]>) -> Value {
    let mut n = [[0usize; 3]; 2];
    for &call in calls.unwrap_or_default() {
        let (row, status) = match call {
            DiagnosticCall::Model(s) => (0, s),
            DiagnosticCall::Tool(s) => (1, s),
        };
        let col = match status {
            DiagnosticStatus::Success => 0,
            DiagnosticStatus::Error => 1,
            DiagnosticStatus::Cancelled => 2,
        };
        n[row][col] += 1;
    }
    let keys = ["success", "error", "cancelled"];
    let known = calls.is_some();
    json!({"coverage":coverage(known,"observed_rows_only"),"signals":{
        "model_call":counts(keys,n[0],known),"tool_call":counts(keys,n[1],known)}})
}
fn error_json(input: Option<&[DiagnosticIssue]>) -> Value {
    let mut n = [0usize; 4];
    for issue in input
        .unwrap_or_default()
        .iter()
        .rev()
        .take(RECENT_ERROR_LIMIT)
    {
        n[match issue {
            DiagnosticIssue::Timeout => 0,
            DiagnosticIssue::Connection => 1,
            DiagnosticIssue::Permission => 2,
            DiagnosticIssue::OtherKnown => 3,
        }] += 1;
    }
    let known = input.is_some();
    json!({"coverage":coverage(known,"recent_observed_errors_only"),
        "signals":counts(["timeout","connection","permission","other_known"],n,known)})
}

fn validate_version(event: &Event) -> Result<(), DiagnosticError> {
    if event.meta().v == EVENT_VERSION
        || matches!(event, Event::UsageRecorded(_)) && event.meta().v == USAGE_RECORDED_VERSION
    {
        Ok(())
    } else {
        Err(DiagnosticError::InvalidSnapshot)
    }
}
impl DiagnosticEvent {
    /// Project a host-scoped event in its observed source without serializing it.
    /// Live deltas and unsupported signal types are never collected.
    pub fn from_observed_event(event: &Event) -> Result<Option<Self>, DiagnosticError> {
        validate_version(event)?;
        Ok(match event {
            Event::SessionStarted(_) => Some(Self::SessionStarted),
            Event::PermissionDecided(e) if e.decision == DecisionKind::Deny => {
                Some(Self::PermissionDenied)
            }
            Event::ToolFinished(e) => Some(Self::ToolFinished {
                is_error: e.is_error,
                effect: e.effect,
            }),
            Event::UndoApplied(e) => Some(Self::UndoApplied {
                restored: e.files_restored > 0,
                conflict: e.conflicts > 0,
            }),
            Event::TaskFinished(e) => Some(if e.outcome == TaskOutcome::Completed {
                Self::TaskCompleted
            } else {
                Self::TaskStopped
            }),
            Event::Error(_) => Some(Self::ReportedError),
            _ => None,
        })
    }
}
impl DiagnosticIssue {
    /// Project a known error from an observed, host-scoped event.
    pub fn from_observed_event(event: &Event) -> Result<Option<Self>, DiagnosticError> {
        validate_version(event)?;
        use ProviderErrorKind as P;
        use ToolErrorCode as T;
        let issue = match event {
            Event::Error(e) => match e.kind {
                P::Timeout => Self::Timeout,
                P::BadUrl | P::Http | P::Network | P::RateLimited => Self::Connection,
                P::InvalidKey => Self::Permission,
                P::InsufficientBalance | P::ContextOverflow | P::Unsupported => Self::OtherKnown,
            },
            Event::ToolFinished(e) if e.is_error => match e.error_code {
                Some(T::Timeout) => Self::Timeout,
                Some(T::PermissionDenied) => Self::Permission,
                Some(
                    T::InvalidArguments
                    | T::NotFound
                    | T::Conflict
                    | T::NoMatch
                    | T::AmbiguousMatch
                    | T::BinaryFile
                    | T::TooLarge
                    | T::Cancelled
                    | T::SandboxUnavailable
                    | T::IoError,
                ) => Self::OtherKnown,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        Ok(Some(issue))
    }
}
impl DiagnosticCall {
    /// Last bounded completed spans, in native source order. Keep them only if
    /// the existing, host-scoped telemetry commit is successful.
    pub fn from_recent_telemetry(telemetry: &TaskTelemetry) -> Vec<Self> {
        telemetry
            .spans
            .iter()
            .rev()
            .take(MAX_DIAGNOSTIC_OBSERVATIONS)
            .rev()
            .map(|span| {
                let status = match span.status {
                    TraceStatus::Success => DiagnosticStatus::Success,
                    TraceStatus::Error => DiagnosticStatus::Error,
                    TraceStatus::Cancelled => DiagnosticStatus::Cancelled,
                };
                match &span.kind {
                    TraceKind::Model { .. } => Self::Model(status),
                    TraceKind::Tool { .. } => Self::Tool(status),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
