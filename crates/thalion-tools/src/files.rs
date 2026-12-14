use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::fs::{Dir, File as CapFile, Metadata, OpenOptions, Permissions};
use cap_std::time::SystemTime as CapSystemTime;
use serde_json::{Value, json};
use thalion_core::context::tool_output::{ArtifactReadError, ArtifactStore};
use thalion_core::permission::is_sensitive_path;
use thalion_core::tool::{
    AccessKind, AccessRequest, CheckpointOp, Effect, EffectState, EffectTarget, FileSnapshot,
    Intent, Tool, ToolCtx, ToolErrorCode, ToolResult, new_tool_id, sha256_hex, snapshot_reader,
};

use crate::registry::ToolRegistry;

pub(crate) mod project;

const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 500;
const MAX_MOVES: usize = 200;
const MAX_READ_PAGE_BYTES: usize = 12 * 1024;
const READ_PAGE_FOOTER_RESERVE_BYTES: usize = 160;

struct WorkspaceFs<'a> {
    root: &'a Dir,
    root_path: &'a Path,
}

impl<'a> WorkspaceFs<'a> {
    fn new(ctx: &'a ToolCtx) -> Self {
        Self {
            root: &ctx.workspace_dir,
            root_path: &ctx.workspace,
        }
    }

    fn root_path(&self) -> &Path {
        self.root_path
    }

    fn relative_path(&self, path: &Path) -> io::Result<PathBuf> {
        let relative = path
            .strip_prefix(self.root_path)
            .map(Path::to_path_buf)
            .map_err(|_| {
                io::Error::new(io::ErrorKind::PermissionDenied, "path is outside workspace")
            })?;
        if relative.as_os_str().is_empty() {
            Ok(PathBuf::from("."))
        } else {
            Ok(relative)
        }
    }

    fn open(&self, path: &Path) -> io::Result<CapFile> {
        let (parent, name) = self.parent_and_name(path)?;
        open_regular(&parent, &name)
    }

    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let metadata = self.symlink_metadata(path)?;
        if metadata.file_type().is_symlink() {
            return Err(symlink_access_denied());
        }
        Ok(metadata)
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
        let relative = self.relative_path(path)?;
        let Some(file_name) = relative.file_name() else {
            return self.root.metadata(".");
        };
        let parent_path = relative
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = self.open_relative_dir(parent_path)?;
        parent.symlink_metadata(file_name)
    }

    fn open_dir(&self, path: &Path) -> io::Result<Dir> {
        self.open_relative_dir(&self.relative_path(path)?)
    }

    fn open_relative_dir(&self, relative: &Path) -> io::Result<Dir> {
        let mut directory = self.root.open_dir(".")?;
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(name) => {
                    directory = match directory.open_dir_nofollow(name) {
                        Ok(directory) => directory,
                        Err(_error)
                            if directory
                                .symlink_metadata(name)
                                .is_ok_and(|metadata| metadata.file_type().is_symlink()) =>
                        {
                            return Err(symlink_access_denied());
                        }
                        Err(error) => return Err(error),
                    };
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "path is outside workspace",
                    ));
                }
            }
        }
        Ok(directory)
    }

    fn parent_and_name(&self, path: &Path) -> io::Result<(Dir, PathBuf)> {
        let relative = self.relative_path(path)?;
        let file_name = relative.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::PermissionDenied, "path has no file name")
        })?;
        let parent_path = relative
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        Ok((
            self.open_relative_dir(parent_path)?,
            PathBuf::from(file_name),
        ))
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        match self.symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    fn atomic_write_with<F>(
        &self,
        path: &Path,
        permissions: Option<Permissions>,
        expected: Option<&FileSnapshot>,
        write_bytes: F,
    ) -> io::Result<()>
    where
        F: FnOnce(&mut CapFile) -> io::Result<()>,
    {
        let stage = write_stage_path(path);
        self.atomic_write_prepared(path, &stage, permissions, expected, write_bytes, |_| Ok(()))
            .map_err(|failure| failure.error)
    }

    fn atomic_write_prepared<T>(
        &self,
        path: &Path,
        stage: &Path,
        permissions: Option<Permissions>,
        expected: Option<&FileSnapshot>,
        write_bytes: impl FnOnce(&mut CapFile) -> io::Result<()>,
        before_publish: impl FnOnce(&mut CapFile) -> io::Result<T>,
    ) -> Result<T, WriteFailure> {
        let (parent, file_name) = self.parent_and_name(path)?;
        let stage_name = Path::new(
            stage
                .file_name()
                .ok_or_else(|| io::Error::other("missing write stage name"))?,
        );
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = parent.open_with(stage_name, &options)?;
        let publish: io::Result<T> = (|| {
            write_bytes(&mut file)?;
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            file.sync_all()?;
            let proof = before_publish(&mut file)?;
            if let Some(expected) = expected {
                verify_write_target(&parent, &file_name, expected)?;
            }
            verify_stage_name(&parent, stage_name, &file)?;
            if expected.is_some() {
                parent.rename(stage_name, &parent, file_name)?;
            } else {
                parent.hard_link(stage_name, &parent, file_name)?;
            }
            Ok(proof)
        })();
        let proof = publish.map_err(|error| {
            if verify_stage_name(&parent, stage_name, &file).is_ok() {
                let _ = parent.remove_file(stage_name);
            }
            WriteFailure::from(error)
        })?;
        let finish = || {
            if expected.is_none() {
                verify_stage_name(&parent, stage_name, &file)?;
                parent.remove_file(stage_name)?;
            }
            // Make the published name durable before recording success where directory fsync exists.
            checkpoints::sync_directory(&parent)
        };
        finish().map_err(|error| WriteFailure {
            error,
            published: true,
        })?;
        Ok(proof)
    }
}

