//! Tool-result sizing and the durable, session-scoped artifact store.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::telemetry::redact;
use crate::tool::{ResultKind, ToolResult, new_tool_id, sha256_hex};

/// Results below this many bytes are sent unchanged.
pub const INLINE_LIMIT_BYTES: usize = 2_048;
/// Results above this many bytes are stored as an artifact.
pub const ARTIFACT_LIMIT_BYTES: usize = 65_536;
/// The head and tail kept for a trimmed result.
pub const EDGE_BYTES: usize = 1_024;

/// A graded result and the metadata that belongs in `tool_finished`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradedToolResult {
    pub result: ToolResult,
    pub kind: ResultKind,
    pub bytes: u64,
}

/// Why reading an artifact failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactReadError {
    NotFound,
    InvalidOffset { next_valid_offset: usize },
    LimitTooSmall { required: usize },
}

/// A durable store rooted below `THALION_HOME`.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl Default for ArtifactStore {
    fn default() -> Self {
        Self::at(std::env::temp_dir().join(format!("thalion-artifacts-{}", new_tool_id())))
    }
}

impl ArtifactStore {
    /// Root artifacts below `home/artifacts`.
    pub fn at(home: impl AsRef<Path>) -> Self {
        Self {
            root: home.as_ref().join("artifacts"),
        }
    }

    /// Store one tool result and return its artifact ID.
    pub fn store(
        &self,
        session_id: &str,
        tool_call_id: &str,
        content: &str,
        workspace: &Path,
    ) -> io::Result<String> {
        let id = artifact_id_for_tool_call(tool_call_id);
        let directory = self.session_directory(session_id);
        fs::create_dir_all(&directory)?;
        let path = directory.join(format!("{id}.txt"));
        let redacted = redact(content, workspace);
        let temporary = directory.join(format!(".{id}.{}.tmp", new_tool_id()));
        if let Err(error) = fs::write(&temporary, redacted.as_bytes()) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        match fs::hard_link(&temporary, &path) {
            Ok(()) => {
                fs::remove_file(&temporary)?;
                Ok(id)
            }
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                if error.kind() == io::ErrorKind::AlreadyExists
                    && fs::read(&path).is_ok_and(|stored| stored == redacted.as_bytes())
                {
                    Ok(id)
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Read a UTF-8 page from an artifact in the same session.
    pub fn read(
        &self,
        session_id: &str,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<u8>, ArtifactReadError> {
        if !valid_artifact_id(id) {
            return Err(ArtifactReadError::NotFound);
        }
        let path = self.session_directory(session_id).join(format!("{id}.txt"));
        let bytes = fs::read(path).map_err(|_| ArtifactReadError::NotFound)?;
        if offset > bytes.len() {
            return Err(ArtifactReadError::NotFound);
        }
        let content = std::str::from_utf8(&bytes).map_err(|_| ArtifactReadError::NotFound)?;
        if !content.is_char_boundary(offset) {
            let next_valid_offset = (offset.saturating_add(1)..=bytes.len())
                .find(|index| content.is_char_boundary(*index))
                .unwrap_or(bytes.len());
            return Err(ArtifactReadError::InvalidOffset { next_valid_offset });
        }
        if offset == bytes.len() {
            return Ok(Vec::new());
        }
        let requested_end = offset.saturating_add(limit).min(bytes.len());
        let end = (offset..=requested_end)
            .rev()
            .find(|index| content.is_char_boundary(*index))
            .unwrap_or(offset);
        if end == offset {
            let next_end = (offset.saturating_add(1)..=bytes.len())
                .find(|index| content.is_char_boundary(*index))
                .unwrap_or(bytes.len());
            return Err(ArtifactReadError::LimitTooSmall {
                required: next_end.saturating_sub(offset),
            });
        }
        Ok(bytes[offset..end].to_vec())
    }

    /// Whether this session has at least one artifact.
    pub fn has_artifact(&self, session_id: &str) -> bool {
        let Ok(entries) = fs::read_dir(self.session_directory(session_id)) else {
            return false;
        };
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".txt"))
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
    }

    /// Return the artifact path for a tool call, when it exists.
    pub fn artifact_path_for_tool_call(
        &self,
        session_id: &str,
        tool_call_id: &str,
    ) -> Option<PathBuf> {
        let path = self
            .session_directory(session_id)
            .join(format!("{}.txt", artifact_id_for_tool_call(tool_call_id)));
        path.is_file().then_some(path)
    }

    fn session_directory(&self, session_id: &str) -> PathBuf {
        self.root.join(sha256_hex(session_id.as_bytes()))
    }
}

/// The stable artifact ID for one tool call.
pub fn artifact_id_for_tool_call(tool_call_id: &str) -> String {
    sha256_hex(tool_call_id.as_bytes())
}

fn valid_artifact_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Grade one result exactly once, before it enters the history.
pub fn grade_tool_result(
    session_id: &str,
    tool_call_id: &str,
    mut result: ToolResult,
    artifacts: &ArtifactStore,
    workspace: &Path,
) -> io::Result<GradedToolResult> {
    let original_bytes = result.content.len();
    if original_bytes < INLINE_LIMIT_BYTES {
        return Ok(GradedToolResult {
            result,
            kind: ResultKind::Inline,
            bytes: original_bytes as u64,
        });
    }
    if original_bytes > ARTIFACT_LIMIT_BYTES {
        let artifact_id = artifacts.store(session_id, tool_call_id, &result.content, workspace)?;
        result.content = format!(
            "Result contained {original_bytes} bytes and was stored as artifact {artifact_id}. Use read_artifact with an offset and limit to read it."
        );
        result.artifact_id = Some(artifact_id);
        return Ok(GradedToolResult {
            bytes: result.content.len() as u64,
            result,
            kind: ResultKind::Artifact,
        });
    }

    let (head, tail, omitted) = head_and_tail(&result.content, EDGE_BYTES);
    result.content = format!("{head}\n\n{omitted} bytes omitted\n\n{tail}");
    Ok(GradedToolResult {
        bytes: result.content.len() as u64,
        result,
        kind: ResultKind::Trimmed,
    })
}

fn head_and_tail(content: &str, bytes_each: usize) -> (&str, &str, usize) {
    let bytes = content.as_bytes();
    let mut head_end = bytes_each.min(bytes.len());
    while !content.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = bytes.len().saturating_sub(bytes_each);
    while tail_start < bytes.len() && !content.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    (
        &content[..head_end],
        &content[tail_start..],
        tail_start - head_end,
    )
}

#[cfg(test)]
mod tests;
