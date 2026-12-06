use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use thalion_core::file_io::{copy_atomically_noclobber_from, create_atomically, write_atomically};
use thalion_core::permission::{is_sensitive_path, normalize_path};
use thalion_core::tool::{
    AccessKind, AccessRequest, CheckpointOp, Effect, EffectState, EffectTarget, FileSnapshot,
    Intent, Tool, ToolCtx, ToolErrorCode, ToolResult, sha256_hex, snapshot_reader,
};
use walkdir::WalkDir;

use crate::registry::{ArtifactStore, ToolRegistry};

const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 500;
const MAX_MOVES: usize = 200;

/// Register all M0-T05a tools, including the session-gated artifact reader.
pub fn register_file_tools(registry: &mut ToolRegistry) -> Result<(), String> {
    registry.register(Arc::new(ReadFileTool))?;
    registry.register(Arc::new(ListDirTool))?;
    registry.register(Arc::new(MoveFilesTool))?;
    registry.register(Arc::new(WriteFileTool))?;
    registry.register(Arc::new(EditFileTool))?;
    registry.register_hidden_until_artifact(Arc::new(ReadArtifactTool {
        artifacts: registry.artifacts(),
    }))?;
    Ok(())
}

struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "description": "Workspace file path"},
                "offset": {"type": "integer", "minimum": 1, "description": "First line number"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 20000, "default": 2000}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn access(&self, args: &Value) -> AccessRequest {
        single_path_access(AccessKind::Read, args)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return error(ToolErrorCode::Cancelled, "File read was cancelled.");
        }
        let path = match resolve_path(ctx, required_string(&args, "path"), false) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => return io_error(error, &path),
        };
        if metadata.len() > MAX_FILE_BYTES
            && !args
                .as_object()
                .is_some_and(|args| args.contains_key("offset") || args.contains_key("limit"))
        {
            return error(
                ToolErrorCode::TooLarge,
                "File exceeds the 10 MB read limit. Specify offset and limit to read a segment.",
            );
        }
        if metadata.len() > MAX_FILE_BYTES {
            return match read_large_paged_file(ctx, &path, &args, metadata.modified().ok()) {
                Ok(content) => success(content),
                Err(result) => result,
            };
        }
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) => return io_error(error, &path),
        };
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        if let Err(error) = file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes) {
            return io_error(error, &path);
        }
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return error(
                ToolErrorCode::TooLarge,
                "File exceeds the 10 MB read limit.",
            );
        }
        ctx.ledger
            .record(&ctx.task_id, &path, &bytes, metadata.modified().ok());
        match format_file_lines(&bytes, &args) {
            Ok(content) => success(content),
            Err(result) => result,
        }
    }
}

struct ListDirTool;

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1},
                "depth": {"type": "integer", "minimum": 1, "maximum": 3, "default": 1}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn access(&self, args: &Value) -> AccessRequest {
        single_path_access(AccessKind::Read, args)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return error(ToolErrorCode::Cancelled, "Directory listing was cancelled.");
        }
        let path = match resolve_path(ctx, required_string(&args, "path"), false) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(1) as usize;
        let mut entries = Vec::new();
        let mut omitted = 0usize;
        for entry in WalkDir::new(&path)
            .follow_links(false)
            .max_depth(depth)
            .sort_by_file_name()
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    let failed_path = error.path().unwrap_or(&path);
                    return io_error(io::Error::other(error.to_string()), failed_path);
                }
            };
            if entry.path() == path {
                continue;
            }
            if entries.len() == MAX_DIRECTORY_ENTRIES {
                omitted += 1;
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(&path)
                .unwrap_or(entry.path())
                .to_string_lossy();
            let file_type = if entry.file_type().is_dir() {
                "dir"
            } else if entry.file_type().is_symlink() {
                "symlink"
            } else {
                "file"
            };
            let sensitive = is_sensitive_path(entry.path());
            if sensitive {
                entries.push(format!("{relative} [{file_type}, sensitive]"));
            } else {
                entries.push(format!("{relative} [{file_type}]"));
            }
        }
        let suffix = if omitted == 0 {
            String::new()
        } else {
            format!("\n{omitted} entries omitted")
        };
        success(format!("{}{suffix}", entries.join("\n")))
    }
}

struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str {
        "write_file"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1},
                "content": {"type": "string"}
            },
            "required": ["path", "content"],
            "additionalProperties": false
        })
    }

    fn access(&self, args: &Value) -> AccessRequest {
        single_path_access(AccessKind::Write, args)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return error(ToolErrorCode::Cancelled, "File write was cancelled.");
        }
        let path = match resolve_path(ctx, required_string(&args, "path"), true) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let replacement = required_string(&args, "content");
        let existing = match read_existing(&path) {
            Ok(existing) => existing,
            Err(result) => return result,
        };
        if existing.is_none() && ctx.ledger.get(&ctx.task_id, &path).is_some() {
            return error(
                ToolErrorCode::Conflict,
                "File changed since it was read. Read it again before writing.",
            );
        }
        if let Some((old_bytes, metadata)) = &existing
            && !matches_read_snapshot(ctx, &path, old_bytes, metadata)
        {
            return error(
                ToolErrorCode::Conflict,
                "File changed since it was read. Read it again before writing.",
            );
        }
        let expected = existing
            .as_ref()
            .map(|(bytes, metadata)| FileSnapshot::from_bytes(bytes, metadata.modified().ok()));
        let before = existing.as_ref().map(|(bytes, _)| sha256_hex(bytes));
        let replacement = match encode_preserving_format(
            replacement,
            existing.as_ref().map(|(bytes, _)| bytes.as_slice()),
        ) {
            Ok(bytes) => bytes,
            Err(result) => return result,
        };
        match persist_write(
            ctx,
            "write_file",
            &path,
            before,
            expected,
            &replacement,
            existing.as_ref().map(|(_, metadata)| metadata),
        ) {
            Ok(()) => success(format!(
                "Wrote {} bytes to {}.",
                replacement.len(),
                path.display()
            )),
            Err(result) => result,
        }
    }
}

struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1},
                "old_string": {"type": "string", "minLength": 1},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean", "default": false}
            },
            "required": ["path", "old_string", "new_string"],
            "additionalProperties": false
        })
    }

    fn access(&self, args: &Value) -> AccessRequest {
        single_path_access(AccessKind::Write, args)
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return error(ToolErrorCode::Cancelled, "File edit was cancelled.");
        }
        let path = match resolve_path(ctx, required_string(&args, "path"), true) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let (original, metadata) = match read_existing(&path) {
            Ok(Some(existing)) => existing,
            Ok(None) if ctx.ledger.get(&ctx.task_id, &path).is_some() => {
                return error(
                    ToolErrorCode::Conflict,
                    "File changed since it was read. Read it again before editing.",
                );
            }
            Ok(None) => return error(ToolErrorCode::NotFound, "File does not exist."),
            Err(result) => return result,
        };
        if !matches_read_snapshot(ctx, &path, &original, &metadata) {
            return error(
                ToolErrorCode::Conflict,
                "File changed since it was read. Read it again before editing.",
            );
        }
        let Some((text, has_bom, line_ending)) = decode_text(&original) else {
            return error(ToolErrorCode::BinaryFile, "File is not valid UTF-8 text.");
        };
        let old_string = required_string(&args, "old_string");
        let new_string = required_string(&args, "new_string");
        let old_string = normalize_newlines(old_string);
        let new_string = normalize_newlines(new_string);
        let occurrences = text.match_indices(&old_string).count();
        if occurrences == 0 {
            return error(
                ToolErrorCode::NoMatch,
                "old_string does not occur in the file.",
            );
        }
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if occurrences > 1 && !replace_all {
            return error(
                ToolErrorCode::AmbiguousMatch,
                "old_string occurs more than once. Use replace_all or a more specific string.",
            );
        }
        let edited = if replace_all {
            text.replace(&old_string, &new_string)
        } else {
            text.replacen(&old_string, &new_string, 1)
        };
        let bytes = encode_text(&edited, has_bom, line_ending);
        let before = sha256_hex(&original);
        let expected = FileSnapshot::from_bytes(&original, metadata.modified().ok());
        match persist_write(
            ctx,
            "edit_file",
            &path,
            Some(before),
            Some(expected),
            &bytes,
            Some(&metadata),
        ) {
            Ok(()) => success(format!("Edited {}.", path.display())),
            Err(result) => result,
        }
    }
}

