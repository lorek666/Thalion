use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use cap_std::fs::{File, Metadata};
use thalion_core::agent::{ApprovalRequest, Dispatch, ToolDispatcher, ToolEventSink};
use thalion_core::event::{
    CheckpointCreated, EffectIntended, Event, PermissionDecided, ToolFinished, ToolStarted,
};
use thalion_core::permission::{DecisionKind, PermissionService};
use thalion_core::provider::{ToolCall, ToolSpec};
use thalion_core::tool::{
    AccessKind, CheckpointError, CheckpointOp, CheckpointStore, Effect, EffectState, Intent,
    ToolCtx, UndoReport,
};

use super::{InvocationStatus, ToolRegistry};

#[async_trait]
impl ToolDispatcher for ToolRegistry {
    fn parallel_read(&self, call: &ToolCall) -> bool {
        self.parallel_read(call)
    }

    fn specs(&self, session_id: &str) -> Vec<ToolSpec> {
        self.schemas(session_id)
            .into_iter()
            .map(|definition| ToolSpec {
                description: String::new(),
                name: definition.name,
                schema: definition.schema,
            })
            .collect()
    }

    async fn dispatch(
        &self,
        call: ToolCall,
        ctx: &ToolCtx,
        permissions: &dyn PermissionService,
        events: &ToolEventSink,
    ) -> Dispatch {
        let call_id = call.id.clone();
        let tool = call.name.clone();
        let mut started = None;
        let journal = std::sync::Arc::new(ObservedJournal {
            inner: ctx.checkpoints.clone(),
            events: events.clone(),
            call_id: call_id.clone(),
            effect: Mutex::default(),
        });
        let tool_ctx = ToolCtx {
            checkpoints: journal.clone(),
            ..ctx.clone()
        };
        let journaled_file = self
            .tools
            .get(&tool)
            .is_some_and(|entry| entry.execution == super::Execution::BlockingFile);
        let mut allowed = |digest: &str, kind: AccessKind| {
            events.emit(|meta| {
                Event::PermissionDecided(PermissionDecided {
                    tool_call_id: call_id.clone(),
                    decision: DecisionKind::Allow,
                    risk: None,
                    reason: None,
                    approval_digest: Some(digest.to_owned()),
                    meta,
                })
            });
            events.emit(|meta| {
                Event::ToolStarted(ToolStarted {
                    tool_call_id: call_id.clone(),
                    meta,
                })
            });
            if kind != AccessKind::Read {
                journal.record_effect(&Effect {
                    tool_call_id: call_id.clone(),
                    // File tools persist intent before publishing a change. Other tools
                    // may have run even when they return no journal evidence.
                    state: if ctx.cancel.is_cancelled() || journaled_file {
                        EffectState::NoneApplied
                    } else {
                        EffectState::Unknown
                    },
                    targets: Vec::new(),
                });
            }
            started = Some(tokio::time::Instant::now());
        };
        let (status, kind, bytes, paths) = self
            .invoke_inner(call, &tool_ctx, permissions, &mut allowed)
            .await;
        match status {
            InvocationStatus::Completed(result) => {
                if let Some(started) = started {
                    let effect = journal
                        .effect
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take();
                    events.emit(|meta| {
                        Event::ToolFinished(ToolFinished {
                            tool_call_id: call_id.clone(),
                            is_error: result.is_error,
                            error_code: result.error_code,
                            effect: effect.as_ref().map(|effect| effect.state),
                            targets: effect.as_ref().map(|effect| effect.targets.clone()),
                            result_kind: kind,
                            bytes,
                            duration_ms: started
                                .elapsed()
                                .as_millis()
                                .try_into()
                                .unwrap_or(u64::MAX),
                            meta,
                        })
                    });
                }
                Dispatch::Complete(result)
            }
            InvocationStatus::Denied(reason) => {
                events.emit(|meta| {
                    Event::PermissionDecided(PermissionDecided {
                        tool_call_id: call_id.clone(),
                        decision: DecisionKind::Deny,
                        risk: None,
                        reason: Some(reason),
                        approval_digest: None,
                        meta,
                    })
                });
                Dispatch::Denied(reason)
            }
            InvocationStatus::NeedsApproval {
                summary_key,
                risk,
                approval_digest,
                argv,
                network_destination,
            } => Dispatch::Approval(ApprovalRequest {
                tool_call_id: call_id,
                tool,
                summary_key,
                risk,
                approval_digest,
                argv,
                paths,
                network_destination,
            }),
        }
    }
}

struct ObservedJournal {
    inner: std::sync::Arc<dyn CheckpointStore>,
    events: ToolEventSink,
    call_id: String,
    effect: Mutex<Option<Effect>>,
}

impl ObservedJournal {
    fn record_effect(&self, effect: &Effect) {
        *self.effect.lock().unwrap_or_else(PoisonError::into_inner) = Some(effect.clone());
    }
}

impl CheckpointStore for ObservedJournal {
    fn checkpoint(
        &self,
        task: &str,
        path: &Path,
        op: CheckpointOp,
    ) -> Result<String, CheckpointError> {
        let id = self.inner.checkpoint(task, path, op)?;
        self.events.emit(|meta| {
            Event::CheckpointCreated(CheckpointCreated {
                tool_call_id: self.call_id.clone(),
                checkpoint_id: id.clone(),
                op,
                meta,
            })
        });
        Ok(id)
    }

    fn log_intent(&self, task: &str, intent: &Intent) -> Result<(), CheckpointError> {
        self.inner.log_intent(task, intent)?;
        self.record_effect(&Effect {
            tool_call_id: intent.tool_call_id.clone(),
            state: EffectState::Unknown,
            targets: intent.targets.clone(),
        });
        self.events.emit(|meta| {
            Event::EffectIntended(EffectIntended {
                tool_call_id: intent.tool_call_id.clone(),
                approval_digest: intent.approval_digest.clone(),
                targets: intent.targets.clone(),
                meta,
            })
        });
        Ok(())
    }

    fn log_write_stage(
        &self,
        task: &str,
        call: &str,
        path: &Path,
        file: &File,
    ) -> Result<(), CheckpointError> {
        self.inner.log_write_stage(task, call, path, file)
    }

    fn log_effect(&self, task: &str, effect: &Effect) -> Result<(), CheckpointError> {
        self.inner.log_effect(task, effect)?;
        self.record_effect(effect);
        Ok(())
    }

    fn log_move_effect(
        &self,
        task: &str,
        effect: &Effect,
        directories: &BTreeMap<PathBuf, Option<Metadata>>,
    ) -> Result<(), CheckpointError> {
        self.inner.log_move_effect(task, effect, directories)?;
        self.record_effect(effect);
        Ok(())
    }

    fn undo_task(&self, task: &str) -> Result<UndoReport, CheckpointError> {
        self.inner.undo_task(task)
    }

    fn undo_file(&self, task: &str, path: &Path) -> Result<UndoReport, CheckpointError> {
        self.inner.undo_file(task, path)
    }
}
