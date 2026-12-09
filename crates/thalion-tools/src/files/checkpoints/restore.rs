use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Seek};
use std::path::{Path, PathBuf};

use cap_std::fs::{Dir, Permissions};
use thalion_core::store::CheckpointRecord;
use thalion_core::tool::{CheckpointError, CheckpointOp, EffectState, UndoReport, new_tool_id};

use super::index::{checkpoint_timestamp, compare_index};
use super::journal::{
    Backup, Call, IndexedRestore, Journal, NativePath, Record, Target, UndoAttempt, append,
};
use super::{
    FileCheckpointStore, RecoveryReport, Stamp, denied, inspect_file, invalid, sync_directory,
    valid_id,
};
use crate::files::movement::{STAGED_ENTRY, move_preserving_permissions};

pub(super) fn is_staged_entry(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == STAGED_ENTRY)
        && path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".thalion-move-"))
}

fn read_path(target: &Target) -> PathBuf {
    PathBuf::from(&target.path)
}

impl FileCheckpointStore {
    pub(super) fn recover(&self) -> Result<Vec<RecoveryReport>, CheckpointError> {
        let mut reports = Vec::new();
        let task_ids = self.task_ids()?;
        self.verify_index_tasks(&task_ids)?;
        for task_id in task_ids {
            let dir = self.task_dir(&task_id, false)?;
            let (records, _) = super::journal::read(&dir)?;
            if records.is_empty()
                && !self
                    .checkpoint_index()?
                    .task_checkpoints(&task_id)
                    .map_err(io::Error::other)?
                    .is_empty()
            {
                return Err(invalid("checkpoint index names a task with no journal").into());
            }
            let previously_recovered = records
                .iter()
                .filter_map(|record| match record {
                    Record::Effect {
                        tool_call_id,
                        state,
                        recovered: true,
                        ..
                    } => Some((tool_call_id.clone(), *state)),
                    _ => None,
                })
                .collect::<BTreeMap<_, _>>();
            let Some(mut journal) = self.load(&dir, false)? else {
                continue;
            };
            self.verify_index(&task_id, &journal)?;
            for call in &journal.calls {
                if let Some((_, targets)) = &call.effect
                    && call.undo_started.len() > call.undone.len()
                {
                    let mut retained = BTreeSet::new();
                    for (index, action) in actions(call, targets, &journal.backups)? {
                        if !call.undone.contains_key(&index)
                            && let Some(entry) =
                                self.retained_entry(call.undo_started.get(&index))?
                        {
                            retained.insert(entry);
                            retained.insert(action.primary().to_owned());
                            retained.extend(action.counterpart().map(Path::to_owned));
                        }
                    }
                    if !retained.is_empty() {
                        reports.push(RecoveryReport {
                            task_id: task_id.clone(),
                            tool_call_id: call.id.clone(),
                            state: EffectState::Unknown,
                            targets: retained.into_iter().collect(),
                        });
                        continue;
                    }
                }
                let state = if call.effect.is_none() {
                    let (state, targets) = self.infer(call, &journal.backups);
                    append(
                        &dir,
                        &mut journal.end,
                        &Record::Effect {
                            tool_call_id: call.id.clone(),
                            state,
                            targets,
                            recovered: true,
                        },
                    )?;
                    state
                } else if let Some(state) = previously_recovered.get(&call.id) {
                    *state
                } else {
                    continue;
                };
                reports.push(RecoveryReport {
                    task_id: task_id.clone(),
                    tool_call_id: call.id.clone(),
                    state,
                    targets: call.targets.iter().map(read_path).collect(),
                });
            }
        }
        Ok(reports)
    }