struct ReadArtifactTool {
    artifacts: Arc<ArtifactStore>,
}

#[async_trait]
impl Tool for ReadArtifactTool {
    fn name(&self) -> &str {
        "read_artifact"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "minLength": 1},
                "offset": {"type": "integer", "minimum": 0, "default": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 65536, "default": 16384}
            },
            "required": ["id"],
            "additionalProperties": false
        })
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Read,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return error(ToolErrorCode::Cancelled, "Artifact read was cancelled.");
        }
        let id = required_string(&args, "id");
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(16_384) as usize;
        match self.artifacts.read(&ctx.session_id, id, offset, limit) {
            Some(bytes) => success(String::from_utf8_lossy(&bytes).into_owned()),
            None => error(
                ToolErrorCode::NotFound,
                "Artifact was not found in this session.",
            ),
        }
    }
}

struct MoveFilesTool;

#[async_trait]
impl Tool for MoveFilesTool {
    fn name(&self) -> &str {
        "move_files"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "moves": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_MOVES,
                    "items": {
                        "type": "object",
                        "properties": {
                            "from": {"type": "string", "minLength": 1},
                            "to": {"type": "string", "minLength": 1}
                        },
                        "required": ["from", "to"],
                        "additionalProperties": false
                    }
                },
                "on_conflict": {"type": "string", "enum": ["skip"], "default": "skip"}
            },
            "required": ["moves"],
            "additionalProperties": false
        })
    }

    fn access(&self, args: &Value) -> AccessRequest {
        let mut paths = Vec::new();
        for movement in args
            .get("moves")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for field in ["from", "to"] {
                if let Some(value) = movement.get(field).and_then(Value::as_str) {
                    paths.push(PathBuf::from(value));
                }
            }
        }
        AccessRequest {
            kind: AccessKind::Write,
            paths,
            argv: None,
        }
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return error(ToolErrorCode::Cancelled, "File move was cancelled.");
        }
        let movements = args
            .get("moves")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut resolved = Vec::with_capacity(movements.len());
        for (index, movement) in movements.iter().enumerate() {
            let from = match resolve_path(ctx, required_string(movement, "from"), false) {
                Ok(path) => path,
                Err(result) => return with_context(result, &format!("moves[{index}].from")),
            };
            let to = match resolve_path(ctx, required_string(movement, "to"), true) {
                Ok(path) => path,
                Err(result) => return with_context(result, &format!("moves[{index}].to")),
            };
            if from == to {
                return error(
                    ToolErrorCode::Conflict,
                    format!("moves[{index}] has the same source and target."),
                );
            }
            resolved.push((from, to));
        }

        let mut sources = Vec::with_capacity(resolved.len());
        let mut targets = Vec::with_capacity(resolved.len());
        let mut skipped = Vec::new();
        for (from, to) in &resolved {
            if to.exists() {
                skipped.push((from.clone(), to.clone()));
                continue;
            }
            let metadata = match fs::metadata(from) {
                Ok(metadata) => metadata,
                Err(error) => return io_error(error, from),
            };
            let source = match File::open(from)
                .and_then(|file| snapshot_reader(file, metadata.modified().ok(), |_| {}))
            {
                Ok(snapshot) => snapshot,
                Err(error) => return io_error(error, from),
            };
            sources.push((from.clone(), source, metadata));
            targets.push(to.clone());
        }

        let directories = missing_directories(&targets);

        let mut target_effects = sources
            .iter()
            .zip(&targets)
            .flat_map(|((from, snapshot, _), to)| {
                [
                    EffectTarget {
                        path: from.clone(),
                        before_sha256: Some(snapshot.sha256.clone()),
                        after_sha256: None,
                    },
                    EffectTarget {
                        path: to.clone(),
                        before_sha256: None,
                        after_sha256: None,
                    },
                ]
            })
            .collect::<Vec<_>>();
        target_effects.extend(directories.iter().map(|path| EffectTarget {
            path: path.clone(),
            before_sha256: None,
            after_sha256: None,
        }));
        for (from, _, _) in &sources {
            if let Err(checkpoint_error) =
                ctx.checkpoints
                    .checkpoint(&ctx.task_id, from, CheckpointOp::Move)
            {
                return error(
                    ToolErrorCode::IoError,
                    format!("Could not create restore point: {checkpoint_error}"),
                );
            }
        }
        for directory in &directories {
            if let Err(checkpoint_error) =
                ctx.checkpoints
                    .checkpoint(&ctx.task_id, directory, CheckpointOp::Create)
            {
                return error(
                    ToolErrorCode::IoError,
                    format!("Could not create restore point for directory: {checkpoint_error}"),
                );
            }
        }
        for target in &targets {
            if let Err(checkpoint_error) =
                ctx.checkpoints
                    .checkpoint(&ctx.task_id, target, CheckpointOp::Create)
            {
                return error(
                    ToolErrorCode::IoError,
                    format!("Could not create restore point for destination: {checkpoint_error}"),
                );
            }
        }
        let Some(invocation) = ctx.ledger.current_invocation() else {
            return error(
                ToolErrorCode::PermissionDenied,
                "Tool invocation was not authorized.",
            );
        };
        let intent = Intent {
            tool: "move_files".to_owned(),
            tool_call_id: invocation.0.clone(),
            approval_digest: invocation.1.clone(),
            targets: target_effects.clone(),
        };
        if let Err(checkpoint_error) = ctx.checkpoints.log_intent(&ctx.task_id, &intent) {
            return error(
                ToolErrorCode::IoError,
                format!("Could not record the intended move: {checkpoint_error}"),
            );
        }

        let mut moved = Vec::new();
        let mut failures = Vec::new();
        let mut created_directories = Vec::new();
        for ((from, snapshot, metadata), to) in sources.iter().zip(&targets) {
            if ctx.cancel.is_cancelled() {
                failures.push(format!("{}: cancelled", from.display()));
                break;
            }
            if let Err(error) = create_missing_directories(to, &mut created_directories) {
                failures.push(format!("{}: {error}", to.display()));
                continue;
            }
            if to.exists() {
                skipped.push((from.clone(), to.clone()));
                continue;
            }
            let current = match fs::metadata(from).and_then(|metadata| {
                File::open(from)
                    .and_then(|file| snapshot_reader(file, metadata.modified().ok(), |_| {}))
            }) {
                Ok(current) => current,
                Err(error) => {
                    failures.push(format!("{}: {error}", from.display()));
                    continue;
                }
            };
            if &current != snapshot {
                failures.push(format!(
                    "{}: conflict, source changed during move",
                    from.display()
                ));
                continue;
            }
            match move_preserving_permissions(from, to, metadata) {
                Ok(()) => moved.push((from.clone(), to.clone(), snapshot.clone())),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    skipped.push((from.clone(), to.clone()));
                }
                Err(error) => failures.push(format!("{}: {error}", to.display())),
            }
        }
        let effect_targets = moved
            .iter()
            .flat_map(|(from, to, snapshot)| {
                [
                    EffectTarget {
                        path: from.clone(),
                        before_sha256: Some(snapshot.sha256.clone()),
                        after_sha256: None,
                    },
                    EffectTarget {
                        path: to.clone(),
                        before_sha256: None,
                        after_sha256: Some(snapshot.sha256.clone()),
                    },
                ]
            })
            .collect::<Vec<_>>();
        let mut effect_targets = effect_targets;
        effect_targets.extend(created_directories.iter().map(|path| EffectTarget {
            path: path.clone(),
            before_sha256: None,
            after_sha256: None,
        }));
        let state =
            if moved.len() == resolved.len() && created_directories.len() == directories.len() {
                EffectState::Applied
            } else if moved.is_empty() && created_directories.is_empty() {
                EffectState::NoneApplied
            } else {
                EffectState::Partial
            };
        if let Err(checkpoint_error) = ctx.checkpoints.log_effect(
            &ctx.task_id,
            &Effect {
                tool_call_id: invocation.0,
                state,
                targets: effect_targets,
            },
        ) {
            return error(
                ToolErrorCode::IoError,
                format!("Could not record move results: {checkpoint_error}"),
            );
        }
        let mut lines = vec![format!(
            "moved {}, skipped {}, failed {}",
            moved.len(),
            skipped.len(),
            failures.len()
        )];
        lines.extend(
            moved
                .iter()
                .map(|(from, to, _)| format!("moved {} -> {}", from.display(), to.display())),
        );
        lines.extend(skipped.iter().map(|(from, to)| {
            format!(
                "skipped {} -> {} (destination exists)",
                from.display(),
                to.display()
            )
        }));
        lines.extend(failures);
        for (from, to, snapshot) in &moved {
            ctx.ledger.remove(&ctx.task_id, from);
            let mut moved_snapshot = snapshot.clone();
            let modified = fs::metadata(to)
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            moved_snapshot.set_modified(modified);
            ctx.ledger.record_snapshot(&ctx.task_id, to, moved_snapshot);
        }
        success(lines.join("\n"))
    }
}