fn write_stage_path(target: &Path) -> PathBuf {
    target.with_file_name(format!(
        "{}{}",
        checkpoints::WRITE_STAGE_PREFIX,
        new_tool_id()
    ))
}

fn verify_stage_name(parent: &Dir, name: &Path, file: &CapFile) -> io::Result<()> {
    let named = open_regular(parent, name)?.metadata()?;
    let written = file.metadata()?;
    if written.dev() != named.dev() || written.ino() != named.ino() {
        return Err(io::Error::other("write staging entry was replaced"));
    }
    Ok(())
}

struct WriteFailure {
    error: io::Error,
    published: bool,
}

impl From<io::Error> for WriteFailure {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            published: false,
        }
    }
}

/// Offer only directory listings and reversible file moves for the first desktop task.
pub fn register_organizer_tools(registry: &mut ToolRegistry) -> Result<(), String> {
    registry.register_file(Arc::new(ListDirTool))?;
    registry.register_file(Arc::new(MoveFilesTool))
}

/// Register all M0-T05a tools, including the session-gated artifact reader.
pub fn register_file_tools(registry: &mut ToolRegistry) -> Result<(), String> {
    registry.register_file(Arc::new(ReadFileTool))?;
    register_organizer_tools(registry)?;
    registry.register_file(Arc::new(WriteFileTool))?;
    registry.register_file(Arc::new(EditFileTool))?;
    registry.register_artifact_reader(Arc::new(ReadArtifactTool {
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
                "column_offset": {"type": "integer", "minimum": 1, "description": "First character column when continuing a very long line"},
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
        let workspace = WorkspaceFs::new(ctx);
        let path = match approved_file_path(&workspace, 0, required_string(&args, "path"), false) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let file = match workspace.open(&path) {
            Ok(file) => file,
            Err(error) => return io_error(error, &path),
        };
        let metadata = match file.metadata() {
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
            return match read_large_paged_file(ctx, &path, file, &args, modified_time(&metadata)) {
                Ok(content) => success(content),
                Err(result) => result,
            };
        }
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
        let Some((text, _, _)) = decode_text(&bytes) else {
            return error(ToolErrorCode::BinaryFile, "File is not valid UTF-8 text.");
        };
        let mut page = ReadPage::new(&args);
        let mut total = 0;
        let mut position = 0;
        for line in text.split_inclusive('\n') {
            if page.wants(total) {
                page.push(
                    total,
                    line.strip_suffix('\n').unwrap_or(line),
                    position,
                    line.ends_with('\n'),
                );
            }
            position += line.len();
            total += 1;
        }
        if text.is_empty() && page.offset == 0 && page.column == 0 {
            page.range = Some(0..0);
        }
        let snapshot = FileSnapshot::from_bytes(&bytes, modified_time(&metadata));
        if let Some(range) = page.range.take() {
            ctx.ledger
                .record_page(&ctx.task_id, &path, snapshot, text.len(), range);
        }
        success(page.render(total))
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
                "depth": {"type": "integer", "minimum": 1, "maximum": 3, "default": 1},
                "offset":{"type":"integer","minimum":0,"default":0,"description":"Entries to skip in sorted traversal"}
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
        let workspace = WorkspaceFs::new(ctx);
        let path = match approved_file_path(&workspace, 0, required_string(&args, "path"), false) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(1) as usize;
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let mut page = DirectoryPage {
            skip: offset,
            ..DirectoryPage::default()
        };
        if let Err(error) =
            append_directory_entries(&workspace, &path, Path::new(""), 1, depth, &mut page)
        {
            return io_error(error, &path);
        }
        if page.omitted > 0 {
            page.text.push_str(&format!(
                "\n{} entries omitted. Continue with offset {}.",
                page.omitted,
                offset + page.count
            ));
        }
        success(page.text)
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
        let workspace = WorkspaceFs::new(ctx);
        let path = match approved_file_path(&workspace, 0, required_string(&args, "path"), true) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let replacement = required_string(&args, "content");
        let existing = match read_existing(&workspace, &path) {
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
            && (!matches_read_snapshot(ctx, &path, old_bytes, metadata)
                || !ctx.ledger.is_fully_read(&ctx.task_id, &path))
        {
            return error(
                ToolErrorCode::Conflict,
                "Read the entire file again before replacing it. Partial reads do not authorize a full-file overwrite.",
            );
        }
        let expected = existing
            .as_ref()
            .map(|(bytes, metadata)| FileSnapshot::from_bytes(bytes, modified_time(metadata)));
        let before = existing.as_ref().map(|(bytes, _)| sha256_hex(bytes));
        let replacement = match encode_preserving_format(
            replacement,
            existing.as_ref().map(|(bytes, _)| bytes.as_slice()),
        ) {
            Ok(bytes) => bytes,
            Err(result) => return result,
        };
        let change = WriteChange {
            tool: "write_file",
            path: &path,
            before,
            expected,
            bytes: &replacement,
            full_content_visible_after: true,
            permissions: existing
                .as_ref()
                .map(|(_, metadata)| metadata.permissions()),
        };
        match persist_write(&workspace, ctx, change) {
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
        let workspace = WorkspaceFs::new(ctx);
        let path = match approved_file_path(&workspace, 0, required_string(&args, "path"), true) {
            Ok(path) => path,
            Err(result) => return result,
        };
        let (original, metadata) = match read_existing(&workspace, &path) {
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
        let full_content_was_visible = ctx.ledger.is_fully_read(&ctx.task_id, &path);
        let Some((text, has_bom, line_ending)) = decode_text(&original) else {
            return error(ToolErrorCode::BinaryFile, "File is not valid UTF-8 text.");
        };
        let old_string = required_string(&args, "old_string");
        let new_string = required_string(&args, "new_string");
        let old_string = normalize_newlines(old_string);
        let new_string = normalize_newlines(new_string);
        let first = text.find(&old_string);
        if first.is_none() {
            return error(
                ToolErrorCode::NoMatch,
                "old_string does not occur in the file.",
            );
        }
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !replace_all && first != text.rfind(&old_string) {
            return error(
                ToolErrorCode::AmbiguousMatch,
                "old_string occurs more than once. Use replace_all or a more specific string.",
            );
        }
        if replace_all {
            if !ctx.ledger.is_fully_read(&ctx.task_id, &path) {
                return error(
                    ToolErrorCode::Conflict,
                    "Read the entire file before replacing every occurrence.",
                );
            }
        } else if let Some(start) = first
            && !ctx
                .ledger
                .covers(&ctx.task_id, &path, start..start + old_string.len())
        {
            return error(
                ToolErrorCode::Conflict,
                "The edit target was not present in the text shown to the model. Read that section before editing.",
            );
        }
        // Map normalized match boundaries back to the original bytes in a
        // single pass. Never re-encode untouched text (including mixed EOLs).
        let replacement = encode_text(&new_string, false, line_ending);
        let mut bytes = Vec::with_capacity(original.len());
        let mut source = if has_bom { 3 } else { 0 };
        bytes.extend_from_slice(&original[..source]);
        let mut normalized = 0;
        let mut advance = |until: usize| {
            while normalized < until {
                source += if original[source..].starts_with(b"\r\n") {
                    2
                } else {
                    1
                };
                normalized += 1;
            }
            source
        };
        let mut copied = if has_bom { 3 } else { 0 };
        for (start, matched) in text.match_indices(&old_string) {
            bytes.extend_from_slice(&original[copied..advance(start)]);
            bytes.extend_from_slice(&replacement);
            copied = advance(start + matched.len());
            if !replace_all {
                break;
            }
        }
        bytes.extend_from_slice(&original[copied..]);
        let before = sha256_hex(&original);
        let expected = FileSnapshot::from_bytes(&original, modified_time(&metadata));
        let change = WriteChange {
            tool: "edit_file",
            path: &path,
            before: Some(before),
            expected: Some(expected),
            bytes: &bytes,
            full_content_visible_after: full_content_was_visible,
            permissions: Some(metadata.permissions()),
        };
        match persist_write(&workspace, ctx, change) {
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
        let bytes = match self.artifacts.read(&ctx.session_id, id, offset, limit) {
            Ok(bytes) => bytes,
            Err(ArtifactReadError::InvalidOffset { next_valid_offset }) => {
                return error(
                    ToolErrorCode::InvalidArguments,
                    format!(
                        "Artifact offset must be a UTF-8 character boundary. The next valid byte offset is {next_valid_offset}."
                    ),
                );
            }
            Err(ArtifactReadError::LimitTooSmall { required }) => {
                return error(
                    ToolErrorCode::InvalidArguments,
                    format!(
                        "Limit must be at least {required} bytes for the next UTF-8 character."
                    ),
                );
            }
            Err(ArtifactReadError::NotFound) => {
                return error(
                    ToolErrorCode::NotFound,
                    "Artifact was not found in this session.",
                );
            }
        };
        match String::from_utf8(bytes) {
            Ok(content) => success(content),
            Err(_) => error(ToolErrorCode::IoError, "Artifact data is not valid UTF-8."),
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
        let workspace = WorkspaceFs::new(ctx);
        let movements = args
            .get("moves")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut sources = Vec::with_capacity(movements.len());
        let mut targets = Vec::with_capacity(movements.len());
        let mut directories = Vec::new();
        let mut failures = Vec::new();
        let mut skipped = Vec::new();
        for (index, movement) in movements.iter().enumerate() {
            let from = match approved_file_path(
                &workspace,
                2 * index,
                required_string(movement, "from"),
                true,
            ) {
                Ok(path) => path,
                Err(result) => return with_context(result, &format!("moves[{index}].from")),
            };
            let to = match approved_file_path(
                &workspace,
                2 * index + 1,
                required_string(movement, "to"),
                true,
            ) {
                Ok(path) => path,
                Err(result) => return with_context(result, &format!("moves[{index}].to")),
            };
            let plan = prepare_move(&workspace, &from, &to);
            match plan {
                Ok(Some(PreparedMove {
                    snapshot,
                    metadata,
                    missing,
                })) => {
                    directories.extend(missing);
                    let staging = from.with_file_name(format!(".thalion-move-{}", new_tool_id()));
                    sources.push((from, snapshot, metadata, staging));
                    targets.push(to);
                }
                Ok(None) => skipped.push((from, to)),
                Err(result) => failures.push(format!(
                    "moves[{index}] {} -> {}: {}",
                    from.display(),
                    to.display(),
                    result.content
                )),
            }
        }
        directories.sort();
        directories.dedup();
        directories.sort_by_key(|path| path.components().count());

        let mut target_effects = sources
            .iter()
            .zip(&targets)
            .flat_map(|((from, snapshot, _, staging), to)| {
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
                    EffectTarget {
                        path: staging.join(STAGED_ENTRY),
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
        for (from, _, _, _) in &sources {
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
        let Some(invocation) = crate::registry::invocation_identity() else {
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
        let mut created_directories = BTreeMap::new();
        let mut partial_targets = Vec::new();
        for ((from, snapshot, metadata, staging), to) in sources.iter().zip(&targets) {
            if ctx.cancel.is_cancelled() {
                failures.push(format!("{}: cancelled", from.display()));
                break;
            }
            if let Err(error) = create_missing_directories(&workspace, to, &mut created_directories)
            {
                failures.push(format!("{}: {error}", to.display()));
                continue;
            }
            match workspace.exists(to) {
                Ok(true) => {
                    skipped.push((from.clone(), to.clone()));
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    failures.push(format!("{}: {error}", to.display()));
                    continue;
                }
            }
            match move_preserving_permissions(&workspace, from, to, metadata, snapshot, staging) {
                Ok(()) => moved.push((from.clone(), to.clone(), snapshot.clone(), staging.clone())),
                Err(MoveFailure::Unchanged(error))
                    if error.kind() == io::ErrorKind::AlreadyExists =>
                {
                    skipped.push((from.clone(), to.clone()));
                }
                Err(MoveFailure::Unchanged(error)) => {
                    failures.push(format!("{}: {error}", to.display()))
                }
                Err(MoveFailure::Partial { message, targets }) => {
                    ctx.ledger.remove(&ctx.task_id, from);
                    partial_targets.extend(targets);
                    failures.push(format!("{}: {message}", to.display()));
                }
            }
        }
        let effect_targets = moved
            .iter()
            .flat_map(|(from, to, snapshot, staging)| {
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
                    EffectTarget {
                        path: staging.join(STAGED_ENTRY),
                        before_sha256: None,
                        after_sha256: None,
                    },
                ]
            })
            .collect::<Vec<_>>();
        let has_partial = !partial_targets.is_empty();
        let mut effect_targets = effect_targets;
        effect_targets.extend(partial_targets);
        effect_targets.extend(created_directories.keys().map(|path| EffectTarget {
            path: path.clone(),
            before_sha256: None,
            after_sha256: None,
        }));
        let state =
            if moved.len() == movements.len() && created_directories.len() == directories.len() {
                EffectState::Applied
            } else if !has_partial && moved.is_empty() && created_directories.is_empty() {
                EffectState::NoneApplied
            } else {
                EffectState::Partial
            };
        let effect = Effect {
            tool_call_id: invocation.0,
            state,
            targets: effect_targets,
        };
        if let Err(checkpoint_error) =
            ctx.checkpoints
                .log_move_effect(&ctx.task_id, &effect, &created_directories)
        {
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
                .map(|(from, to, _, _)| format!("moved {} -> {}", from.display(), to.display())),
        );
        lines.extend(skipped.iter().map(|(from, to)| {
            format!(
                "skipped {} -> {} (destination exists)",
                from.display(),
                to.display()
            )
        }));
        lines.extend(failures);
        let summary = lines.join("\n");
        for (from, to, snapshot, _) in &moved {
            ctx.ledger.remove(&ctx.task_id, from);
            let mut moved_snapshot = snapshot.clone();
            let modified = workspace
                .metadata(to)
                .ok()
                .and_then(|metadata| modified_time(&metadata));
            moved_snapshot.set_modified(modified);
            ctx.ledger.record_snapshot(&ctx.task_id, to, moved_snapshot);
        }
        if ctx.cancel.is_cancelled() {
            error(ToolErrorCode::Cancelled, summary)
        } else {
            success(summary)
        }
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

#[derive(Default)]
struct DirectoryPage {
    skip: usize,
    count: usize,
    omitted: usize,
    text: String,
}

fn append_directory_entries(
    workspace: &WorkspaceFs<'_>,
    directory: &Path,
    display_path: &Path,
    level: usize,
    max_depth: usize,
    page: &mut DirectoryPage,
) -> io::Result<()> {
    let opened_directory = workspace.open_dir(directory)?;
    let mut children = opened_directory
        .entries()?
        .collect::<io::Result<Vec<_>>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let name = child.file_name();
        let relative_path = display_path.join(&name);
        let file_type = child.file_type()?;
        let sensitive = is_sensitive_path(&relative_path);
        if page.skip > 0 {
            page.skip -= 1;
        } else if page.count == MAX_DIRECTORY_ENTRIES || page.omitted > 0 {
            page.omitted += 1;
        } else {
            let kind = if file_type.is_dir() {
                "dir"
            } else if file_type.is_symlink() {
                "symlink"
            } else {
                "file"
            };
            let relative = relative_path.to_string_lossy();
            let marker = if sensitive { ", sensitive" } else { "" };
            let row = format!("{relative} [{kind}{marker}]");
            if page.text.len() + row.len() + 1 + READ_PAGE_FOOTER_RESERVE_BYTES
                > MAX_READ_PAGE_BYTES
            {
                page.omitted += 1;
            } else {
                if page.count > 0 {
                    page.text.push('\n');
                }
                page.text.push_str(&row);
                page.count += 1;
            }
        }
        if file_type.is_dir() && !sensitive && level < max_depth {
            let child_path = directory.join(name);
            append_directory_entries(
                workspace,
                &child_path,
                &relative_path,
                level + 1,
                max_depth,
                page,
            )?;
        }
    }
    Ok(())
}

fn approved_file_path(
    workspace: &WorkspaceFs<'_>,
    index: usize,
    raw: &str,
    allow_missing: bool,
) -> Result<PathBuf, ToolResult> {
    let requested = Path::new(raw);
    if is_sensitive_path(requested) {
        return Err(error(
            ToolErrorCode::PermissionDenied,
            "Sensitive paths are not available to file tools.",
        ));
    }
    let normalized = crate::registry::approved_path(index).ok_or_else(|| {
        error(
            ToolErrorCode::PermissionDenied,
            "No authorized path for this file operation.",
        )
    })?;
    if !normalized.starts_with(workspace.root_path()) {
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
    if !allow_missing {
        match workspace.metadata(&normalized) {
            Ok(_) => {}
            Err(io_error_value) if io_error_value.kind() == io::ErrorKind::NotFound => {
                return Err(error(
                    ToolErrorCode::NotFound,
                    format!("Path does not exist: {raw}"),
                ));
            }
            Err(error) => return Err(io_error(error, &normalized)),
        }
    }
    Ok(normalized)
}

fn required_string<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// Line and character offsets on the wire, byte ranges in the normalized text internally.
struct ReadPage {
    offset: usize,
    end: usize,
    column: usize,
    body: String,
    range: Option<std::ops::Range<usize>>,
    next_line: usize,
    next_column: Option<usize>,
    full: bool,
}

impl ReadPage {
    fn new(args: &Value) -> Self {
        let offset = args["offset"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
        let limit = args["limit"].as_u64().unwrap_or(2000) as usize;
        Self {
            offset,
            end: offset.saturating_add(limit),
            column: args["column_offset"]
                .as_u64()
                .unwrap_or(1)
                .saturating_sub(1) as usize,
            body: String::new(),
            range: None,
            next_line: offset,
            next_column: None,
            full: false,
        }
    }
    fn wants(&self, index: usize) -> bool {
        !self.full && (self.offset..self.end).contains(&index)
    }
    fn push(&mut self, index: usize, line: &str, position: usize, newline: bool) {
        let column = if index == self.offset { self.column } else { 0 };
        let skipped = line
            .char_indices()
            .nth(column)
            .map_or(line.len(), |(i, _)| i);
        let remaining = &line[skipped..];
        let prefix = format!("{:>6}\t", index + 1);
        let space = MAX_READ_PAGE_BYTES - READ_PAGE_FOOTER_RESERVE_BYTES - prefix.len();
        if !self.body.is_empty() {
            if self.body.len() + 1 + remaining.len() > space {
                self.full = true;
                return;
            }
            self.body.push('\n');
        }
        let shown = &remaining[..remaining.floor_char_boundary(space.min(remaining.len()))];
        self.body.push_str(&prefix);
        self.body.push_str(shown);
        let start = position + skipped;
        let mut end = start + shown.len();
        if shown.len() < remaining.len() {
            self.next_column = Some(column + shown.chars().count() + 1);
            self.full = true;
        } else {
            self.next_line = index + 1;
            end += usize::from(newline);
        }
        self.range.get_or_insert(start..start).end = end;
    }
    fn render(self, total: usize) -> String {
        let next = self.next_line.saturating_add(1);
        let footer = if let Some(column) = self.next_column {
            format!(
                "Line {next} of {total} continues. Continue with offset: {next}, limit: 1, column_offset: {column}."
            )
        } else if self.next_line < total && (self.full || self.next_line < self.end) {
            format!(
                "Displayed lines {}–{} of {total}. Continue with offset {next}.",
                self.offset + 1,
                self.next_line
            )
        } else {
            format!("{total} lines total")
        };
        format!("{}\n\n{footer}", self.body)
    }
}

fn read_large_paged_file(
    ctx: &ToolCtx,
    path: &Path,
    file: CapFile,
    args: &Value,
    modified: Option<std::time::SystemTime>,
) -> Result<String, ToolResult> {
    let mut lines = PagedFileLines {
        page: ReadPage::new(args),
        line_number: 0,
        line_buffer: Vec::new(),
        utf8_pending: Vec::new(),
        last_byte: None,
        invalid_utf8: false,
        too_large: false,
    };
    let snapshot = snapshot_reader(file, modified, |chunk| lines.consume(chunk))
        .map_err(|err| io_error(err, path))?;
    let content = lines.finish()?;
    // Oversized files cannot be edited. Keep the conflict fingerprint only.
    ctx.ledger.record_snapshot(&ctx.task_id, path, snapshot);
    Ok(content)
}

struct PagedFileLines {
    page: ReadPage,
    line_number: usize,
    line_buffer: Vec<u8>,
    utf8_pending: Vec<u8>,
    last_byte: Option<u8>,
    invalid_utf8: bool,
    too_large: bool,
}

impl PagedFileLines {
    fn consume(&mut self, chunk: &[u8]) {
        self.validate_utf8(chunk);
        for byte in chunk {
            self.last_byte = Some(*byte);
            if *byte == b'\n' {
                self.finish_line();
                self.line_number += 1;
            } else if self.page.wants(self.line_number) && !self.too_large {
                if self.line_buffer.len() as u64 == MAX_FILE_BYTES {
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

    fn finish_line(&mut self) {
        if self.page.wants(self.line_number) && !self.too_large {
            if self.last_byte == Some(b'\n') && self.line_buffer.ends_with(b"\r") {
                self.line_buffer.pop();
            }
            let mut bytes = self.line_buffer.as_slice();
            if self.line_number == 0 {
                bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
            }
            match std::str::from_utf8(bytes) {
                Ok(line) => self.page.push(self.line_number, line, 0, false),
                Err(_) => self.invalid_utf8 = true,
            }
        }
        self.line_buffer.clear();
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
        Ok(self.page.render(self.line_number))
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

fn read_existing(
    workspace: &WorkspaceFs<'_>,
    path: &Path,
) -> Result<Option<(Vec<u8>, Metadata)>, ToolResult> {
    let file = match workspace.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(error, path)),
    };
    let metadata = file.metadata().map_err(|error| io_error(error, path))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(error(
            ToolErrorCode::TooLarge,
            "File exceeds the 10 MB write limit.",
        ));
    }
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

// Open nonblocking so that an entry changing type cannot stall the tool registry.
fn open_regular(parent: &Dir, name: &Path) -> io::Result<CapFile> {
    let kind = parent.symlink_metadata(name)?.file_type();
    if kind.is_symlink() {
        return Err(symlink_access_denied());
    }
    if !kind.is_file() {
        return Err(io::Error::other("path is not a regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = match parent.open_with(name, &options) {
        Ok(file) => file,
        Err(_)
            if parent
                .symlink_metadata(name)
                .is_ok_and(|meta| meta.file_type().is_symlink()) =>
        {
            return Err(symlink_access_denied());
        }
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("path is not a regular file"));
    }
    Ok(file)
}

// Compare through the same pinned parent used for the subsequent rename.
fn verify_write_target(parent: &Dir, name: &Path, expected: &FileSnapshot) -> io::Result<()> {
    let conflict = || io::Error::new(io::ErrorKind::AlreadyExists, "write target changed");
    let metadata = match parent.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(conflict()),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() != expected.len {
        return Err(conflict());
    }
    let file = match open_regular(parent, name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(conflict()),
        Err(error) => return Err(error),
    };
    let modified = modified_time(&file.metadata()?);
    let current = snapshot_reader(file.take(expected.len + 1), modified, |_| {})?;
    if current != *expected {
        return Err(conflict());
    }
    Ok(())
}

fn modified_time(metadata: &Metadata) -> Option<std::time::SystemTime> {
    metadata.modified().ok().map(CapSystemTime::into_std)
}

fn matches_read_snapshot(ctx: &ToolCtx, path: &Path, bytes: &[u8], metadata: &Metadata) -> bool {
    let Some(recorded) = ctx.ledger.get(&ctx.task_id, path) else {
        return false;
    };
    let current = FileSnapshot::from_bytes(bytes, modified_time(metadata));
    recorded.sha256 == current.sha256
        && recorded.mtime_unix_nanos == current.mtime_unix_nanos
        && recorded.len == current.len
}

struct WriteChange<'a> {
    tool: &'a str,
    path: &'a Path,
    before: Option<String>,
    expected: Option<FileSnapshot>,
    bytes: &'a [u8],
    full_content_visible_after: bool,
    permissions: Option<Permissions>,
}

fn persist_write(
    workspace: &WorkspaceFs<'_>,
    ctx: &ToolCtx,
    change: WriteChange<'_>,
) -> Result<(), ToolResult> {
    let WriteChange {
        tool,
        path,
        before,
        expected,
        bytes,
        full_content_visible_after,
        permissions,
    } = change;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(error(
            ToolErrorCode::TooLarge,
            "Write content exceeds the 10 MB file limit.",
        ));
    }
    let Some((tool_call_id, approval_digest)) = crate::registry::invocation_identity() else {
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
    let after_hash = sha256_hex(bytes);
    let stage = write_stage_path(path);
    let intent = Intent {
        tool: tool.to_owned(),
        tool_call_id: tool_call_id.clone(),
        approval_digest,
        targets: vec![
            EffectTarget {
                path: path.to_owned(),
                before_sha256: before.clone(),
                after_sha256: Some(after_hash.clone()),
            },
            EffectTarget {
                path: stage.clone(),
                before_sha256: None,
                after_sha256: None,
            },
        ],
    };
    ctx.checkpoints
        .log_intent(&ctx.task_id, &intent)
        .map_err(|cause| {
            error(
                ToolErrorCode::IoError,
                format!("Could not record file write intent: {cause}"),
            )
        })?;
    let write_result = workspace.atomic_write_prepared(
        path,
        &stage,
        permissions,
        expected.as_ref(),
        |temporary| temporary.write_all(bytes),
        |file| {
            ctx.checkpoints
                .log_write_stage(&ctx.task_id, &tool_call_id, &stage, file)
                .map_err(io::Error::other)?;
            if ctx.cancel.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "write cancelled",
                ));
            }
            Ok(())
        },
    );
    if let Err(WriteFailure {
        error: write_error,
        published,
    }) = write_result
    {
        if published || !matches!(workspace.exists(&stage), Ok(false)) {
            let effect = Effect {
                tool_call_id,
                state: EffectState::Unknown,
                targets: intent.targets,
            };
            let _ = ctx.checkpoints.log_effect(&ctx.task_id, &effect);
            return Err(error(
                ToolErrorCode::IoError,
                format!(
                    "Uncertain file write; inspect {} and {}: {write_error}",
                    path.display(),
                    stage.display()
                ),
            ));
        }
        record_no_effect(ctx, &tool_call_id, path, before);
        if write_error.kind() == io::ErrorKind::Interrupted && ctx.cancel.is_cancelled() {
            return Err(error(ToolErrorCode::Cancelled, "File write was cancelled."));
        }
        if write_error.kind() == io::ErrorKind::AlreadyExists {
            return Err(error(
                ToolErrorCode::Conflict,
                "File changed during the write. Read it again before writing.",
            ));
        }
        return Err(io_error(write_error, path));
    }
    ctx.checkpoints
        .log_effect(
            &ctx.task_id,
            &Effect {
                tool_call_id: tool_call_id.clone(),
                state: EffectState::Applied,
                targets: vec![EffectTarget {
                    path: path.to_path_buf(),
                    before_sha256: before,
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
    let modified = workspace
        .metadata(path)
        .ok()
        .and_then(|metadata| modified_time(&metadata));
    if full_content_visible_after && let Some((visible, _, _)) = decode_text(bytes) {
        ctx.ledger.record_page(
            &ctx.task_id,
            path,
            FileSnapshot::from_bytes(bytes, modified),
            visible.len(),
            0..visible.len(),
        );
    } else {
        ctx.ledger.record_snapshot(
            &ctx.task_id,
            path,
            FileSnapshot::from_bytes(bytes, modified),
        );
    }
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

struct PreparedMove {
    snapshot: FileSnapshot,
    metadata: Metadata,
    missing: Vec<PathBuf>,
}

fn prepare_move(
    workspace: &WorkspaceFs<'_>,
    from: &Path,
    to: &Path,
) -> Result<Option<PreparedMove>, ToolResult> {
    if from == to {
        return Err(error(
            ToolErrorCode::Conflict,
            "Source and target are the same path.",
        ));
    }
    if !workspace
        .metadata(from)
        .map_err(|err| io_error(err, from))?
        .is_file()
    {
        return Err(error(
            ToolErrorCode::IoError,
            "Only regular files can be moved.",
        ));
    }
    if workspace.exists(to).map_err(|err| io_error(err, to))? {
        return Ok(None);
    }
    let file = workspace.open(from).map_err(|err| io_error(err, from))?;
    let metadata = file.metadata().map_err(|err| io_error(err, from))?;
    if !metadata.is_file() {
        return Err(error(
            ToolErrorCode::IoError,
            "Only regular files can be moved.",
        ));
    }
    let snapshot = snapshot_reader(file, modified_time(&metadata), |_| {})
        .map_err(|err| io_error(err, from))?;
    let missing = missing_directories(workspace, to).map_err(|err| io_error(err, to))?;
    Ok(Some(PreparedMove {
        snapshot,
        metadata,
        missing,
    }))
}

fn missing_directories(workspace: &WorkspaceFs<'_>, target: &Path) -> io::Result<Vec<PathBuf>> {
    let mut missing = Vec::new();
    let mut current = target
        .parent()
        .ok_or_else(|| io::Error::other("target has no parent directory"))?;
    while !workspace.exists(current)? {
        missing.push(current.to_path_buf());
        let Some(next) = current.parent() else {
            break;
        };
        current = next;
    }
    Ok(missing)
}

fn create_missing_directories(
    workspace: &WorkspaceFs<'_>,
    target: &Path,
    created_directories: &mut BTreeMap<PathBuf, Option<Metadata>>,
) -> io::Result<()> {
    let missing = missing_directories(workspace, target)?;
    for directory in missing.iter().rev() {
        let (parent, name) = workspace.parent_and_name(directory)?;
        match parent.create_dir(&name) {
            Ok(()) => {
                let entry = created_directories.entry(directory.clone()).or_default();
                *entry = Some(parent.open_dir_nofollow(&name)?.dir_metadata()?);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !workspace.metadata(directory)?.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "target parent is not a directory",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

mod checkpoints;
pub use checkpoints::{CheckpointGcJob, CheckpointRetention, FileCheckpointStore, RecoveryReport};

mod movement;
use movement::{MoveFailure, STAGED_ENTRY, move_preserving_permissions};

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
    let code = match io_error.kind() {
        io::ErrorKind::NotFound => ToolErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => ToolErrorCode::PermissionDenied,
        _ => ToolErrorCode::IoError,
    };
    error(code, format!("{}: {io_error}", path.display()))
}

fn symlink_access_denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "path changed to a symbolic link during file access",
    )
}

fn with_context(mut result: ToolResult, context: &str) -> ToolResult {
    result.content = format!("{context}: {}", result.content);
    result
}

#[cfg(test)]
mod path_security_tests {
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    use cap_std::{ambient_authority, fs::Dir};
    use tempfile::tempdir;
    use thalion_core::permission::normalize_path;
    #[cfg(unix)]
    use thalion_core::tool::ToolErrorCode;

    #[cfg(unix)]
    #[test]
    fn workspace_capability_blocks_a_replaced_parent_symlink() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let parent = workspace.path().join("parent");
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("data.txt"), b"workspace data").unwrap();
        fs::write(outside.path().join("data.txt"), b"outside data").unwrap();

        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved = normalize_path(Path::new("parent/data.txt"), &root_path).unwrap();
        let resolved_parent = normalize_path(Path::new("parent"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        let original_metadata = workspace_fs.metadata(&resolved).unwrap();
        let original_snapshot = super::snapshot_reader(
            workspace_fs.open(&resolved).unwrap(),
            super::modified_time(&original_metadata),
            |_| {},
        )
        .unwrap();
        fs::rename(&parent, workspace.path().join("parent-original")).unwrap();
        symlink(outside.path(), &parent).unwrap();

        let opened = workspace_fs.open(&resolved);
        assert!(
            opened.is_err(),
            "a replaced parent must not escape the workspace"
        );
        let error = super::io_error(opened.unwrap_err(), &resolved);
        assert_eq!(
            error.error_code,
            Some(ToolErrorCode::PermissionDenied),
            "workspace boundary failures must be reported as permission denials: {}",
            error.content
        );
        assert!(
            workspace_fs.open_dir(&resolved_parent).is_err(),
            "directory listing must stay under the workspace root"
        );
        assert!(
            workspace_fs
                .atomic_write_with(&resolved, None, Some(&original_snapshot), |temporary| {
                    temporary.write_all(b"replacement")
                })
                .is_err(),
            "atomic writes must stay under the workspace root"
        );
        let moved = super::move_preserving_permissions(
            &workspace_fs,
            &resolved,
            &workspace.path().join("moved.txt"),
            &original_metadata,
            &original_snapshot,
            &workspace.path().join(".thalion-test-stage"),
        );
        assert!(
            moved.is_err(),
            "file moves must stay under the workspace root"
        );
        assert_eq!(
            fs::read(outside.path().join("data.txt")).unwrap(),
            b"outside data"
        );
        assert!(!workspace.path().join("moved.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_capability_blocks_a_replaced_file_symlink_to_sensitive_data() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let ordinary = workspace.path().join("ordinary.txt");
        let sensitive = workspace.path().join(".env");
        fs::write(&ordinary, b"ordinary data").unwrap();
        fs::write(&sensitive, b"secret marker").unwrap();

        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved = normalize_path(Path::new("ordinary.txt"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };

        fs::remove_file(&ordinary).unwrap();
        symlink(".env", &ordinary).unwrap();

        let opened = workspace_fs.open(&resolved);
        assert!(
            opened.is_err(),
            "a path replaced by a symlink to a sensitive file must not be followed"
        );
        let error = super::io_error(opened.unwrap_err(), &resolved);
        assert_eq!(
            error.error_code,
            Some(ToolErrorCode::PermissionDenied),
            "a replaced file symlink must be reported as a permission denial"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_refuses_a_changed_final_symlink() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let target = workspace.path().join("document.txt");
        let sensitive = workspace.path().join(".env");
        fs::write(&target, b"original contents").unwrap();
        fs::write(&sensitive, b"secret marker").unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved = normalize_path(Path::new("document.txt"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };

        let expected = super::FileSnapshot::from_bytes(
            b"original contents",
            super::modified_time(&workspace_fs.metadata(&resolved).unwrap()),
        );
        let write = workspace_fs.atomic_write_with(&resolved, None, Some(&expected), |temporary| {
            temporary.write_all(b"replacement contents")?;
            fs::remove_file(&target)?;
            symlink(".env", &target)?;
            Ok(())
        });

        assert!(write.is_err());
        assert!(
            fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&sensitive).unwrap(), b"secret marker");
    }

    #[test]
    fn atomic_write_detects_a_regular_file_change_before_rename() {
        let workspace = tempdir().unwrap();
        let target = workspace.path().join("document.txt");
        fs::write(&target, b"original contents").unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved = normalize_path(Path::new("document.txt"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };

        let expected = super::FileSnapshot::from_bytes(
            b"original contents",
            super::modified_time(&workspace_fs.metadata(&resolved).unwrap()),
        );
        let write = workspace_fs.atomic_write_with(&resolved, None, Some(&expected), |temporary| {
            temporary.write_all(b"replacement contents")?;
            fs::write(&target, b"concurrent user contents")?;
            Ok(())
        });

        assert_eq!(write.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), b"concurrent user contents");
    }

    #[cfg(unix)]
    #[test]
    fn move_does_not_import_a_source_symlink_replaced_after_snapshot() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let source = workspace.path().join("source.txt");
        let target = workspace.path().join("destination.txt");
        let sensitive = workspace.path().join(".env");
        fs::write(&source, b"ordinary contents").unwrap();
        fs::write(&sensitive, b"secret marker").unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved_source = normalize_path(Path::new("source.txt"), &root_path).unwrap();
        let resolved_target = normalize_path(Path::new("destination.txt"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        let metadata = workspace_fs.metadata(&resolved_source).unwrap();
        let snapshot = super::snapshot_reader(
            workspace_fs.open(&resolved_source).unwrap(),
            super::modified_time(&metadata),
            |_| {},
        )
        .unwrap();

        fs::remove_file(&source).unwrap();
        symlink(".env", &source).unwrap();
        let moved = super::move_preserving_permissions(
            &workspace_fs,
            &resolved_source,
            &resolved_target,
            &metadata,
            &snapshot,
            &workspace.path().join(".thalion-test-stage"),
        );

        assert!(moved.is_err());
        assert!(!target.exists());
        assert!(
            fs::symlink_metadata(&source)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&sensitive).unwrap(), b"secret marker");
        assert_eq!(
            snapshot.sha256,
            thalion_core::tool::sha256_hex(b"ordinary contents")
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_capability_blocks_a_replaced_parent_symlink_to_sensitive_directory() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let parent = workspace.path().join("parent");
        let sensitive = workspace.path().join(".ssh");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(&sensitive).unwrap();
        fs::write(parent.join("id_rsa"), b"ordinary placeholder").unwrap();
        fs::write(sensitive.join("id_rsa"), b"secret marker").unwrap();

        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved = normalize_path(Path::new("parent/id_rsa"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };

        fs::rename(&parent, workspace.path().join("parent-original")).unwrap();
        symlink(".ssh", &parent).unwrap();

        let opened = workspace_fs.open(&resolved);
        assert!(
            opened.is_err(),
            "a replaced parent directory must not redirect access into a sensitive directory"
        );
    }

    #[test]
    fn atomic_create_does_not_replace_a_file_created_at_the_same_path() {
        let workspace = tempdir().unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let target = root_path.join("created.txt");
        let root = Dir::open_ambient_dir(&root_path, ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        let result = workspace_fs.atomic_write_with(&target, None, None, |temporary| {
            temporary.write_all(b"tool output")?;
            fs::write(&target, b"concurrent file")
        });
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(target).unwrap(), b"concurrent file");
        assert_eq!(fs::read_dir(workspace.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_stages_content_with_private_permissions() {
        use cap_std::fs::PermissionsExt;
        let workspace = tempdir().unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let root = Dir::open_ambient_dir(&root_path, ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        workspace_fs
            .atomic_write_with(&root_path.join("document"), None, None, |file| {
                assert_eq!(file.metadata()?.permissions().mode() & 0o077, 0);
                file.write_all(b"personal note")
            })
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn file_open_rejects_a_directory_handle() {
        let workspace = tempdir().unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let root = Dir::open_ambient_dir(&root_path, ambient_authority()).unwrap();
        root.create_dir("folder").unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        assert!(workspace_fs.open(&root_path.join("folder")).is_err());
    }

    #[test]
    fn failed_atomic_write_keeps_the_original_file_and_cleans_up_temporary_file() {
        let workspace = tempdir().unwrap();
        let target = workspace.path().join("document.txt");
        fs::write(&target, b"original contents").unwrap();
        let root_path = normalize_path(workspace.path(), workspace.path()).unwrap();
        let resolved = normalize_path(Path::new("document.txt"), &root_path).unwrap();
        let root = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let workspace_fs = super::WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };

        let expected = super::FileSnapshot::from_bytes(
            b"original contents",
            super::modified_time(&workspace_fs.metadata(&resolved).unwrap()),
        );
        let write = workspace_fs.atomic_write_with(&resolved, None, Some(&expected), |temporary| {
            temporary.write_all(b"partial replacement")?;
            Err(std::io::Error::other("injected write failure"))
        });

        assert!(write.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original contents");
        assert_eq!(
            fs::read_dir(workspace.path()).unwrap().count(),
            1,
            "failed writes must remove their temporary file"
        );
    }
}
