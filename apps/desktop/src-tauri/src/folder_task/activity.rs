use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use thalion_core::agent::{ApprovalRequest, Approver};
use thalion_core::event::Event;
use thalion_core::permission::UserAnswer;
use thalion_core::tool::{CancelToken, EffectState, new_tool_id};

use super::review::{MovePair, ReviewKey, Reviews};
use super::{MeterReading, TaskNotice};

pub(super) struct Activity {
    pub(super) id: String,
    pub(super) cancel: CancelToken,
    root: PathBuf,
    reviews: Reviews,
    deliver: Box<dyn Fn(TaskNotice) -> bool + Send + Sync>,
    effects: Mutex<Effects>,
}

#[derive(Default)]
pub(super) struct Effects {
    pub(super) meter: Vec<MeterReading>,
    pending: HashMap<String, Vec<MovePair>>,
    pub(super) moves: Vec<MovePair>,
    pub(super) can_undo: bool,
    pub(super) not_approved: bool,
    pub(super) needs_inspection: bool,
}

impl Activity {
    pub(super) fn new(
        root: &Path,
        deliver: impl Fn(TaskNotice) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            id: new_tool_id(),
            cancel: CancelToken::new(),
            root: root.into(),
            reviews: Reviews::new(root),
            deliver: Box::new(deliver),
            effects: Mutex::default(),
        }
    }

    pub(super) fn send(&self, notice: TaskNotice) -> bool {
        if self.cancel.is_cancelled() {
            return false;
        }
        let sent = (self.deliver)(notice);
        if !sent {
            self.cancel.cancel();
        }
        sent
    }

    pub(super) fn answer(&self, key: &ReviewKey, approve: bool) -> bool {
        !self.cancel.is_cancelled() && self.reviews.answer(key, approve)
    }

    pub(super) fn take_effects(&self) -> Effects {
        std::mem::take(&mut *self.effects.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn observe(&self, event: &Event) {
        match event {
            Event::AssistantDelta(delta) => {
                self.send(TaskNotice::Text {
                    text: delta.text.clone(),
                });
            }
            Event::UsageRecorded(record) => {
                let reading = MeterReading {
                    step: record.step,
                    usage: record.usage.clone(),
                    estimated_input: record.estimated_input,
                };
                self.effects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .meter
                    .push(reading.clone());
                self.send(TaskNotice::Usage { reading });
            }
            Event::ToolFinished(result) => {
                let mut effects = self.effects.lock().unwrap_or_else(PoisonError::into_inner);
                let approved = effects
                    .pending
                    .remove(&result.tool_call_id)
                    .unwrap_or_default();
                effects.needs_inspection |= matches!(
                    result.effect,
                    Some(EffectState::Partial | EffectState::Unknown)
                );
                let Some(targets) = result.targets.as_ref().filter(|targets| {
                    !targets.is_empty()
                        && matches!(
                            result.effect,
                            Some(EffectState::Applied | EffectState::Partial)
                        )
                }) else {
                    return;
                };
                effects.can_undo = true;
                for pair in approved {
                    let from = self.root.join(&pair.from);
                    let to = self.root.join(&pair.to);
                    let left = targets
                        .iter()
                        .find(|item| item.path == from && item.after_sha256.is_none())
                        .and_then(|item| item.before_sha256.as_ref());
                    let right = targets
                        .iter()
                        .find(|item| item.path == to && item.before_sha256.is_none())
                        .and_then(|item| item.after_sha256.as_ref());
                    if left.is_some() && left == right {
                        effects.moves.push(pair);
                    }
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl Approver for Activity {
    async fn approve(&self, request: &ApprovalRequest) -> UserAnswer {
        let Some(offered) = self.reviews.offer(&self.id, request) else {
            self.effects
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .not_approved = true;
            return UserAnswer::Refused;
        };
        let moves = offered.preview.moves.clone();
        if !self.send(TaskNotice::Review {
            preview: offered.preview.clone(),
        }) {
            return UserAnswer::Refused;
        }
        let answer = tokio::select! {
            biased;
            () = self.cancel.cancelled() => UserAnswer::Refused,
            answer = offered.wait() => answer,
        };
        let mut effects = self.effects.lock().unwrap_or_else(PoisonError::into_inner);
        if answer == UserAnswer::Approved {
            effects.pending.insert(request.tool_call_id.clone(), moves);
        } else {
            effects.not_approved = true;
        }
        answer
    }
}