fn single_path_access(kind: AccessKind, args: &Value) -> AccessRequest {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .into_iter()
        .collect();
    AccessRequest {
        kind,
        paths: path,
        argv: None,
    }
}

fn resolve_path(ctx: &ToolCtx, raw: &str, allow_missing: bool) -> Result<PathBuf, ToolResult> {
    let requested = Path::new(raw);
    let normalized = normalize_path(requested, &ctx.workspace).ok_or_else(|| {
        error(
            ToolErrorCode::NotFound,
            format!("Path could not be resolved: {raw}"),
        )
    })?;
    if !normalized.starts_with(&ctx.workspace) {
        return Err(error(
            ToolErrorCode::PermissionDenied,
            "Path resolves outside the workspace.",
        ));
    }
    if is_sensitive_path(&normalized) {
        return Err(error(
            ToolErrorCode::PermissionDenied,
            "Sensitive paths are not available to file tools.",
        ));
    }
    if !allow_missing && !normalized.exists() {
        return Err(error(
            ToolErrorCode::NotFound,
            format!("Path does not exist: {raw}"),
        ));
    }
    Ok(normalized)
}

fn required_string<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn format_file_lines(bytes: &[u8], args: &Value) -> Result<String, ToolResult> {
    let Some((text, _, _)) = decode_text(bytes) else {
        return Err(error(
            ToolErrorCode::BinaryFile,
            "File is not valid UTF-8 text.",
        ));
    };
    let all_lines = text.split_terminator('\n').collect::<Vec<_>>();
    let total_lines = all_lines.len();
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .saturating_sub(1) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2_000) as usize;
    let lines = all_lines
        .iter()
        .enumerate()
        .skip(offset)
        .take(limit)
        .map(|(index, line)| {
            format!(
                "{:>6}\t{}",
                index + 1,
                line.strip_suffix('\r').unwrap_or(line)
            )
        });
    let content = lines.collect::<Vec<_>>().join("\n");
    Ok(format!("{content}\n\n{total_lines} lines total"))
}

