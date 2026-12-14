use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use cap_fs_ext::{DirExt, MetadataExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, DirBuilder, Metadata};
use serde::{Deserialize, Serialize};
use thalion_core::permission::{is_sensitive_path, normalize_path};
use thalion_core::store::Store;
use thalion_core::tool::{
    CancelToken, CheckpointError, CheckpointOp, CheckpointStore, Effect, EffectState, FileSnapshot,
    Intent, ReadLedger, ToolCtx, UndoReport, new_tool_id, snapshot_reader,
};

use super::{WorkspaceFs, modified_time};
use journal::{Backup, Journal, NativePath, Record, Target, append, private_file};

mod index;
mod journal;
mod restore;
mod retention;
pub use retention::{CheckpointGcJob, CheckpointRetention};
#[cfg(test)]
mod gc_tests;

pub(super) const WRITE_STAGE_PREFIX: &str = ".thalion-tmp-";

fn has_write_stage(tool: &str, targets: &[Target]) -> bool {
    let [user, stage] = targets else { return false };
    let path = PathBuf::from(&stage.path);
    matches!(tool, "write_file" | "edit_file")
        && path.parent() == PathBuf::from(&user.path).parent()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(WRITE_STAGE_PREFIX))
        && stage.path != user.path
        && user.after_sha256.is_some()
        // Older journals put the completed stage's hash in the intent.
        && (stage.before_sha256.is_none() || stage.before_sha256 == user.after_sha256)
        && stage.after_sha256.is_none()
}

/// Persisted recovery points for one selected workspace. Share a single instance
/// across its tool contexts. The storage lock is held until the instance closes.
pub struct FileCheckpointStore {
    workspace: PathBuf,
    workspace_dir: Dir,
    root: Dir,
    state: Mutex<()>,
    index: Mutex<Store>,
    recovered: Vec<RecoveryReport>,
    // Drop the lock after the index and the rest of this store.
    _lock: CheckpointLock,
}

struct CheckpointLock(fs::File);

impl Drop for CheckpointLock {
    fn drop(&mut self) {
        // Closing just this handle would leave a Unix flock held by any
        // fork-inherited duplicate until the child closes it or execs.
        let _ = self.0.unlock();
    }
}

/// The outcome inferred at startup for a tool call with an interrupted journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryReport {
    pub task_id: String,
    pub tool_call_id: String,
    pub state: EffectState,
    pub targets: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Stamp {
    Missing,
    Directory {
        device: u64,
        inode: u64,
        created: Option<u64>,
    },
    File {
        device: u64,
        inode: u64,
        hash: String,
        len: u64,
        modified: u64,
        mode: u32,
    },
}

impl Stamp {
    fn directory(metadata: &Metadata) -> Self {
        Self::Directory {
            device: metadata.dev(),
            inode: metadata.ino(),
            created: metadata
                .created()
                .ok()
                .and_then(|time| time.into_std().duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|duration| duration.as_nanos().try_into().ok()),
        }
    }

    fn hash(&self) -> Option<&str> {
        match self {
            Self::File { hash, .. } => Some(hash),
            _ => None,
        }
    }

    fn snapshot(&self) -> Option<FileSnapshot> {
        match self {
            Self::File {
                hash,
                len,
                modified,
                ..
            } => Some(FileSnapshot {
                sha256: hash.clone(),
                len: *len,
                mtime_unix_nanos: (*modified).into(),
            }),
            _ => None,
        }
    }

    fn matches_hash(&self, hash: &Option<String>) -> bool {
        match self {
            Self::Missing => hash.is_none(),
            Self::File { .. } => self.hash() == hash.as_deref(),
            Self::Directory { .. } => false,
        }
    }
}