    fn infer(&self, call: &Call, backups: &BTreeMap<String, Backup>) -> (EffectState, Vec<Target>) {
        if super::has_write_stage(&call.tool, &call.targets) {
            return self.infer_write(call, backups, &call.targets[0], Some(&call.targets[1]));
        }
        if matches!(call.tool.as_str(), "write_file" | "edit_file")
            && let [target] = call.targets.as_slice()
        {
            return self.infer_write(call, backups, target, None);
        }
        if !matches!(call.tool.as_str(), "move_files" | "delete_file") || call.targets.is_empty() {
            return (EffectState::Unknown, Vec::new());
        }
        let mut before = true;
        let mut after = true;
        let mut targets = call.targets.clone();
        for target in &mut targets {
            let Ok(observed) = self.observe(&read_path(target)) else {
                return (EffectState::Unknown, Vec::new());
            };
            before &= observed.matches_hash(&target.before_sha256);
            after &= observed.matches_hash(&target.after_sha256);
            target.observed = Some(observed);
        }
        if call.tool == "move_files" {
            for (index, source) in targets
                .iter()
                .enumerate()
                .filter(|(_, target)| target.before_sha256.is_some())
            {
                let Some(destination) = targets.get(index + 1) else {
                    return (EffectState::Unknown, Vec::new());
                };
                let Some((_, proof)) = move_source_proof(call, backups, source) else {
                    return (EffectState::Unknown, Vec::new());
                };
                before &= source.observed.as_ref() == Some(proof);
                after &= destination.observed.as_ref() == Some(proof);
            }
        }
        if before {
            (EffectState::NoneApplied, Vec::new())
        } else if after {
            (EffectState::Applied, targets)
        } else {
            (EffectState::Unknown, Vec::new())
        }
    }