fn read_large_paged_file(
    ctx: &ToolCtx,
    path: &Path,
    args: &Value,
    modified: Option<std::time::SystemTime>,
) -> Result<String, ToolResult> {
    let file = File::open(path).map_err(|error| io_error(error, path))?;
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .saturating_sub(1) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2_000) as usize;
    let mut page = PagedFileLines::new(offset, limit);
    ctx.ledger
        .record_stream(&ctx.task_id, path, file, modified, |chunk| {
            page.consume(chunk)
        })
        .map_err(|error| io_error(error, path))?;
    match page.finish() {
        Ok(content) => Ok(content),
        Err(result) => {
            ctx.ledger.remove(&ctx.task_id, path);
            Err(result)
        }
    }
}

struct PagedFileLines {
    offset: usize,
    end: usize,
    line_number: usize,
    line_buffer: Vec<u8>,
    selected_lines: Vec<String>,
    utf8_pending: Vec<u8>,
    last_byte: Option<u8>,
    invalid_utf8: bool,
    selected_line_too_large: bool,
    too_large: bool,
}

impl PagedFileLines {
    fn new(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            end: offset.saturating_add(limit),
            line_number: 0,
            line_buffer: Vec::new(),
            selected_lines: Vec::new(),
            utf8_pending: Vec::new(),
            last_byte: None,
            invalid_utf8: false,
            selected_line_too_large: false,
            too_large: false,
        }
    }

    fn consume(&mut self, chunk: &[u8]) {
        self.validate_utf8(chunk);
        for byte in chunk {
            self.last_byte = Some(*byte);
            if *byte == b'\n' {
                self.finish_line();
                self.line_number += 1;
            } else if self.is_selected_line() && !self.selected_line_too_large {
                if self.line_buffer.len() as u64 == MAX_FILE_BYTES {
                    self.selected_line_too_large = true;
                    self.too_large = true;
                    self.line_buffer.clear();
                } else {
                    self.line_buffer.push(*byte);
                }
            }
        }
    }

    fn validate_utf8(&mut self, chunk: &[u8]) {
        if self.invalid_utf8 {
            return;
        }
        let mut candidate = std::mem::take(&mut self.utf8_pending);
        candidate.extend_from_slice(chunk);
        match std::str::from_utf8(&candidate) {
            Ok(_) => {}
            Err(error) if error.error_len().is_none() => {
                self.utf8_pending = candidate[error.valid_up_to()..].to_vec();
            }
            Err(_) => self.invalid_utf8 = true,
        }
    }

    fn is_selected_line(&self) -> bool {
        self.line_number >= self.offset && self.line_number < self.end
    }

    fn finish_line(&mut self) {
        if self.is_selected_line() && !self.selected_line_too_large {
            if self.line_buffer.ends_with(b"\r") {
                self.line_buffer.pop();
            }
            if self.line_number == 0 && self.line_buffer.starts_with(&[0xef, 0xbb, 0xbf]) {
                self.line_buffer.drain(..3);
            }
            match String::from_utf8(std::mem::take(&mut self.line_buffer)) {
                Ok(line) => self
                    .selected_lines
                    .push(format!("{:>6}\t{line}", self.line_number + 1)),
                Err(_) => self.invalid_utf8 = true,
            }
        }
        self.line_buffer.clear();
        self.selected_line_too_large = false;
    }

    fn finish(mut self) -> Result<String, ToolResult> {
        if !self.utf8_pending.is_empty() {
            self.invalid_utf8 = true;
        }
        if self.last_byte.is_some_and(|byte| byte != b'\n') {
            self.finish_line();
            self.line_number += 1;
        }
        if self.invalid_utf8 {
            return Err(error(
                ToolErrorCode::BinaryFile,
                "File is not valid UTF-8 text.",
            ));
        }
        if self.too_large {
            return Err(error(
                ToolErrorCode::TooLarge,
                "A selected line exceeds the 10 MB read limit.",
            ));
        }
        Ok(format!(
            "{}\n\n{} lines total",
            self.selected_lines.join("\n"),
            self.line_number
        ))
    }
}

