use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Seek};
use std::path::{Path, PathBuf};

use cap_std::fs::{Dir, Permissions};
use thalion_core::tool::{CheckpointError, CheckpointOp, EffectState, UndoReport, new_tool_id};

use super::journal::{Backup, Call, NativePath, Record, Target, append};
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
        for task_id in self.task_ids()? {
            let dir = self.task_dir(&task_id, false)?;
            let (records, _) = super::journal::read(&dir)?;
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
            for call in &journal.calls {
                let state = if call.effect.is_none() {
                    let (state, targets) = self.infer(call);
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

    fn infer(&self, call: &Call) -> (EffectState, Vec<Target>) {
        if !matches!(
            call.tool.as_str(),
            "write_file" | "edit_file" | "move_files" | "delete_file"
        ) || call.targets.is_empty()
        {
            return (EffectState::Unknown, Vec::new());
        }
        let mut before = true;
        let mut after = true;
        let mut targets = call.targets.clone();
        let write_proof = if super::has_write_stage(&call.tool, &targets) {
            targets.pop().and_then(|target| target.observed)
        } else {
            None
        };
        for target in &mut targets {
            let Ok(observed) = self.observe(&read_path(target)) else {
                return (EffectState::Unknown, Vec::new());
            };
            before &= observed.matches_hash(&target.before_sha256);
            after &= observed.matches_hash(&target.after_sha256);
            if matches!(call.tool.as_str(), "write_file" | "edit_file") {
                if let Some(proof) = &write_proof {
                    after &= &observed == proof;
                } else if target.before_sha256.is_none() {
                    after = false;
                }
            }
            target.observed = Some(observed);
        }
        if before {
            (EffectState::NoneApplied, Vec::new())
        } else if after {
            (EffectState::Applied, targets)
        } else {
            (EffectState::Unknown, Vec::new())
        }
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
        let dir = self.task_dir(task, false)?;
        let mut journal = self.bound(&dir, false)?;
        let mut restored = BTreeSet::new();
        let mut conflicts = BTreeSet::new();
        let mut known: BTreeMap<PathBuf, Stamp> = BTreeMap::new();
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
                if let Some(state) = call.undone.get(&index) {
                    action.remember(state.clone(), &mut known);
                    action.follow_source(&mut selected);
                    continue;
                }
                if conflicts.contains(path)
                    || action
                        .counterpart()
                        .is_some_and(|path| conflicts.contains(path))
                {
                    conflicts.insert(path.to_owned());
                    continue;
                }
                let interrupted = call.undo_started.contains(&index);
                match self.reverse(&action, &dir, &known, interrupted, || {
                    if interrupted {
                        return Ok(());
                    }
                    append(
                        &dir,
                        &mut journal.end,
                        &Record::UndoStarted {
                            tool_call_id: call.id.clone(),
                            index,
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
                        append(
                            &dir,
                            &mut journal.end,
                            &Record::UndoCompleted {
                                tool_call_id: call.id.clone(),
                                index,
                                restored: state.clone(),
                            },
                        )?;
                        action.remember(state, &mut known);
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
        known: &BTreeMap<PathBuf, Stamp>,
        interrupted: bool,
        start: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Outcome> {
        let workspace = self.workspace();
        match action {
            Action::File {
                path,
                backup,
                after,
            } => {
                let current = self.observe(path)?;
                if backup.before.is_none() && current == Stamp::Missing {
                    start()?;
                    return Ok(Outcome::AlreadyRestored(current));
                }
                if interrupted
                    && current.matches_hash(
                        &backup
                            .before
                            .as_ref()
                            .and_then(Stamp::hash)
                            .map(str::to_owned),
                    )
                {
                    return Ok(Outcome::AlreadyRestored(current));
                }
                verify_after(path, &current, after, known)?;
                if let Some(before) = &backup.before {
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
                    start()?;
                    workspace.atomic_write_with(
                        path,
                        Some(permissions),
                        current.snapshot().as_ref(),
                        |temporary| {
                            io::copy(&mut source, temporary)?;
                            Ok(())
                        },
                    )?;
                    sync_directory(&parent)?;
                } else {
                    start()?;
                    self.remove_created(path, &current)?;
                }
                Ok(Outcome::Restored(Some(self.observe(path)?)))
            }
            Action::Move {
                source,
                current,
                after,
            } => {
                let moved = self.observe(current)?;
                let original = self.observe(source)?;
                if interrupted && moved == Stamp::Missing && after.as_ref() == Some(&original) {
                    return Ok(Outcome::AlreadyRestored(original));
                }
                if original != Stamp::Missing {
                    return Err(conflict());
                }
                verify_after(current, &moved, after, known)?;
                let expected = moved.snapshot().ok_or_else(conflict)?;
                let staging = current.with_file_name(format!(".thalion-undo-{}", new_tool_id()));
                let metadata = workspace.metadata(current)?;
                start()?;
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
                Ok(Outcome::Restored(Some(self.observe(source)?)))
            }
            Action::Directory { path, stamp } => {
                let current = self.observe(path)?;
                if current == Stamp::Missing {
                    start()?;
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
                start()?;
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

    fn remove_created(&self, path: &Path, expected: &Stamp) -> io::Result<()> {
        let (parent, name) = self.workspace().parent_and_name(path)?;
        let staged = format!(".thalion-undo-{}", new_tool_id());
        // Capture the actual entry before deleting it. If it changed, publish it
        // back without replacing a newly occupied public path.
        let stage = super::private_dir(&parent, &staged)?;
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
                        io::Error::other(format!("changed entry retained in {staged}: {error}"))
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

fn verify_after(
    path: &Path,
    current: &Stamp,
    after: &Option<Stamp>,
    known: &BTreeMap<PathBuf, Stamp>,
) -> io::Result<()> {
    if let Some(after) = after
        && (current == after
            || (known.get(path) == Some(current)
                && current.hash() == after.hash()
                && current.hash().is_some()))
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
        after: Option<Stamp>,
    },
    Directory {
        path: PathBuf,
        stamp: Option<Stamp>,
    },
}

impl Action<'_> {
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
    fn remember(&self, stamp: Option<Stamp>, known: &mut BTreeMap<PathBuf, Stamp>) {
        if let Some(stamp) = stamp {
            known.insert(self.primary().to_owned(), stamp);
        }
        if let Some(path) = self.counterpart() {
            known.insert(path.to_owned(), Stamp::Missing);
        }
    }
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
            if let Some(actual) = find(&target.path)
                && matches!(actual.observed, Some(Stamp::Directory { .. }))
            {
                actions.push((
                    index,
                    Action::Directory {
                        path: read_path(target),
                        stamp: actual.observed.clone(),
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
            actions.push((
                index,
                Action::Move {
                    source: read_path(source),
                    current: read_path(actual),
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