    fn retained_entry(&self, attempt: Option<&UndoAttempt>) -> io::Result<Option<PathBuf>> {
        let Some(entry) = attempt.and_then(|attempt| attempt.staged.as_ref()) else {
            return Ok(None);
        };
        let path = PathBuf::from(entry);
        self.check_path(&path)?;
        match self.workspace().symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            // An inaccessible staging path also requires a human decision.
            _ => Ok(Some(path)),
        }
    }

    fn infer_write(
        &self,
        call: &Call,
        backups: &BTreeMap<String, Backup>,
        target: &Target,
        stage: Option<&Target>,
    ) -> (EffectState, Vec<Target>) {
        // A remaining staging name could refer to a partial write or an unrelated file.
        if stage
            .is_some_and(|stage| !matches!(self.workspace().exists(&read_path(stage)), Ok(false)))
        {
            return (EffectState::Unknown, Vec::new());
        }
        let Ok(current) = self.observe(&read_path(target)) else {
            return (EffectState::Unknown, Vec::new());
        };
        let proven_publication =
            stage.and_then(|target| target.observed.as_ref()) == Some(&current);
        let before = call
            .backups
            .iter()
            .filter_map(|id| backups.get(id))
            .find(|backup| backup.path == target.path);
        // A legacy in-place write can only be attributed to the original file.
        let original = before.and_then(|backup| backup.before.as_ref());
        let same_original = matches!((original, &current),
            (Some(Stamp::File { device, inode, .. }), Stamp::File { device: dev, inode: ino, .. })
                if device == dev && inode == ino);
        let legacy_distinct_hashes = stage.is_none() && target.before_sha256 != target.after_sha256;
        let legacy_change =
            legacy_distinct_hashes && same_original && current.matches_hash(&target.after_sha256);
        if proven_publication || legacy_change {
            let mut published = target.clone();
            published.observed = Some(current);
            return (EffectState::Applied, vec![published]);
        }
        if (legacy_distinct_hashes && same_original && current.matches_hash(&target.before_sha256))
            || before
                .is_some_and(|backup| backup.before.as_ref().unwrap_or(&Stamp::Missing) == &current)
        {
            return (EffectState::NoneApplied, Vec::new());
        }
        (EffectState::Unknown, Vec::new())
    }

    pub(super) fn undo(
        &self,
        task: &str,
        only: Option<&Path>,
    ) -> Result<UndoReport, CheckpointError> {
        let _guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("checkpoint store lock was poisoned"))?;
        let rows = self
            .checkpoint_index()?
            .task_checkpoints(task)
            .map_err(io::Error::other)?;
        let dir = match self.task_dir(task, false) {
            Err(CheckpointError::UnknownTask { .. }) if !rows.is_empty() => {
                return Err(invalid("checkpoint index names a task with no journal").into());
            }
            result => result?,
        };
        let mut journal = self.bound(&dir, false)?;
        compare_index(task, &journal, &rows)?;
        let mut restored = BTreeSet::new();
        let mut conflicts = BTreeSet::new();
        let mut known = BTreeMap::new();
        let mut selected = only.map(Path::to_owned);
        for call in journal.calls.iter().rev() {
            let Some((state, effect)) = &call.effect else {
                conflicts.extend(
                    call.targets
                        .iter()
                        .map(read_path)
                        .filter(|path| selected.as_deref().is_none_or(|only| only == path)),
                );
                continue;
            };
            if *state == EffectState::Unknown {
                conflicts.extend(
                    call.targets
                        .iter()
                        .map(read_path)
                        .filter(|path| selected.as_deref().is_none_or(|only| only == path)),
                );
                continue;
            }
            if *state == EffectState::NoneApplied {
                continue;
            }
            let actions = actions(call, effect, &journal.backups)?;
            for (index, action) in actions.into_iter().rev() {
                if !action.applies_to(selected.as_deref()) {
                    continue;
                }
                let path = action.primary();
                let previous = call.undo_started.get(&index);
                let prepared = previous.and_then(|attempt| attempt.expected.as_ref());
                if let Some(completed) = call.undone.get(&index) {
                    // Legacy completions sampled the public path after publication.
                    action.remember(
                        completed
                            .restored
                            .as_ref()
                            .filter(|stamp| Some(*stamp) == prepared),
                        &mut known,
                    );
                    action.follow_source(&mut selected);
                    continue;
                }
                if let Some(entry) = self.retained_entry(previous)? {
                    conflicts.insert(entry);
                    conflicts.insert(path.to_owned());
                }
                if conflicts.contains(path)
                    || action
                        .counterpart()
                        .is_some_and(|path| conflicts.contains(path))
                {
                    conflicts.insert(path.to_owned());
                    conflicts.extend(action.counterpart().map(Path::to_owned));
                    continue;
                }
                match self.reverse(&action, &dir, &known, previous, |expected, staged| {
                    let attempt = UndoAttempt {
                        expected: expected.cloned(),
                        staged: staged.map(NativePath::from),
                    };
                    if previous == Some(&attempt) {
                        return Ok(());
                    }
                    append(
                        &dir,
                        &mut journal.end,
                        &Record::UndoStarted {
                            tool_call_id: call.id.clone(),
                            index,
                            attempt,
                        },
                    )
                }) {
                    Ok(outcome @ (Outcome::Restored(_) | Outcome::AlreadyRestored(_))) => {
                        let changed = matches!(outcome, Outcome::Restored(_));
                        let state = match outcome {
                            Outcome::Restored(state) => state,
                            Outcome::AlreadyRestored(stamp) => Some(stamp),
                            Outcome::Kept => None,
                        };
                        let checkpoint_ids: Vec<_> =
                            action.indexed_checkpoint_ids().map(str::to_owned).collect();
                        let indexed = if checkpoint_ids.is_empty() {
                            None
                        } else {
                            Some(IndexedRestore {
                                checkpoint_ids,
                                restored_at: checkpoint_timestamp()?,
                            })
                        };
                        append(
                            &dir,
                            &mut journal.end,
                            &Record::UndoCompleted {
                                tool_call_id: call.id.clone(),
                                index,
                                restored: state.clone(),
                                indexed: indexed.clone(),
                            },
                        )?;
                        if let Some(indexed) = indexed {
                            self.write_restore_index(task, &indexed)?;
                        }
                        action.remember(state.as_ref(), &mut known);
                        action.follow_source(&mut selected);
                        if changed && !matches!(action, Action::Directory { .. }) {
                            if let Some(current) = action.counterpart() {
                                restored.remove(current);
                            }
                            restored.insert(path.to_owned());
                        }
                    }
                    Ok(Outcome::Kept) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::AlreadyExists
                                | io::ErrorKind::NotFound
                                | io::ErrorKind::PermissionDenied
                                | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        conflicts.insert(path.to_owned());
                        if let Some(path) = action.counterpart() {
                            conflicts.insert(path.to_owned());
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(UndoReport {
            files_restored: restored.len().try_into().unwrap_or(u32::MAX),
            conflicts: conflicts.into_iter().collect(),
        })
    }

    fn reverse(
        &self,
        action: &Action<'_>,
        journal_dir: &Dir,
        known: &BTreeMap<PathBuf, RestoredFile>,
        previous: Option<&UndoAttempt>,
        mut start: impl FnMut(Option<&Stamp>, Option<&Path>) -> io::Result<()>,
    ) -> io::Result<Outcome> {
        let workspace = self.workspace();
        let prepared = previous.and_then(|attempt| attempt.expected.as_ref());
        match action {
            Action::File {
                path,
                backup,
                after,
            } => {
                let current = self.observe(path)?;
                if prepared == Some(&current) {
                    return Ok(Outcome::AlreadyRestored(current));
                }
                if previous.is_none() && backup.before.is_none() && current == Stamp::Missing {
                    start(Some(&current), None)?;
                    return Ok(Outcome::AlreadyRestored(current));
                }
                verify_after(path, &current, after, known)?;
                let restored = if let Some(before) = &backup.before {
                    if !valid_id(&backup.id) {
                        return Err(invalid("invalid backup ID"));
                    }
                    let mut source =
                        super::super::open_regular(journal_dir, Path::new(&backup.id))?;
                    if inspect_file(&mut source, None)?.hash() != before.hash() {
                        return Err(invalid("checkpoint backup does not match its hash"));
                    }
                    source.rewind()?;
                    let (parent, name) = workspace.parent_and_name(path)?;
                    let permissions = restored_permissions(&parent, &name, before)?;
                    let staged = super::super::write_stage_path(path);
                    // A crash during the copy must leave its exact location discoverable.
                    start(None, Some(&staged))?;
                    workspace
                        .atomic_write_prepared(
                            path,
                            &staged,
                            Some(permissions),
                            current.snapshot().as_ref(),
                            |temporary| {
                                io::copy(&mut source, temporary)?;
                                Ok(())
                            },
                            |temporary| {
                                temporary.rewind()?;
                                let stamp = inspect_file(temporary, None)?;
                                if stamp.hash() != before.hash() || self.observe(path)? != current {
                                    return Err(conflict());
                                }
                                start(Some(&stamp), Some(&staged))?;
                                Ok(stamp)
                            },
                        )
                        .map_err(|failure| failure.error)?
                } else {
                    let staging = path.with_file_name(format!(".thalion-undo-{}", new_tool_id()));
                    start(Some(&Stamp::Missing), Some(&staging.join(STAGED_ENTRY)))?;
                    self.remove_created(path, &current, &staging)?;
                    Stamp::Missing
                };
                if self.observe(path)? != restored {
                    return Err(conflict());
                }
                Ok(Outcome::Restored(Some(restored)))
            }
            Action::Move {
                source,
                current,
                after,
                ..
            } => {
                let moved = self.observe(current)?;
                let original = self.observe(source)?;
                if moved == Stamp::Missing && prepared == Some(&original) {
                    return Ok(Outcome::AlreadyRestored(original));
                }
                if original != Stamp::Missing {
                    return Err(conflict());
                }
                verify_after(current, &moved, after, known)?;
                let expected = moved.snapshot().ok_or_else(conflict)?;
                let staging = current.with_file_name(format!(".thalion-undo-{}", new_tool_id()));
                let mut file = workspace.open(current)?;
                let metadata = file.metadata()?;
                if inspect_file(&mut file, None)? != moved {
                    return Err(conflict());
                }
                start(Some(&moved), Some(&staging.join(STAGED_ENTRY)))?;
                move_preserving_permissions(
                    &workspace, current, source, &metadata, &expected, &staging,
                )
                .map_err(|error| match error {
                    crate::files::movement::MoveFailure::Unchanged(error) => error,
                    crate::files::movement::MoveFailure::Partial { message, .. } => {
                        io::Error::other(message)
                    }
                })?;
                sync_directory(&workspace.parent_and_name(source)?.0)?;
                sync_directory(&workspace.parent_and_name(current)?.0)?;
                if self.observe(source)? != moved {
                    return Err(conflict());
                }
                Ok(Outcome::Restored(Some(moved)))
            }
            Action::Directory { path, stamp, .. } => {
                let current = self.observe(path)?;
                if current == Stamp::Missing {
                    start(Some(&Stamp::Missing), None)?;
                    return Ok(Outcome::AlreadyRestored(current));
                }
                if stamp.as_ref() != Some(&current) || !matches!(current, Stamp::Directory { .. }) {
                    return Err(conflict());
                }
                let directory = workspace.open_dir(path)?;
                if Stamp::directory(&directory.dir_metadata()?) != current {
                    return Err(conflict());
                }
                if directory.entries()?.next().transpose()?.is_some() {
                    return Ok(Outcome::Kept);
                }
                start(Some(&Stamp::Missing), None)?;
                match directory.remove_open_dir() {
                    Ok(()) => {
                        sync_directory(&workspace.parent_and_name(path)?.0)?;
                        Ok(Outcome::Restored(Some(Stamp::Missing)))
                    }
                    Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                        Ok(Outcome::Kept)
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }

    fn remove_created(&self, path: &Path, expected: &Stamp, staging: &Path) -> io::Result<()> {
        let (parent, name) = self.workspace().parent_and_name(path)?;
        let staged = staging
            .file_name()
            .ok_or_else(|| invalid("missing staging name"))?;
        // Capture the actual entry before deleting it. If it changed, publish it
        // back without replacing a newly occupied public path.
        let stage = crate::files::movement::create_staging(&parent, Path::new(staged))?;
        let result = (|| {
            parent.rename(&name, &stage, STAGED_ENTRY)?;
            let valid = super::super::open_regular(&stage, Path::new(STAGED_ENTRY))
                .and_then(|mut file| inspect_file(&mut file, None))
                .is_ok_and(|stamp| &stamp == expected);
            if valid {
                stage.remove_file(STAGED_ENTRY)?;
            } else {
                stage
                    .hard_link(STAGED_ENTRY, &parent, &name)
                    .map_err(|error| {
                        io::Error::other(format!(
                            "changed entry retained in {}: {error}",
                            staging.display()
                        ))
                    })?;
                stage.remove_file(STAGED_ENTRY)?;
                return Err(conflict());
            }
            Ok(())
        })();
        if result.is_ok() || stage.symlink_metadata(STAGED_ENTRY).is_err() {
            stage.remove_open_dir()?;
        }
        sync_directory(&parent)?;
        result
    }
}

fn restored_permissions(parent: &Dir, name: &Path, backup: &Stamp) -> io::Result<Permissions> {
    let Stamp::File { mode, .. } = backup else {
        return Err(invalid("backup is not a file"));
    };
    #[cfg(unix)]
    {
        let _ = (parent, name);
        Ok(cap_std::fs::PermissionsExt::from_mode(*mode))
    }
    #[cfg(windows)]
    {
        let mut permissions = match parent.symlink_metadata(name) {
            Ok(metadata) => metadata.permissions(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                parent.dir_metadata()?.permissions()
            }
            Err(error) => return Err(error),
        };
        permissions.set_readonly(*mode != 0);
        Ok(permissions)
    }
}

fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "undo target changed")
}

// A restored copy has a fresh inode. Carry the exact version it represents so
// successive undos can cross that copy without crossing an external replacement.
struct RestoredFile {
    published: Stamp,
    original: Stamp,
}

fn verify_after(
    path: &Path,
    current: &Stamp,
    after: &Option<Stamp>,
    known: &BTreeMap<PathBuf, RestoredFile>,
) -> io::Result<()> {
    if let Some(after) = after
        && (current == after
            || known.get(path).is_some_and(|restored| {
                &restored.published == current && &restored.original == after
            }))
    {
        Ok(())
    } else {
        Err(conflict())
    }
}

enum Outcome {
    Restored(Option<Stamp>),
    AlreadyRestored(Stamp),
    Kept,
}

enum Action<'a> {
    File {
        path: PathBuf,
        backup: &'a Backup,
        after: Option<Stamp>,
    },
    Move {
        source: PathBuf,
        current: PathBuf,
        backup: Option<&'a Backup>,
        destination_backup: Option<&'a Backup>,
        after: Option<Stamp>,
    },
    Directory {
        path: PathBuf,
        stamp: Option<Stamp>,
        backup: Option<&'a Backup>,
    },
}

impl Action<'_> {
    fn indexed_checkpoint_ids(&self) -> impl Iterator<Item = &str> {
        self.checkpoint_backups()
            .into_iter()
            .flatten()
            .filter(|backup| backup.created_at.is_some())
            .map(|backup| backup.id.as_str())
    }

    fn checkpoint_backups(&self) -> [Option<&Backup>; 2] {
        match self {
            Self::File { backup, .. } => [Some(*backup), None],
            Self::Move {
                backup,
                destination_backup,
                ..
            } => [*backup, *destination_backup],
            Self::Directory { backup, .. } => [*backup, None],
        }
    }

    fn primary(&self) -> &Path {
        match self {
            Self::File { path, .. } | Self::Directory { path, .. } => path,
            Self::Move { source, .. } => source,
        }
    }
    fn counterpart(&self) -> Option<&Path> {
        match self {
            Self::Move { current, .. } => Some(current),
            _ => None,
        }
    }
    fn applies_to(&self, only: Option<&Path>) -> bool {
        only.is_none_or(|path| {
            path == self.primary() || self.counterpart().is_some_and(|current| current == path)
        })
    }
    fn follow_source(&self, selected: &mut Option<PathBuf>) {
        if let Self::Move {
            source, current, ..
        } = self
            && selected.as_ref() == Some(current)
        {
            *selected = Some(source.clone());
        }
    }
    fn remember(&self, published: Option<&Stamp>, known: &mut BTreeMap<PathBuf, RestoredFile>) {
        let original = match self {
            Self::File { backup, .. } => backup.before.as_ref(),
            Self::Move { after, .. } => after.as_ref(),
            Self::Directory { .. } => None,
        };
        let path = self.primary();
        if let (Some(published), Some(original)) = (published, original) {
            known.insert(
                path.to_owned(),
                RestoredFile {
                    published: published.clone(),
                    original: original.clone(),
                },
            );
        } else {
            known.remove(path);
        }
        if let Some(path) = self.counterpart() {
            known.remove(path);
        }
    }
}

fn creation_checkpoint<'a>(
    call: &Call,
    backups: &'a BTreeMap<String, Backup>,
    path: &NativePath,
) -> Option<&'a Backup> {
    call.backups
        .iter()
        .filter_map(|id| backups.get(id))
        .find(|backup| backup.op == CheckpointOp::Create && &backup.path == path)
}