fn decode_text(bytes: &[u8]) -> Option<(String, bool, LineEnding)> {
    let (content, has_bom) = if let Some(content) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        (content, true)
    } else {
        (bytes, false)
    };
    let text = std::str::from_utf8(content).ok()?.to_owned();
    let crlf = text.matches("\r\n").count();
    let bare_lf = text.matches('\n').count().saturating_sub(crlf);
    let line_ending = if crlf > bare_lf {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    };
    Some((normalize_newlines(&text), has_bom, line_ending))
}

#[derive(Clone, Copy)]
enum LineEnding {
    Lf,
    CrLf,
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn encode_text(text: &str, has_bom: bool, line_ending: LineEnding) -> Vec<u8> {
    let normalized = normalize_newlines(text);
    let encoded = match line_ending {
        LineEnding::Lf => normalized,
        LineEnding::CrLf => normalized.replace('\n', "\r\n"),
    };
    let mut bytes = Vec::with_capacity(encoded.len() + usize::from(has_bom) * 3);
    if has_bom {
        bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
    }
    bytes.extend_from_slice(encoded.as_bytes());
    bytes
}

fn encode_preserving_format(content: &str, previous: Option<&[u8]>) -> Result<Vec<u8>, ToolResult> {
    let (has_bom, line_ending) = if let Some(previous) = previous {
        let Some((_, has_bom, line_ending)) = decode_text(previous) else {
            return Err(error(
                ToolErrorCode::BinaryFile,
                "Existing file is not valid UTF-8 text.",
            ));
        };
        (has_bom, line_ending)
    } else {
        (content.starts_with('\u{feff}'), LineEnding::Lf)
    };
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    Ok(encode_text(content, has_bom, line_ending))
}

fn read_existing(path: &Path) -> Result<Option<(Vec<u8>, Metadata)>, ToolResult> {
    match fs::metadata(path) {
        Ok(metadata) => {
            if metadata.len() > MAX_FILE_BYTES {
                return Err(error(
                    ToolErrorCode::TooLarge,
                    "File exceeds the 10 MB write limit.",
                ));
            }
            let file = File::open(path).map_err(|error| io_error(error, path))?;
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            file.take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| io_error(error, path))?;
            if bytes.len() as u64 > MAX_FILE_BYTES {
                return Err(error(
                    ToolErrorCode::TooLarge,
                    "File exceeds the 10 MB write limit.",
                ));
            }
            Ok(Some((bytes, metadata)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error, path)),
    }
}

fn matches_read_snapshot(ctx: &ToolCtx, path: &Path, bytes: &[u8], metadata: &Metadata) -> bool {
    let Some(recorded) = ctx.ledger.get(&ctx.task_id, path) else {
        return false;
    };
    let current = FileSnapshot::from_bytes(bytes, metadata.modified().ok());
    recorded.sha256 == current.sha256
        && recorded.mtime_unix_nanos == current.mtime_unix_nanos
        && recorded.len == current.len
}

fn persist_write(
    ctx: &ToolCtx,
    tool: &str,
    path: &Path,
    before: Option<String>,
    expected: Option<FileSnapshot>,
    bytes: &[u8],
    metadata: Option<&Metadata>,
) -> Result<(), ToolResult> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(error(
            ToolErrorCode::TooLarge,
            "Write content exceeds the 10 MB file limit.",
        ));
    }
    let Some((tool_call_id, approval_digest)) = ctx.ledger.current_invocation() else {
        return Err(error(
            ToolErrorCode::PermissionDenied,
            "Tool invocation was not authorized.",
        ));
    };
    let op = if before.is_some() {
        CheckpointOp::Modify
    } else {
        CheckpointOp::Create
    };
    ctx.checkpoints
        .checkpoint(&ctx.task_id, path, op)
        .map_err(|checkpoint_error| {
            error(
                ToolErrorCode::IoError,
                format!("Could not create restore point: {checkpoint_error}"),
            )
        })?;
    let before_hash = before.clone();
    let intent = Intent {
        tool: tool.to_owned(),
        tool_call_id: tool_call_id.clone(),
        approval_digest,
        targets: vec![EffectTarget {
            path: path.to_path_buf(),
            before_sha256: before,
            after_sha256: None,
        }],
    };
    ctx.checkpoints
        .log_intent(&ctx.task_id, &intent)
        .map_err(|checkpoint_error| {
            error(
                ToolErrorCode::IoError,
                format!("Could not record the intended write: {checkpoint_error}"),
            )
        })?;
    let current = match read_existing(path) {
        Ok(current) => current,
        Err(result) => {
            record_no_effect(ctx, &tool_call_id, path, before_hash.clone());
            return Err(result);
        }
    };
    let unchanged = match (&expected, &current) {
        (Some(expected), Some((bytes, metadata))) => {
            let current = FileSnapshot::from_bytes(bytes, metadata.modified().ok());
            expected == &current
        }
        (None, None) => true,
        _ => false,
    };
    if !unchanged {
        record_no_effect(ctx, &tool_call_id, path, before_hash.clone());
        return Err(error(
            ToolErrorCode::Conflict,
            "File changed during authorization. Read it again before writing.",
        ));
    }
    if ctx.cancel.is_cancelled() {
        record_no_effect(ctx, &tool_call_id, path, before_hash.clone());
        return Err(error(ToolErrorCode::Cancelled, "File write was cancelled."));
    }
    let permissions = metadata.map(|metadata| metadata.permissions());
    let write_result = if before_hash.is_some() {
        write_atomically(path, bytes, permissions)
    } else {
        create_atomically(path, bytes, permissions)
    };
    if let Err(write_error) = write_result {
        record_no_effect(ctx, &tool_call_id, path, before_hash);
        if write_error.kind() == io::ErrorKind::AlreadyExists {
            return Err(error(
                ToolErrorCode::Conflict,
                "A file appeared at the target path during the write.",
            ));
        }
        return Err(io_error(write_error, path));
    }
    let after_hash = sha256_hex(bytes);
    ctx.checkpoints
        .log_effect(
            &ctx.task_id,
            &Effect {
                tool_call_id: tool_call_id.clone(),
                state: EffectState::Applied,
                targets: vec![EffectTarget {
                    path: path.to_path_buf(),
                    before_sha256: before_hash,
                    after_sha256: Some(after_hash),
                }],
            },
        )
        .map_err(|checkpoint_error| {
            error(
                ToolErrorCode::IoError,
                format!(
                    "File was written but its result could not be recorded: {checkpoint_error}"
                ),
            )
        })?;
    let modified = fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());
    ctx.ledger.record(&ctx.task_id, path, bytes, modified);
    Ok(())
}

