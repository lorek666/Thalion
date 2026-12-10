use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use thalion_core::agent::ApprovalRequest;
use thalion_core::permission::UserAnswer;
use thalion_core::tool::new_tool_id;
use tokio::sync::oneshot;

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewKey {
    pub(super) task: String,
    call: String,
    digest: String,
    ticket: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct MovePair {
    pub(super) from: String,
    pub(super) to: String,
}

#[derive(Clone, Serialize)]
pub(crate) struct MovePreview {
    pub(super) key: ReviewKey,
    pub(super) moves: Vec<MovePair>,
}

pub(super) struct Reviews {
    workspace: PathBuf,
    pending: Mutex<Option<(ReviewKey, oneshot::Sender<UserAnswer>)>>,
}

pub(super) struct Offered<'a> {
    slot: &'a Reviews,
    pub(super) preview: MovePreview,
    receiver: oneshot::Receiver<UserAnswer>,
}

impl Offered<'_> {
    pub(super) async fn wait(mut self) -> UserAnswer {
        (&mut self.receiver).await.unwrap_or(UserAnswer::Refused)
    }
}

impl Drop for Offered<'_> {
    fn drop(&mut self) {
        self.slot.answer(&self.preview.key, false);
    }
}

impl Reviews {
    pub(super) fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_owned(),
            pending: Mutex::default(),
        }
    }

    pub(super) fn offer(&self, task: &str, request: &ApprovalRequest) -> Option<Offered<'_>> {
        let (pairs, remainder) = request.paths.as_chunks::<2>();
        if request.tool != "move_files"
            || request.argv.is_some()
            || request.network_destination.is_some()
            || pairs.is_empty()
            || !remainder.is_empty()
        {
            return None;
        }
        let moves = pairs
            .iter()
            .map(|[from, to]| {
                Some(MovePair {
                    from: display_path(from.strip_prefix(&self.workspace).ok()?)?,
                    to: display_path(to.strip_prefix(&self.workspace).ok()?)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let mut slot = self.pending.lock().ok()?;
        if slot.is_some() {
            return None;
        }
        let key = ReviewKey {
            task: task.to_owned(),
            call: request.tool_call_id.clone(),
            digest: request.approval_digest.clone(),
            ticket: new_tool_id(),
        };
        let (sender, receiver) = oneshot::channel();
        *slot = Some((key.clone(), sender));
        Some(Offered {
            slot: self,
            preview: MovePreview { key, moves },
            receiver,
        })
    }

    pub(super) fn answer(&self, key: &ReviewKey, approve: bool) -> bool {
        let Some((_, sender)) = self
            .pending
            .lock()
            .ok()
            .and_then(|mut slot| slot.take_if(|(waiting, _)| waiting == key))
        else {
            return false;
        };
        sender
            .send(if approve {
                UserAnswer::Approved
            } else {
                UserAnswer::Refused
            })
            .is_ok()
    }
}

fn display_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.is_empty() || !path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        || text.chars().any(|ch| ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return None;
    }
    Some(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use thalion_core::permission::Risk;

    fn request(root: &Path) -> ApprovalRequest {
        ApprovalRequest {
            tool_call_id: "call-1".into(),
            tool: "move_files".into(),
            summary_key: "tools.move_files".into(),
            risk: Risk::Normal,
            approval_digest: "a".repeat(64),
            paths: ["a.txt", "文本/a.txt", "b.pdf", "PDF/b.pdf"]
                .map(|path| root.join(path))
                .into(),
            argv: None,
            network_destination: None,
        }
    }

    #[tokio::test]
    async fn approvals_match_the_displayed_pairs_and_are_single_use() {
        let folder = tempfile::tempdir().unwrap();
        let slot = Reviews::new(folder.path());
        let request = request(folder.path());
        let pending = slot.offer("task-1", &request).unwrap();
        assert_eq!(
            pending.preview.moves[0],
            MovePair {
                from: "a.txt".into(),
                to: "文本/a.txt".into()
            }
        );
        assert_eq!(
            pending.preview.moves[1],
            MovePair {
                from: "b.pdf".into(),
                to: "PDF/b.pdf".into()
            }
        );
        let key = pending.preview.key.clone();
        for changed in [
            ReviewKey {
                task: "task-2".into(),
                ..key.clone()
            },
            ReviewKey {
                call: "call-2".into(),
                ..key.clone()
            },
            ReviewKey {
                digest: "b".repeat(64),
                ..key.clone()
            },
            ReviewKey {
                ticket: "stale".into(),
                ..key.clone()
            },
        ] {
            assert!(!slot.answer(&changed, true));
        }
        assert!(slot.offer("task-1", &request).is_none());
        assert!(slot.answer(&key, true));
        assert!(!slot.answer(&key, true));
        assert_eq!(pending.wait().await, UserAnswer::Approved);
        let repeated = slot.offer("task-1", &request).unwrap();
        assert!(!slot.answer(&key, true));
        assert!(slot.answer(&repeated.preview.key, false));
        assert_eq!(repeated.wait().await, UserAnswer::Refused);
    }

    #[test]
    fn a_dropped_waiter_revokes_the_ticket_and_ambiguous_previews_are_refused() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let slot = Reviews::new(root);
        let request = request(root);
        let pending = slot.offer("task", &request).unwrap();
        let stale = pending.preview.key.clone();
        drop(pending);
        assert!(!slot.answer(&stale, true));
        assert!(slot.offer("task", &request).is_some());
        for invalid in [
            ApprovalRequest {
                paths: vec![root.join("a")],
                ..request.clone()
            },
            ApprovalRequest {
                paths: vec![root.join("a"), root.join("b\nc")],
                ..request.clone()
            },
            ApprovalRequest {
                paths: vec![root.join("a"), root.join("b\u{202e}c")],
                ..request.clone()
            },
            ApprovalRequest {
                paths: vec![root.join("a"), root.parent().unwrap().join("sibling")],
                ..request.clone()
            },
            ApprovalRequest {
                tool: "edit_file".into(),
                ..request.clone()
            },
            ApprovalRequest {
                network_destination: Some("example.invalid".into()),
                ..request.clone()
            },
        ] {
            assert!(slot.offer("task", &invalid).is_none());
        }
    }
}