// Same-volume publication links the exact file that was checkpointed. The
// content hash and the destination's current inode alone cannot establish that.
fn move_source_proof<'a>(
    call: &Call,
    backups: &'a BTreeMap<String, Backup>,
    source: &Target,
) -> Option<(&'a Backup, &'a Stamp)> {
    let backup = call
        .backups
        .iter()
        .filter_map(|id| backups.get(id))
        .find(|backup| backup.op == CheckpointOp::Move && backup.path == source.path)?;
    let stamp = backup
        .before
        .as_ref()
        .filter(|stamp| stamp.hash().is_some() && stamp.matches_hash(&source.before_sha256))?;
    Some((backup, stamp))
}

// Derive the expected checkpoint set from the same completed action used for
// undo. A previous binary can append a valid legacy completion to a new
// journal; agreement with the remaining NULL SQL timestamps is not enough.
pub(super) fn index_completed_actions(journal: &Journal) -> io::Result<BTreeMap<String, String>> {
    let mut restored = BTreeMap::new();
    for call in &journal.calls {
        if call.undone.is_empty()
            || (!call
                .undone
                .values()
                .any(|completion| completion.indexed.is_some())
                && !call.backups.iter().any(|id| {
                    journal
                        .backups
                        .get(id)
                        .is_some_and(|backup| backup.created_at.is_some())
                }))
        {
            continue; // A genuine M0 completion needs no index metadata.
        }
        let Some((EffectState::Applied | EffectState::Partial, effect)) = &call.effect else {
            return Err(invalid("indexed undo lacks a completed journal action"));
        };
        let actions: BTreeMap<_, _> = actions(call, effect, &journal.backups)?
            .into_iter()
            .collect();
        for (index, completion) in &call.undone {
            let action = actions
                .get(index)
                .ok_or_else(|| invalid("indexed undo names an unknown journal action"))?;
            let expected: BTreeSet<_> = action.indexed_checkpoint_ids().collect();
            if expected.is_empty() && completion.indexed.is_none() {
                continue;
            }
            let metadata = completion
                .indexed
                .as_ref()
                .ok_or_else(|| invalid("timestamped checkpoint has no indexed undo completion"))?;
            let ids: BTreeSet<_> = metadata.checkpoint_ids.iter().map(String::as_str).collect();
            if ids.is_empty()
                || ids.len() != metadata.checkpoint_ids.len()
                || ids != expected
                || !CheckpointRecord::is_utc_timestamp(&metadata.restored_at)
            {
                return Err(invalid(
                    "undo completion does not match its indexed checkpoints",
                ));
            }
            for id in ids {
                if restored
                    .insert(id.to_owned(), metadata.restored_at.clone())
                    .is_some()
                {
                    return Err(invalid("duplicate indexed undo completion"));
                }
            }
        }
    }
    Ok(restored)
}

