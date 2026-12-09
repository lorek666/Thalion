use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, File, OpenOptions};
use serde::{Deserialize, Serialize};
use thalion_core::tool::{CheckpointOp, EffectState, EffectTarget};

use super::{Stamp, invalid, sync_directory};

const JOURNAL: &str = "journal.jsonl";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum NativePath {
    Text(String),
    #[cfg(unix)]
    Bytes {
        unix: Vec<u8>,
    },
    #[cfg(windows)]
    Wide {
        windows: Vec<u16>,
    },
}

impl From<&Path> for NativePath {
    fn from(path: &Path) -> Self {
        if let Some(text) = path.to_str() {
            return Self::Text(text.to_owned());
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Self::Bytes {
                unix: path.as_os_str().as_bytes().to_vec(),
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            Self::Wide {
                windows: path.as_os_str().encode_wide().collect(),
            }
        }
    }
}

impl From<&NativePath> for PathBuf {
    fn from(path: &NativePath) -> Self {
        match path {
            NativePath::Text(text) => Self::from(text),
            #[cfg(unix)]
            NativePath::Bytes { unix } => {
                use std::os::unix::ffi::OsStringExt;
                Self::from(std::ffi::OsString::from_vec(unix.clone()))
            }
            #[cfg(windows)]
            NativePath::Wide { windows } => {
                use std::os::windows::ffi::OsStringExt;
                Self::from(std::ffi::OsString::from_wide(windows))
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Target {
    pub path: NativePath,
    pub before_sha256: Option<String>,
    pub after_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Stamp>,
    // Earlier journals observed the directory only after all moves had finished.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub witnessed_creation: bool,
}

impl From<&EffectTarget> for Target {
    fn from(target: &EffectTarget) -> Self {
        Self {
            path: target.path.as_path().into(),
            before_sha256: target.before_sha256.clone(),
            after_sha256: target.after_sha256.clone(),
            observed: None,
            witnessed_creation: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Backup {
    pub id: String,
    pub path: NativePath,
    pub op: CheckpointOp,
    pub before: Option<Stamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct IndexedRestore {
    pub checkpoint_ids: Vec<String>,
    pub restored_at: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct UndoAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<Stamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<NativePath>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Record {
    Workspace {
        path: NativePath,
        identity: Stamp,
    },
    Checkpoint {
        backup: Backup,
    },
    EffectIntended {
        tool: String,
        tool_call_id: String,
        approval_digest: String,
        targets: Vec<Target>,
        backups: Vec<String>,
    },
    WriteStaged {
        tool_call_id: String,
        path: NativePath,
        identity: Stamp,
    },
    Effect {
        tool_call_id: String,
        state: EffectState,
        targets: Vec<Target>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recovered: bool,
    },
    UndoStarted {
        tool_call_id: String,
        index: usize,
        #[serde(flatten)]
        attempt: UndoAttempt,
    },
    UndoCompleted {
        tool_call_id: String,
        index: usize,
        restored: Option<Stamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        indexed: Option<IndexedRestore>,
    },
}

pub(super) fn private_file(dir: &Dir, name: &str, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create_new(create)
        .follow(FollowSymlinks::No);
    #[cfg(unix)]
    cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = dir.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("checkpoint storage entry is not a regular file"));
    }
    Ok(file)
}

// A torn last frame has no newline. Preserve all complete records and discard
// just that frame before the next append. A malformed complete record fails closed.
pub(super) fn read(dir: &Dir) -> io::Result<(Vec<Record>, u64)> {
    let mut file = match super::super::open_regular(dir, Path::new(JOURNAL)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let end = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let records = bytes[..end]
        .split_inclusive(|byte| *byte == b'\n')
        .map(|line| {
            serde_json::from_slice(line)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
        .collect::<io::Result<_>>()?;
    Ok((records, end as u64))
}

pub(super) fn append(dir: &Dir, end: &mut u64, record: &Record) -> io::Result<()> {
    let mut file = match private_file(dir, JOURNAL, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => private_file(dir, JOURNAL, true)?,
        Err(error) => return Err(error),
    };
    if file.metadata()?.len() != *end {
        file.set_len(*end)?;
    }
    // The store owns the writer lock. Seek on a writable handle so Windows
    // also permits truncating a torn final frame.
    file.seek(SeekFrom::Start(*end))?;
    let mut frame = serde_json::to_vec(record).map_err(io::Error::other)?;
    frame.push(b'\n');
    file.write_all(&frame)?;
    file.sync_all()?;
    sync_directory(dir)?;
    *end += frame.len() as u64;
    Ok(())
}

pub(super) struct CompletedUndo {
    pub restored: Option<Stamp>,
    pub indexed: Option<IndexedRestore>,
}

pub(super) struct Call {
    pub id: String,
    pub tool: String,
    pub targets: Vec<Target>,
    pub backups: Vec<String>,
    pub effect: Option<(EffectState, Vec<Target>)>,
    pub undo_started: BTreeMap<usize, UndoAttempt>,
    pub undone: BTreeMap<usize, CompletedUndo>,
}

pub(super) struct Journal {
    pub backups: BTreeMap<String, Backup>,
    pub indexed_restores: BTreeMap<String, String>,
    pub calls: Vec<Call>,
    pub end: u64,
}

impl Journal {
    pub fn parse(records: Vec<Record>, end: u64) -> io::Result<Self> {
        let mut journal = Self {
            backups: BTreeMap::new(),
            indexed_restores: BTreeMap::new(),
            calls: Vec::new(),
            end,
        };
        let mut indices = BTreeMap::new();
        for record in records {
            let id = match record {
                Record::Workspace { .. } => return Err(invalid("unexpected workspace record")),
                Record::Checkpoint { backup } => {
                    if journal.backups.insert(backup.id.clone(), backup).is_some() {
                        return Err(invalid("duplicate checkpoint ID"));
                    }
                    continue;
                }
                Record::EffectIntended {
                    tool,
                    tool_call_id,
                    targets,
                    backups,
                    ..
                } => {
                    if indices
                        .insert(tool_call_id.clone(), journal.calls.len())
                        .is_some()
                    {
                        return Err(invalid("duplicate tool call ID"));
                    }
                    journal.calls.push(Call {
                        id: tool_call_id,
                        tool,
                        targets,
                        backups,
                        effect: None,
                        undo_started: BTreeMap::new(),
                        undone: BTreeMap::new(),
                    });
                    continue;
                }
                Record::WriteStaged {
                    ref tool_call_id, ..
                }
                | Record::Effect {
                    ref tool_call_id, ..
                }
                | Record::UndoStarted {
                    ref tool_call_id, ..
                }
                | Record::UndoCompleted {
                    ref tool_call_id, ..
                } => tool_call_id,
            };
            let index = *indices
                .get(id)
                .ok_or_else(|| invalid("journal record without an intent"))?;
            let call = &mut journal.calls[index];
            match record {
                Record::WriteStaged { path, identity, .. }
                    if call.effect.is_none()
                        && super::has_write_stage(&call.tool, &call.targets)
                        && call.targets[1].path == path
                        && call.targets[1].observed.is_none()
                        && identity.hash().is_some()
                        && identity.hash() == call.targets[0].after_sha256.as_deref() =>
                {
                    call.targets[1].observed = Some(identity);
                }
                Record::Effect { state, targets, .. } if call.effect.is_none() => {
                    call.effect = Some((state, targets))
                }
                Record::UndoStarted { index, attempt, .. } if !call.undone.contains_key(&index) => {
                    // A retry can prepare a fresh file before publication.
                    call.undo_started.insert(index, attempt);
                }
                Record::UndoCompleted {
                    index,
                    restored,
                    indexed,
                    ..
                } if call.undo_started.contains_key(&index)
                    && !call.undone.contains_key(&index) =>
                {
                    call.undone
                        .insert(index, CompletedUndo { restored, indexed });
                }
                _ => return Err(invalid("inconsistent journal record")),
            }
        }
        journal.indexed_restores = super::restore::index_completed_actions(&journal)?;
        Ok(journal)
    }
}