fn inspect_file(
    file: &mut cap_std::fs::File,
    mut copy: Option<&mut cap_std::fs::File>,
) -> io::Result<Stamp> {
    let metadata = file.metadata()?;
    let mut copied = Ok(());
    let snapshot = snapshot_reader(&mut *file, modified_time(&metadata), |chunk| {
        if let Some(copy) = copy.as_deref_mut()
            && copied.is_ok()
        {
            copied = copy.write_all(chunk);
        }
    })?;
    copied?;
    let after = file.metadata()?;
    if metadata.len() != snapshot.len
        || after.len() != snapshot.len
        || modified_time(&after) != modified_time(&metadata)
    {
        return Err(io::Error::other("file changed while hashing checkpoint"));
    }
    #[cfg(unix)]
    let mode = cap_std::fs::PermissionsExt::mode(&metadata.permissions());
    #[cfg(windows)]
    let mode = u32::from(metadata.permissions().readonly());
    Ok(Stamp::File {
        device: metadata.dev(),
        inode: metadata.ino(),
        hash: snapshot.sha256,
        len: snapshot.len,
        modified: snapshot.mtime_unix_nanos.try_into().unwrap_or(u64::MAX),
        mode,
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

pub(super) fn sync_directory(dir: &Dir) -> io::Result<()> {
    #[cfg(unix)]
    return dir.open(".")?.sync_all();
    // Windows does not support FlushFileBuffers on ordinary directory handles.
    #[cfg(windows)]
    {
        let _ = dir;
        Ok(())
    }
}

fn private_dir(parent: &Dir, name: &str) -> io::Result<Dir> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use cap_std::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    #[cfg(windows)]
    builder.recursive(false);
    match parent.create_dir_with(name, &builder) {
        Ok(()) => sync_directory(parent)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    parent.open_dir_nofollow(name)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl FileCheckpointStore {
    /// Open the application's checkpoint storage, check its bound workspace,
    /// and reconcile interrupted forward operations before accepting new work.
    pub fn open(home: &Path, workspace: &Path) -> Result<Self, CheckpointError> {
        if !home.is_absolute() || !workspace.is_absolute() {
            return Err(invalid("checkpoint home and workspace must be absolute").into());
        }
        let workspace = normalize_path(workspace, workspace)
            .ok_or_else(|| denied("invalid checkpoint workspace"))?;
        let workspace_dir = Dir::open_ambient_dir(&workspace, ambient_authority())?;
        Self::open_bound(home, workspace, workspace_dir)
    }

    pub(crate) fn open_bound(
        home: &Path,
        workspace: PathBuf,
        workspace_dir: Dir,
    ) -> Result<Self, CheckpointError> {
        let canonical_home =
            normalize_path(home, home).ok_or_else(|| denied("invalid checkpoint home"))?;
        if canonical_home.starts_with(&workspace)
            || workspace.starts_with(canonical_home.join("checkpoints"))
        {
            return Err(denied("checkpoint storage overlaps the workspace").into());
        }
        fs::create_dir_all(&canonical_home)?;
        let home_dir = Dir::open_ambient_dir(&canonical_home, ambient_authority())?;
        let root = private_dir(&home_dir, "checkpoints")?;
        let lock = match private_file(&root, ".lock", false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                private_file(&root, ".lock", true)?
            }
            Err(error) => return Err(error.into()),
        }
        .into_std();
        lock.try_lock().map_err(io::Error::from)?;
        let lock = CheckpointLock(lock);
        let mut store = Self {
            workspace,
            workspace_dir,
            root,
            state: Mutex::new(()),
            index: Mutex::new(Store::open_at(&canonical_home).map_err(io::Error::other)?),
            recovered: Vec::new(),
            _lock: lock,
        };
        store.recovered = store.recover()?;
        store.prune(std::time::SystemTime::now(), None)?;
        Ok(store)
    }

    /// Start a new task with the same directory handle used for its recovery points.
    pub fn task_context(
        self: &Arc<Self>,
        session_id: String,
        task_id: String,
    ) -> io::Result<ToolCtx> {
        crate::workspace::same_directory(&self.workspace_dir, &self.workspace)?;
        Ok(ToolCtx {
            session_id,
            task_id,
            workspace: self.workspace.clone(),
            workspace_dir: Arc::new(self.workspace_dir.try_clone()?),
            cancel: CancelToken::new(),
            ledger: Arc::new(ReadLedger::default()),
            checkpoints: self.clone(),
        })
    }

    /// Use THALION_HOME when set, or the standard user's `.thalion` directory.
    pub fn from_environment(workspace: &Path) -> Result<Self, CheckpointError> {
        let home = match std::env::var_os("THALION_HOME") {
            Some(value) => PathBuf::from(value),
            None => std::env::home_dir()
                .ok_or_else(|| invalid("user home is unavailable"))?
                .join(".thalion"),
        };
        Self::open(&home, workspace)
    }

    /// Return startup outcomes, including unresolved observations from prior starts.
    pub fn recover_interrupted(&self) -> Result<Vec<RecoveryReport>, CheckpointError> {
        Ok(self.recovered.clone())
    }

    fn workspace(&self) -> WorkspaceFs<'_> {
        WorkspaceFs {
            root: &self.workspace_dir,
            root_path: &self.workspace,
        }
    }

    fn check_path(&self, path: &Path) -> io::Result<()> {
        let relative = path
            .strip_prefix(&self.workspace)
            .map_err(|_| denied("checkpoint target is outside the workspace"))?;
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
            || is_sensitive_path(path)
        {
            return Err(denied(
                "checkpoint target is outside the ordinary workspace files",
            ));
        }
        Ok(())
    }

    fn observe(&self, path: &Path) -> io::Result<Stamp> {
        self.check_path(path)?;
        let workspace = self.workspace();
        match workspace.metadata(path) {
            Ok(metadata) if metadata.is_dir() => {
                Ok(Stamp::directory(&workspace.open_dir(path)?.dir_metadata()?))
            }
            Ok(metadata) if metadata.is_file() => inspect_file(&mut workspace.open(path)?, None),
            Ok(_) => Err(denied(
                "checkpoint target is not an ordinary file or directory",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Stamp::Missing),
            Err(error) => Err(error),
        }
    }

    fn task_ids(&self) -> io::Result<Vec<String>> {
        let mut tasks = Vec::new();
        for entry in self.root.entries()? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Ok(name) = entry.file_name().into_string()
                && valid_id(&name)
            {
                tasks.push(name);
            }
        }
        tasks.sort();
        Ok(tasks)
    }

    fn task_dir(&self, task_id: &str, create: bool) -> Result<Dir, CheckpointError> {
        if !valid_id(task_id) {
            return Err(invalid("invalid checkpoint task ID").into());
        }
        if create {
            return Ok(private_dir(&self.root, task_id)?);
        }
        match self.root.open_dir_nofollow(task_id) {
            Ok(dir) => Ok(dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(CheckpointError::UnknownTask {
                    task_id: task_id.to_owned(),
                })
            }
            Err(error) => Err(error.into()),
        }
    }

    fn load(&self, dir: &Dir, create: bool) -> io::Result<Option<Journal>> {
        let (records, mut end) = journal::read(dir)?;
        let mut records = records.into_iter();
        let identity = Stamp::directory(&self.workspace_dir.dir_metadata()?);
        match records.next() {
            Some(Record::Workspace {
                path,
                identity: stored,
            }) if PathBuf::from(&path) == self.workspace && stored == identity => {}
            Some(Record::Workspace { .. }) => return Ok(None),
            Some(_) => return Err(invalid("checkpoint journal has no bound workspace")),
            None if create => append(
                dir,
                &mut end,
                &Record::Workspace {
                    path: self.workspace.as_path().into(),
                    identity,
                },
            )?,
            None => return Ok(None),
        }
        Ok(Some(Journal::parse(records.collect(), end)?))
    }

    fn bound(&self, dir: &Dir, create: bool) -> io::Result<Journal> {
        self.load(dir, create)?
            .ok_or_else(|| denied("checkpoint task belongs to a different workspace"))
    }

    fn observed_targets(&self, targets: Vec<Target>) -> Vec<Target> {
        targets
            .into_iter()
            .map(|mut target| {
                target.observed = self
                    .observe(&PathBuf::from(&target.path))
                    .ok()
                    .filter(|stamp| {
                        stamp.matches_hash(&target.after_sha256)
                            || (matches!(stamp, Stamp::Directory { .. })
                                && target.before_sha256.is_none()
                                && target.after_sha256.is_none())
                    });
                target
            })
            .collect()
    }
}

impl CheckpointStore for FileCheckpointStore {
    fn checkpoint(
        &self,
        task_id: &str,
        path: &Path,
        op: CheckpointOp,
    ) -> Result<String, CheckpointError> {
        let _guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("checkpoint store lock was poisoned"))?;
        self.check_path(path)?;
        let dir = self.task_dir(task_id, true)?;
        let mut journal = self.bound(&dir, true)?;
        self.verify_index(task_id, &journal)?;
        let id = new_tool_id();
        let before = match op {
            CheckpointOp::Create => {
                if self.workspace().exists(path)? {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "create target appeared before checkpoint",
                    )
                    .into());
                }
                None
            }
            CheckpointOp::Modify | CheckpointOp::Move | CheckpointOp::Delete => {
                let mut source = self.workspace().open(path)?;
                let mut file = private_file(&dir, &id, true)?;
                let result = inspect_file(&mut source, Some(&mut file)).and_then(|stamp| {
                    file.sync_all()?;
                    sync_directory(&dir)?;
                    Ok(stamp)
                });
                drop(file);
                match result {
                    Ok(stamp) => Some(stamp),
                    Err(error) => {
                        let _ = dir.remove_file(&id);
                        return Err(error.into());
                    }
                }
            }
        };
        let backup = Backup {
            id: id.clone(),
            path: path.into(),
            op,
            before,
            created_at: Some(index::checkpoint_timestamp()?),
        };
        let row = index::record_for(task_id, &backup, None)?
            .ok_or_else(|| invalid("new checkpoint is missing its creation time"))?;
        append(&dir, &mut journal.end, &Record::Checkpoint { backup })?;
        self.checkpoint_index()?
            .insert_checkpoint(&row)
            .map_err(io::Error::other)?;
        Ok(id)
    }

    fn log_intent(&self, task_id: &str, intent: &Intent) -> Result<(), CheckpointError> {
        let _guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("checkpoint store lock was poisoned"))?;
        self.prune(std::time::SystemTime::now(), Some(task_id))?;
        let dir = self.task_dir(task_id, true)?;
        let mut journal = self.bound(&dir, true)?;
        if journal
            .calls
            .iter()
            .any(|call| call.id == intent.tool_call_id || call.effect.is_none())
        {
            return Err(invalid("task already has this call or an unresolved intent").into());
        }
        let used = journal
            .calls
            .iter()
            .flat_map(|call| &call.backups)
            .collect::<std::collections::BTreeSet<_>>();
        let mut backups = BTreeMap::new();
        let targets: Vec<_> = intent.targets.iter().map(Target::from).collect();
        let has_stage = has_write_stage(&intent.tool, &targets);
        for (index, target) in intent.targets.iter().enumerate() {
            self.check_path(&target.path)?;
            if has_stage && index == 1 {
                if target.before_sha256.is_some() || self.workspace().exists(&target.path)? {
                    return Err(invalid("write stage must be absent before the intent").into());
                }
                continue;
            }
            let path = NativePath::from(target.path.as_path());
            if let Some(backup) = journal.backups.values().rev().find(|backup| {
                !used.contains(&backup.id)
                    && backup.path == path
                    && backup.before.as_ref().and_then(Stamp::hash)
                        == target.before_sha256.as_deref()
            }) {
                backups.insert(target.path.clone(), backup.id.clone());
            } else if !restore::is_staged_entry(&target.path) {
                return Err(invalid("intent does not match a checkpoint").into());
            }
        }
        append(
            &dir,
            &mut journal.end,
            &Record::EffectIntended {
                tool: intent.tool.clone(),
                tool_call_id: intent.tool_call_id.clone(),
                approval_digest: intent.approval_digest.clone(),
                targets,
                backups: backups.into_values().collect(),
            },
        )?;
        Ok(())
    }

    fn log_write_stage(
        &self,
        task_id: &str,
        tool_call_id: &str,
        path: &Path,
        file: &cap_std::fs::File,
    ) -> Result<(), CheckpointError> {
        let _guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("checkpoint store lock was poisoned"))?;
        let dir = self.task_dir(task_id, false)?;
        let mut journal = self.bound(&dir, false)?;
        let call = journal
            .calls
            .iter()
            .find(|call| call.id == tool_call_id && call.effect.is_none())
            .ok_or_else(|| invalid("write stage has no pending intent"))?;
        if !has_write_stage(&call.tool, &call.targets)
            || PathBuf::from(&call.targets[1].path) != path
            || call.targets[1].observed.is_some()
        {
            return Err(invalid("write stage does not match the pending intent").into());
        }
        let (parent, name) = self.workspace().parent_and_name(path)?;
        super::verify_stage_name(&parent, &name, file)?;
        // Take the proof from the pinned file, not a subsequent lookup by name.
        let mut reader = file.try_clone()?;
        reader.rewind()?;
        let identity = inspect_file(&mut reader, None)?;
        if identity.hash() != call.targets[0].after_sha256.as_deref() {
            return Err(invalid("staged bytes do not match the intended write").into());
        }
        append(
            &dir,
            &mut journal.end,
            &Record::WriteStaged {
                tool_call_id: tool_call_id.to_owned(),
                path: path.into(),
                identity,
            },
        )?;
        Ok(())
    }

    fn log_effect(&self, task_id: &str, effect: &Effect) -> Result<(), CheckpointError> {
        self.log_move_effect(task_id, effect, &BTreeMap::new())
    }

    fn log_move_effect(
        &self,
        task_id: &str,
        effect: &Effect,
        created_directories: &BTreeMap<PathBuf, Option<Metadata>>,
    ) -> Result<(), CheckpointError> {
        let _guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("checkpoint store lock was poisoned"))?;
        let dir = self.task_dir(task_id, false)?;
        let mut journal = self.bound(&dir, false)?;
        let call = journal
            .calls
            .iter()
            .find(|call| call.id == effect.tool_call_id && call.effect.is_none())
            .ok_or_else(|| invalid("effect does not match a pending intent"))?;
        let mut targets = self.observed_targets(effect.targets.iter().map(Target::from).collect());
        if call.tool == "move_files" {
            for target in &mut targets {
                if target.before_sha256.is_none() && target.after_sha256.is_none() {
                    let path = PathBuf::from(&target.path);
                    let created = created_directories
                        .get(&path)
                        .and_then(Option::as_ref)
                        .map(Stamp::directory);
                    if let Some(created) = created {
                        target.witnessed_creation = true;
                        target.observed = Some(created);
                    }
                }
            }
        }
        if has_write_stage(&call.tool, &call.targets) {
            for target in &mut targets {
                if target.observed != call.targets[1].observed {
                    target.observed = None;
                }
            }
        }
        append(
            &dir,
            &mut journal.end,
            &Record::Effect {
                tool_call_id: effect.tool_call_id.clone(),
                state: effect.state,
                targets,
                recovered: false,
            },
        )?;
        Ok(())
    }

    fn undo_task(&self, task_id: &str) -> Result<UndoReport, CheckpointError> {
        self.undo(task_id, None)
    }

    fn undo_file(&self, task_id: &str, path: &Path) -> Result<UndoReport, CheckpointError> {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace.join(path)
        };
        self.check_path(&path)?;
        self.undo(task_id, Some(&path))
    }
}

#[cfg(test)]
mod lock_lifetime_tests {
    use super::*;

    fn assert_busy(home: &Path, workspace: &Path) {
        assert!(matches!(
            FileCheckpointStore::open(home, workspace),
            Err(CheckpointError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn rejected_contenders_do_not_release_the_active_store_lock() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let owner = FileCheckpointStore::open(home.path(), workspace.path()).unwrap();
        assert_busy(home.path(), workspace.path());
        assert_busy(home.path(), workspace.path());
        drop(owner);
        assert!(FileCheckpointStore::open(home.path(), workspace.path()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn clean_store_close_allows_reopen_with_a_surviving_duplicate() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let owner = FileCheckpointStore::open(home.path(), workspace.path()).unwrap();
        // Model a fork-inherited descriptor without depending on process scheduling.
        let duplicate = owner._lock.0.try_clone().unwrap();
        drop(owner);

        let next = FileCheckpointStore::open(home.path(), workspace.path())
            .expect("a closed checkpoint store must no longer exclude the next owner");
        drop(duplicate);
        assert_busy(home.path(), workspace.path());
        drop(next);
        assert!(FileCheckpointStore::open(home.path(), workspace.path()).is_ok());
    }
}
