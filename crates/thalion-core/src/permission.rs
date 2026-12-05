//! The one place that decides whether a proposed tool call may run.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::provider::ToolCall;
use crate::tool::AccessRequest;

/// What the permission service says about one proposed tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// The user must confirm. `approval_digest` binds the answer to exactly this call.
    AskUser {
        summary_key: String,
        risk: Risk,
        approval_digest: String,
    },
    Deny(DenyReason),
}

/// The `decision` recorded with a call: allowed, asked about, or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecisionKind {
    Allow,
    AskUser,
    Deny,
}

/// How much harm the call could do. Dangerous calls are confirmed one by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Risk {
    Normal,
    Dangerous,
}

/// Why a call was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    OutsideWorkspace,
    SensitivePath,
    UserDenied,
    SandboxUnavailable,
}

/// What the user answered to an `AskUser` decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserAnswer {
    Approved,
    /// Approved, and later calls with the same tool and the same paths need not
    /// ask again in this session. Never valid for commands and dangerous calls.
    ApprovedForSession,
    Refused,
}

/// Where a proposed call comes from. A refusal is remembered for the task, a
/// grant lasts for the session, and paths are checked against the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallOrigin<'a> {
    pub session_id: &'a str,
    pub task_id: &'a str,
    /// The workspace root, normalized.
    pub workspace: &'a Path,
}

/// Decides every tool call before it runs. Nothing may execute without it.
///
/// Decisions are taken in this order:
/// 1. Any path outside the workspace or on the sensitive list is refused.
/// 2. A call the user already refused in this task is refused again without asking.
/// 3. A dangerous call asks the user, every time.
/// 4. Reading an ordinary file inside the workspace is allowed.
/// 5. Everything else (write, delete, command, network) asks the user.
pub trait PermissionService: Send + Sync {
    /// Decide one proposed call. It is called again right before an approved
    /// call runs, with the paths resolved anew: when the digest no longer
    /// matches, the approval is void and the user is asked again. An approval
    /// is spent by the call it admits.
    fn decide(
        &self,
        origin: &CallOrigin<'_>,
        call: &ToolCall,
        schema_sha256: &str,
        req: &AccessRequest,
    ) -> Decision;
    /// Remember the user's answer to an `AskUser` decision.
    fn record_answer(&self, origin: &CallOrigin<'_>, approval_digest: &str, answer: UserAnswer);
}

/// Bind an approval to exactly one tool call: the SHA-256 of canonical JSON
/// holding the tool name, the SHA-256 of the tool schema, the arguments with
/// sorted keys, and the normalized paths encoded as tagged Unix bytes or
/// Windows UTF-16 code units. The call id is left out on purpose, so that a
/// repeated call is recognized.
pub fn approval_digest(tool: &str, schema_sha256: &str, args: &Value, paths: &[PathBuf]) -> String {
    let mut canonical = String::from("{\"args\":");
    write_sorted_json(args, &mut canonical);
    canonical.push_str(",\"paths\":[");
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            canonical.push(',');
        }
        write_path(path, &mut canonical);
    }
    canonical.push_str("],\"schema_sha256\":");
    canonical.push_str(&json_string(schema_sha256));
    canonical.push_str(",\"tool\":");
    canonical.push_str(&json_string(tool));
    canonical.push('}');
    Sha256::digest(canonical)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Write `value` as compact JSON with every object key in sorted order.
fn write_sorted_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(entries) => {
            let mut keys: Vec<&String> = entries.keys().collect();
            keys.sort_unstable();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(key));
                out.push(':');
                write_sorted_json(&entries[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_sorted_json(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// `text` as a JSON string literal, escaped by serde_json itself.
fn json_string(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

#[cfg(unix)]
fn write_path(path: &Path, out: &mut String) {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    write_path_prefix("unix-bytes", bytes.len(), out);
    write_hex_bytes(bytes, out);
    out.push_str("\"}");
}

#[cfg(windows)]
fn write_path(path: &Path, out: &mut String) {
    use std::os::windows::ffi::OsStrExt;

    let code_units: Vec<u16> = path.as_os_str().encode_wide().collect();
    write_path_prefix("windows-utf16", code_units.len(), out);
    for code_unit in code_units {
        for byte in code_unit.to_be_bytes() {
            write_hex_byte(byte, out);
        }
    }
    out.push_str("\"}");
}

fn write_path_prefix(encoding: &str, length: usize, out: &mut String) {
    out.push_str("{\"encoding\":");
    out.push_str(&json_string(encoding));
    out.push_str(",\"length\":");
    out.push_str(&length.to_string());
    out.push_str(",\"value\":\"");
}

#[cfg(unix)]
fn write_hex_bytes(bytes: &[u8], out: &mut String) {
    for byte in bytes {
        write_hex_byte(*byte, out);
    }
}

fn write_hex_byte(byte: u8, out: &mut String) {
    write_hex_nibble(byte >> 4, out);
    write_hex_nibble(byte & 0x0f, out);
}

fn write_hex_nibble(nibble: u8, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(nibble)]));
}

#[cfg(test)]
mod tests;