fn record_no_effect(ctx: &ToolCtx, tool_call_id: &str, path: &Path, before_sha256: Option<String>) {
    let _ = ctx.checkpoints.log_effect(
        &ctx.task_id,
        &Effect {
            tool_call_id: tool_call_id.to_owned(),
            state: EffectState::NoneApplied,
            targets: vec![EffectTarget {
                path: path.to_path_buf(),
                before_sha256,
                after_sha256: None,
            }],
        },
    );
}

fn missing_directories(targets: &[PathBuf]) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    for target in targets {
        let Some(mut parent) = target.parent() else {
            continue;
        };
        while !parent.exists() {
            directories.push(parent.to_path_buf());
            let Some(next) = parent.parent() else {
                break;
            };
            parent = next;
        }
    }
    directories.sort();
    directories.dedup();
    directories.sort_by_key(|path| path.components().count());
    directories
}

fn create_missing_directories(
    target: &Path,
    created_directories: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let Some(parent) = target.parent() else {
        return Err(io::Error::other("target has no parent directory"));
    };
    let mut missing = Vec::new();
    let mut current = parent;
    while !current.exists() {
        missing.push(current.to_path_buf());
        let Some(next) = current.parent() else {
            break;
        };
        current = next;
    }
    for directory in missing.iter().rev() {
        match fs::create_dir(directory) {
            Ok(()) => created_directories.push(directory.clone()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && directory.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn move_preserving_permissions(from: &Path, to: &Path, metadata: &Metadata) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => match fs::remove_file(from) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(to);
                Err(error)
            }
        },
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let permissions = metadata.permissions();
            let source = File::open(from)?;
            copy_atomically_noclobber_from(to, source, Some(permissions))?;
            if let Err(error) = fs::remove_file(from) {
                let _ = fs::remove_file(to);
                return Err(error);
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn success(content: String) -> ToolResult {
    ToolResult {
        content,
        is_error: false,
        error_code: None,
        artifact_id: None,
    }
}

fn error(code: ToolErrorCode, message: impl Into<String>) -> ToolResult {
    ToolResult {
        content: message.into(),
        is_error: true,
        error_code: Some(code),
        artifact_id: None,
    }
}

fn io_error(io_error: io::Error, path: &Path) -> ToolResult {
    let code = if io_error.kind() == io::ErrorKind::NotFound {
        ToolErrorCode::NotFound
    } else {
        ToolErrorCode::IoError
    };
    error(code, format!("{}: {io_error}", path.display()))
}

fn with_context(mut result: ToolResult, context: &str) -> ToolResult {
    result.content = format!("{context}: {}", result.content);
    result
}