fn actions<'a>(
    call: &Call,
    effect: &[Target],
    backups: &'a BTreeMap<String, Backup>,
) -> io::Result<Vec<(usize, Action<'a>)>> {
    let find = |path: &NativePath| effect.iter().find(|target| &target.path == path);
    let mut actions = Vec::new();
    // Directory actions come first so reversing the list removes them last.
    if call.tool == "move_files" {
        for (index, target) in call.targets.iter().enumerate() {
            if target.before_sha256.is_some()
                || target.after_sha256.is_some()
                || is_staged_entry(&read_path(target))
            {
                continue;
            }
            if let Some(actual) = find(&target.path) {
                actions.push((
                    index,
                    Action::Directory {
                        path: read_path(target),
                        backup: creation_checkpoint(call, backups, &target.path),
                        stamp: actual
                            .observed
                            .clone()
                            .filter(|_| actual.witnessed_creation),
                    },
                ));
            }
        }
        for (index, source) in call
            .targets
            .iter()
            .enumerate()
            .filter(|(_, target)| target.before_sha256.is_some())
        {
            let [_, destination, staged, ..] = &call.targets[index..] else {
                return Err(invalid("incomplete move intent"));
            };
            if !is_staged_entry(&read_path(staged)) {
                return Err(invalid("move intent has no staging entry"));
            }
            let Some(staging_result) = find(&staged.path) else {
                continue;
            };
            // The private stage name identifies the precise attempted pair.
            // Successful publication records source, destination and stage in order.
            let published = effect.windows(3).find_map(|items| {
                let [from, to, stage] = items else {
                    return None;
                };
                (stage.path == staged.path
                    && from.path == source.path
                    && to.path == destination.path
                    && to.after_sha256 == source.before_sha256)
                    .then_some(to)
            });
            let (actual, after) = match (published, &staging_result.observed) {
                (Some(actual), Some(Stamp::Missing)) => (actual, actual.observed.clone()),
                (Some(actual), _) => (actual, None),
                (None, Some(Stamp::File { .. })) => {
                    (staging_result, staging_result.observed.clone())
                }
                (None, None) => (staging_result, None),
                (None, Some(_)) => continue,
            };
            let proof = move_source_proof(call, backups, source);
            let after = after.filter(|observed| Some(observed) == proof.map(|(_, stamp)| stamp));
            actions.push((
                index,
                Action::Move {
                    source: read_path(source),
                    current: read_path(actual),
                    backup: proof.map(|(backup, _)| backup),
                    destination_backup: published
                        .and_then(|_| creation_checkpoint(call, backups, &destination.path)),
                    after,
                },
            ));
        }
    } else {
        for (index, target) in call.targets.iter().enumerate() {
            let Some(actual) = find(&target.path) else {
                continue;
            };
            let backup = call
                .backups
                .iter()
                .filter_map(|id| backups.get(id))
                .find(|backup| backup.path == target.path)
                .ok_or_else(|| denied("undo target has no checkpoint"))?;
            if backup.op == CheckpointOp::Move {
                return Err(invalid("unexpected move checkpoint"));
            }
            actions.push((
                index,
                Action::File {
                    path: read_path(target),
                    backup,
                    after: actual.observed.clone(),
                },
            ));
        }
    }
    Ok(actions)
}
