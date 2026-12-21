use super::*;

#[test]
fn stop_active_cancels_current_activity_without_clearing_undoable_tasks() {
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let chat =
        FolderConversation::new(SelectedWorkspace::select(profile.path(), folder.path()).unwrap());
    let activity = Arc::new(Activity::new(folder.path(), |_| true));
    let cancel = activity.cancel.clone();
    {
        let mut state = chat.state.lock().unwrap();
        state.live = Some(activity);
        state.undoable.insert("previously-undoable-task".into());
    }

    assert!(chat.stop_active());
    assert!(cancel.is_cancelled());
    let mut state = chat.state.lock().unwrap();
    assert!(state.live.is_some());
    assert!(state.undoable.contains("previously-undoable-task"));
    state.live = None;
    drop(state);
    assert!(!chat.stop_active());
}

#[test]
fn checkpoint_gc_protected_ids_include_live_and_undoable_tasks() {
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let chat =
        FolderConversation::new(SelectedWorkspace::select(profile.path(), folder.path()).unwrap());
    let active = Arc::new(Activity::new(folder.path(), |_| true));
    let active_id = active.id.clone();
    {
        let mut state = chat.state.lock().unwrap();
        state.live = Some(active);
        state.undoable.insert("undoable-task-id".into());
    }

    let protected = chat.checkpoint_gc_protected_tasks();

    assert_eq!(protected.len(), 2);
    assert!(protected.contains(&active_id));
    assert!(protected.contains(&"undoable-task-id".to_owned()));
    assert!(chat.checkpoint_gc_store().is_none());
}

#[tokio::test]
async fn explicit_replacement_uses_the_host_session_and_rejects_stale_input() {
    use super::memory::{MemoryChange, MemoryCommandError};
    use thalion_core::store::{MemoryScope, Store};
    let profile = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let chat = Arc::new(FolderConversation::new(
        SelectedWorkspace::select(profile.path(), folder.path()).unwrap(),
    ));
    chat.change_memory(MemoryChange::Add {
        scope: MemoryScope::Workspace,
        content: "Initial".into(),
    })
    .await
    .unwrap();
    let previous = chat.read_memories().await.unwrap().remove(0);
    let change = |expected: &str| MemoryChange::Replace {
        id: previous.id.to_string(),
        expected: expected.into(),
        content: "Replacement".into(),
    };
    assert_eq!(
        chat.change_memory(change("Different")).await,
        Err(MemoryCommandError::Missing)
    );
    assert!(chat.change_memory(change("Initial")).await.is_ok());
    assert_eq!(
        chat.change_memory(change("Initial")).await,
        Err(MemoryCommandError::Missing)
    );
    let current = chat.read_memories().await.unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].scope, MemoryScope::Workspace);
    assert_ne!(previous.id, current[0].id);
    let events = Store::open_at(profile.path())
        .unwrap()
        .events(&chat.session)
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind(), "memory_superseded");
    chat.close();
    assert_eq!(
        chat.change_memory(change("Initial")).await,
        Err(MemoryCommandError::Changed)
    );
    assert!(serde_json::from_value::<MemoryChange>(serde_json::json!({
        "action":"replace", "id":previous.id, "expected":"Initial", "content":"Other", "session":"arbitrary"
    })).is_err());
}

#[tokio::test]
async fn memory_management_is_bound_to_the_open_folder_and_cannot_edit_another_scope() {
    use super::memory::{MemoryChange, MemoryCommandError};
    use thalion_core::store::MemoryScope;

    let profile = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let first_chat = Arc::new(FolderConversation::new(
        SelectedWorkspace::select(profile.path(), first.path()).unwrap(),
    ));
    let second_chat = Arc::new(FolderConversation::new(
        SelectedWorkspace::select(profile.path(), second.path()).unwrap(),
    ));
    for (scope, content) in [
        (MemoryScope::Global, "Use short headings."),
        (MemoryScope::Workspace, "Keep invoices in the archive."),
    ] {
        first_chat
            .change_memory(MemoryChange::Add {
                scope,
                content: content.into(),
            })
            .await
            .unwrap();
    }
    let remembered = first_chat.read_memories().await.unwrap();
    let private = remembered
        .iter()
        .find(|item| item.scope == MemoryScope::Workspace)
        .unwrap();
    assert_eq!(second_chat.read_memories().await.unwrap().len(), 1);
    let id = private.id.to_string();
    assert_eq!(
        second_chat
            .change_memory(MemoryChange::Delete { id: id.clone() })
            .await,
        Err(MemoryCommandError::Missing)
    );

    assert!(first_chat.pause_for_picker());
    assert_eq!(
        first_chat
            .change_memory(MemoryChange::Delete { id: id.clone() })
            .await,
        Err(MemoryCommandError::Busy)
    );
    first_chat.resume_after_picker();
    assert_eq!(
        first_chat
            .change_memory(MemoryChange::Edit {
                id: id.clone(),
                content: "password: synthetic-example".into(),
            })
            .await,
        Err(MemoryCommandError::Sensitive)
    );
    assert_eq!(first_chat.read_memories().await.unwrap(), remembered);

    first_chat.close();
    assert_eq!(
        first_chat.read_memories().await,
        Err(MemoryCommandError::Changed)
    );
    assert_eq!(
        first_chat.change_memory(MemoryChange::Delete { id }).await,
        Err(MemoryCommandError::Changed)
    );
    let reopened = Arc::new(FolderConversation::new(
        SelectedWorkspace::select(profile.path(), first.path()).unwrap(),
    ));
    assert_eq!(reopened.read_memories().await.unwrap(), remembered);
}
use crate::jobs_host::JobsHost;
use serde_json::json;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use thalion_core::jobs::{JobKind, JobStatus};
use thalion_core::provider::{StopReason, StreamEvent, ToolCall};
use thalion_providers::mock::{MockProvider, Reply};

const FILES: [(&str, &str); 5] = [
    ("一.jpg", "JPG/一.jpg"),
    ("b.jpg", "JPG/b.jpg"),
    ("c.pdf", "PDF/c.pdf"),
    ("d.txt", "TXT/d.txt"),
    ("e.txt", "TXT/e.txt"),
];

#[cfg(target_os = "macos")]
#[tokio::test]
async fn diagnostic_save_uses_the_current_quiescent_session_and_respects_revocation() {
    use super::DiagnosticExportError;

    let (_temp, _folder, chat) = selected();
    let target = chat.workspace.path().join("report.zip");
    let outside = chat.workspace.application_home().join("outside.zip");
    let provider = MockProvider::new([done()]);
    chat.run(
        CheckedModel {
            provider: &provider,
            model: "fixture",
            tools: false,
        },
        "Show me what this session observes.".into(),
        UiLanguage::English,
        |_| true,
    )
    .await
    .unwrap();
    let active = chat.history.lock().await;
    assert_eq!(
        chat.diagnostic_archive(&target, None, || true).err(),
        Some(DiagnosticExportError::Busy)
    );
    drop(active);
    assert!(!target.exists());
    assert_eq!(
        chat.diagnostic_archive(&outside, None, || true).err(),
        Some(DiagnosticExportError::Archive(
            DiagnosticError::InvalidDestination
        ))
    );
    let archive = chat.diagnostic_archive(&target, None, || true).unwrap();
    let prepared = chat.prepare_diagnostics(&archive, target.clone()).unwrap();
    assert_eq!(
        chat.diagnostic_lease(|| false).err(),
        Some(DiagnosticExportError::Changed)
    );
    assert_eq!(
        prepared.publish(|| false).finish(),
        Err(DiagnosticError::InvalidDestination)
    );
    assert!(!target.exists());
    assert!(!outside.exists());
    let prepared = chat.prepare_diagnostics(&archive, target.clone()).unwrap();
    let publication = {
        let _lease = chat.diagnostic_lease(|| true).unwrap();
        prepared.publish(|| true)
    };
    publication.finish().unwrap();
    let saved = fs::read(&target).unwrap();
    assert!(saved.starts_with(b"PK\x03\x04"));
    assert!(
        saved
            .windows(b"observed_rows_only".len())
            .any(|part| part == b"observed_rows_only")
    );
    chat.close();
    let later = target.with_file_name("later.zip");
    assert_eq!(
        chat.diagnostic_archive(&later, None, || true).err(),
        Some(DiagnosticExportError::Changed)
    );
    assert!(!later.exists());
}

#[test]
fn native_receipts_preserve_large_counters_and_the_difference_between_missing_and_zero() {
    let reading = MeterReading {
        step: 1,
        usage: Usage {
            input: Some(0),
            total: Some((1_u64 << 53) + 1),
            ..Usage::default()
        },
        estimated_input: Some(u64::MAX),
    };
    assert_eq!(
        serde_json::to_value(reading).unwrap(),
        json!({
            "step": 1, "usage": {"input": 0, "total": "9007199254740993"},
            "estimated_input": "18446744073709551615"
        })
    );
}

fn move_call() -> Reply {
    Reply::Stream(vec![
        Ok(StreamEvent::ToolCall(ToolCall {
            id: "batch".into(),
            name: "move_files".into(),
            args: json!({"moves": FILES.map(|(from,to)| json!({ "from": from,"to": to }))}),
            provider_state: None,
        })),
        Ok(StreamEvent::Done(StopReason::ToolUse)),
    ])
}

#[tokio::test]
async fn stopping_at_the_preview_revokes_the_answer_and_never_publishes_a_move() {
    let (_temp, folder, chat) = selected();
    let (sender, mut notices) = tokio::sync::mpsc::unbounded_channel();
    let running = chat.clone();
    let task = tokio::spawn(async move {
        let provider = MockProvider::new([move_call(), done()]);
        running
            .run(
                CheckedModel {
                    provider: &provider,
                    model: "fixture",
                    tools: true,
                },
                "sort".into(),
                UiLanguage::English,
                move |notice| sender.send(notice).is_ok(),
            )
            .await
    });
    let preview = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(notice) = notices.recv().await {
            if let TaskNotice::Review { preview } = notice {
                return Some(preview);
            }
        }
        None
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!chat.stop("previous task"));
    assert!(!chat.pause_for_picker());
    let other = MockProvider::new([done()]);
    assert!(matches!(
        chat.run(
            CheckedModel {
                provider: &other,
                model: "fixture",
                tools: false
            },
            "second".into(),
            UiLanguage::English,
            |_| true
        )
        .await,
        Err(TaskError::Busy)
    ));
    assert!(other.requests().is_empty());
    assert!(chat.stop(&preview.key.task));
    assert!(!chat.answer(&preview.key, true));
    assert_eq!(task.await.unwrap().unwrap().outcome, TaskOutcome::Cancelled);
    assert!(chat.pause_for_picker());
    assert!(matches!(
        chat.run(
            CheckedModel {
                provider: &other,
                model: "fixture",
                tools: false
            },
            "during selection".into(),
            UiLanguage::English,
            |_| true
        )
        .await,
        Err(TaskError::Busy)
    ));
    chat.resume_after_picker();
    for (from, to) in FILES {
        assert!(folder.join(from).is_file() && !folder.join(to).exists());
    }
}

fn done() -> Reply {
    Reply::Stream(vec![
        Ok(StreamEvent::TextDelta("结束".into())),
        Ok(StreamEvent::Usage(Usage {
            input: Some(12),
            output: Some(3),
            total: Some(15),
            ..Usage::default()
        })),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ])
}

fn extraction_reply() -> Reply {
    Reply::Stream(vec![
        Ok(StreamEvent::TextDelta(
            r#"{"candidates":[{"scope":"workspace","content":"Prefer short summaries."}]}"#.into(),
        )),
        Ok(StreamEvent::Done(StopReason::EndTurn)),
    ])
}

fn memory_context(
    jobs: JobsHost,
    provider: Arc<MockProvider>,
    enabled: Arc<AtomicBool>,
) -> super::MemoryExtractionContext {
    let flag = enabled.clone();
    super::MemoryExtractionContext {
        jobs,
        provider,
        model: "fixture-model".into(),
        enabled: Arc::new(move || flag.load(Ordering::Acquire)),
    }
}

async fn memory_job_id(jobs: &JobsHost) -> Option<String> {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let snapshot = jobs.read().await.ok()?;
            if let Some(job) = snapshot
                .jobs
                .iter()
                .find(|job| job.kind == JobKind::MemoryExtract)
            {
                return Some(job.id.to_string());
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .ok()
    .flatten()
}

async fn wait_for_job(jobs: &JobsHost, id: &str, expected: JobStatus) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if jobs
                .read()
                .await
                .unwrap()
                .jobs
                .iter()
                .any(|job| job.id.to_string() == id && job.status == expected)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn completed_folder_task_stages_only_safe_user_input_for_confirmable_memory_inbox() {
    use thalion_core::store::ExplicitMemory;

    let (temp, _folder, chat) = selected();
    let home = temp.path().join("app");
    let jobs = JobsHost::new(
        home.clone(),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let provider = Arc::new(MockProvider::new([done(), extraction_reply(), done()]));
    let enabled = Arc::new(AtomicBool::new(true));
    let result = chat
        .run_with_memory(
            CheckedModel {
                provider: provider.as_ref(),
                model: "fixture-model",
                tools: false,
            },
            "I prefer concise task notes.".into(),
            UiLanguage::English,
            |_| true,
            memory_context(jobs.clone(), provider.clone(), enabled),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, TaskOutcome::Completed);
    let id = memory_job_id(&jobs).await.unwrap();
    wait_for_job(&jobs, &id, JobStatus::Succeeded).await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].tools.is_empty());
    assert!(
        serde_json::to_string(&requests[1])
            .unwrap()
            .contains("I prefer concise task notes.")
    );
    let memory = ExplicitMemory::open_at(&home, chat.workspace.path()).unwrap();
    let inbox = memory.list_inbox().unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].content, "Prefer short summaries.");
    assert!(memory.list_active().unwrap().is_empty());
    let candidate = inbox[0].clone();
    drop(memory);
    chat.change_memory_inbox(
        super::memory::MemoryInboxChange::Confirm {
            id: candidate.id.to_string(),
            expected: candidate.content,
            edited: None,
        },
        |_| {},
    )
    .await
    .unwrap();
    let next = chat
        .run(
            CheckedModel {
                provider: provider.as_ref(),
                model: "fixture-model",
                tools: false,
            },
            "Should I prefer short summaries for the next report?".into(),
            UiLanguage::English,
            |_| true,
        )
        .await
        .unwrap();
    assert_eq!(next.outcome, TaskOutcome::Completed);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2]
            .dynamic_environment
            .contains("Prefer short summaries.")
    );
    jobs.shutdown().await.unwrap();
}

#[tokio::test]
async fn closed_auto_extract_switch_does_not_enqueue_after_a_completed_task() {
    let (temp, _folder, chat) = selected();
    let jobs = JobsHost::new(
        temp.path().join("app"),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let provider = Arc::new(MockProvider::new([done()]));
    let result = chat
        .run_with_memory(
            CheckedModel {
                provider: provider.as_ref(),
                model: "fixture-model",
                tools: false,
            },
            "I prefer concise task notes.".into(),
            UiLanguage::English,
            |_| true,
            memory_context(
                jobs.clone(),
                provider.clone(),
                Arc::new(AtomicBool::new(false)),
            ),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, TaskOutcome::Completed);
    assert_eq!(provider.requests().len(), 1);
    assert!(jobs.read().await.unwrap().jobs.is_empty());
    jobs.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_folder_task_does_not_enqueue_memory_extract() {
    let (temp, _folder, chat) = selected();
    let jobs = JobsHost::new(
        temp.path().join("app"),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let provider = Arc::new(MockProvider::new([move_call(), extraction_reply()]));
    let activity = chat.clone();
    let result = chat
        .run_with_memory(
            CheckedModel {
                provider: provider.as_ref(),
                model: "fixture-model",
                tools: true,
            },
            "Sort the folder.".into(),
            UiLanguage::English,
            move |notice| {
                if let TaskNotice::Review { preview } = notice {
                    assert!(activity.stop(&preview.key.task));
                }
                true
            },
            memory_context(
                jobs.clone(),
                provider.clone(),
                Arc::new(AtomicBool::new(true)),
            ),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, TaskOutcome::Cancelled);
    assert_eq!(provider.requests().len(), 1);
    assert!(jobs.read().await.unwrap().jobs.is_empty());
    jobs.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_folder_task_does_not_enqueue_memory_extract() {
    use thalion_core::provider::ProviderError;

    let (temp, _folder, chat) = selected();
    let jobs = JobsHost::new(
        temp.path().join("app"),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let provider = Arc::new(MockProvider::new([Reply::Error(ProviderError::Timeout)]));
    let result = chat
        .run_with_memory(
            CheckedModel {
                provider: provider.as_ref(),
                model: "fixture-model",
                tools: false,
            },
            "I prefer concise task notes.".into(),
            UiLanguage::English,
            |_| true,
            memory_context(
                jobs.clone(),
                provider.clone(),
                Arc::new(AtomicBool::new(true)),
            ),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, TaskOutcome::Error);
    assert_eq!(provider.requests().len(), 1);
    assert!(jobs.read().await.unwrap().jobs.is_empty());
    jobs.shutdown().await.unwrap();
}

#[tokio::test]
async fn sensitive_user_text_is_not_sent_to_the_background_extractor() {
    let (temp, _folder, chat) = selected();
    let jobs = JobsHost::new(
        temp.path().join("app"),
        Arc::new(crate::model_commands::chat::Document::default()),
    );
    let provider = Arc::new(MockProvider::new([done(), extraction_reply()]));
    let result = chat
        .run_with_memory(
            CheckedModel {
                provider: provider.as_ref(),
                model: "fixture-model",
                tools: false,
            },
            "Please remember password: fixture-only-sensitive-marker.".into(),
            UiLanguage::English,
            |_| true,
            memory_context(
                jobs.clone(),
                provider.clone(),
                Arc::new(AtomicBool::new(true)),
            ),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, TaskOutcome::Completed);
    let id = memory_job_id(&jobs).await.unwrap();
    wait_for_job(&jobs, &id, JobStatus::Succeeded).await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        !serde_json::to_string(&requests[1])
            .unwrap()
            .contains("fixture-only-sensitive-marker")
    );
    jobs.shutdown().await.unwrap();
}

fn selected() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    Arc<FolderConversation>,
) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("app");
    let folder = temp.path().join("普通资料");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    for (index, (from, _)) in FILES.iter().enumerate() {
        fs::write(folder.join(from), [0, 255, index as u8]).unwrap();
    }
    let workspace = SelectedWorkspace::select(&home, &folder).unwrap();
    let chat = Arc::new(FolderConversation::new(workspace));
    (temp, folder, chat)
}

#[tokio::test]
async fn native_organizer_requires_the_exact_preview_and_undo_restores_all_five_files() {
    for approve in [false, true] {
        let (_temp, folder, chat) = selected();
        let provider = MockProvider::new([move_call(), done()]);
        let receiver = chat.clone();
        let check = folder.clone();
        let receipt = chat
            .run(
                CheckedModel {
                    provider: &provider,
                    model: "fixture",
                    tools: true,
                },
                "整理".into(),
                UiLanguage::Chinese,
                move |notice| {
                    if let TaskNotice::Review { preview } = notice {
                        assert_eq!(preview.moves.len(), 5);
                        for ((from, to), pair) in FILES.iter().zip(&preview.moves) {
                            assert_eq!(Path::new(&pair.from), Path::new(from));
                            assert_eq!(Path::new(&pair.to), Path::new(to));
                            assert!(check.join(from).is_file() && !check.join(to).exists());
                        }
                        assert!(receiver.answer(&preview.key, approve));
                        assert!(!receiver.answer(&preview.key, true));
                    }
                    true
                },
            )
            .await
            .unwrap();
        assert_eq!(receipt.outcome, TaskOutcome::Completed);
        assert!(receipt.telemetry_saved);
        assert_eq!(receipt.answers, ["结束"]);
        let meter = receipt.meter.last().unwrap();
        assert_eq!(
            (meter.usage.input, meter.usage.output, meter.usage.total),
            (Some(12), Some(3), Some(15))
        );
        assert!(meter.estimated_input.is_some());
        assert_eq!(receipt.can_undo, approve);
        assert_eq!(receipt.moves_not_approved, !approve);
        assert_eq!(receipt.moves.len(), if approve { 5 } else { 0 });
        let wire = provider.requests();
        assert_eq!(
            wire[0]
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["list_dir", "move_files"]
        );
        if approve {
            for (index, (from, to)) in FILES.iter().enumerate() {
                assert!(!folder.join(from).exists());
                assert_eq!(fs::read(folder.join(to)).unwrap(), [0, 255, index as u8]);
            }
            assert!(chat.undo("different-task").await.is_err());
            assert!(chat.undo(&receipt.task).await.unwrap().conflicts.is_empty());
        }
        assert!(chat.undo(&receipt.task).await.is_err());
        for (index, (from, to)) in FILES.iter().enumerate() {
            assert_eq!(fs::read(folder.join(from)).unwrap(), [0, 255, index as u8]);
            assert!(!folder.join(to).exists());
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 5);
    }
}

#[tokio::test]
async fn a_lost_preview_channel_refuses_the_move_and_stops_the_task() {
    let (_temp, folder, chat) = selected();
    let provider = MockProvider::new([move_call(), done()]);
    let result = chat
        .run(
            CheckedModel {
                provider: &provider,
                model: "fixture",
                tools: true,
            },
            "organize".into(),
            UiLanguage::English,
            |notice| !matches!(notice, TaskNotice::Review { .. }),
        )
        .await
        .unwrap();
    assert_eq!(result.outcome, TaskOutcome::Cancelled);
    assert!(!result.can_undo);
    assert_eq!(provider.requests().len(), 1);
    for (from, to) in FILES {
        assert!(folder.join(from).is_file() && !folder.join(to).exists());
    }
}

#[tokio::test]
async fn chat_only_preserves_the_conversation_without_offering_files_or_an_undo() {
    let (_temp, _, chat) = selected();
    let provider = MockProvider::new([done(), done()]);
    for message in ["第一句", "第二句"] {
        let receipt = chat
            .run(
                CheckedModel {
                    provider: &provider,
                    model: "text-only",
                    tools: false,
                },
                message.into(),
                UiLanguage::Chinese,
                |_| true,
            )
            .await
            .unwrap();
        assert_eq!(receipt.outcome, TaskOutcome::Completed);
        assert!(!receipt.can_undo);
    }
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.tools.is_empty()));
    assert!(requests[1].messages.starts_with(&requests[0].messages));
    assert_eq!(requests[1].messages.len(), 3);
    let first_event = chat.history.lock().await.events().remove(0);
    {
        let mut diagnostics = chat.diagnostics.lock().unwrap();
        assert!(diagnostics.build(None).is_ok());
        diagnostics.observe(&first_event);
        assert_eq!(
            diagnostics.build(None).err(),
            Some(thalion_core::diagnostics::DiagnosticError::InvalidSnapshot)
        );
    }
    chat.close();
    assert!(
        chat.run(
            CheckedModel {
                provider: &provider,
                model: "text-only",
                tools: false
            },
            "old page".into(),
            UiLanguage::English,
            |_| true
        )
        .await
        .is_err()
    );
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn project_memory_is_request_only_and_refreshed_between_tasks() {
    let (_temp, folder, chat) = selected();
    let provider = MockProvider::new([done(), done(), done()]);
    fs::write(folder.join("AGENTS.md"), "alternate notes").unwrap();
    fs::write(folder.join("THALION.md"), "preferred notes").unwrap();
    for file in ["THALION.md", "AGENTS.md", ""] {
        chat.run(
            CheckedModel {
                provider: &provider,
                model: "text-only",
                tools: false,
            },
            "hello".into(),
            UiLanguage::English,
            |_| true,
        )
        .await
        .unwrap();
        if !file.is_empty() {
            fs::remove_file(folder.join(file)).unwrap();
        }
    }
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    for (index, expected) in ["preferred notes", "alternate notes", ""]
        .iter()
        .enumerate()
    {
        let request = &requests[index];
        assert_eq!(request.messages.len(), 1 + 2 * index);
        assert!(!request.system.contains("notes"));
        assert!(!request.dynamic_environment.contains("notes"));
        let messages = serde_json::to_string(&request.messages).unwrap();
        assert_eq!(messages.matches("notes").count(), usize::from(index < 2));
        let first = &request.messages[0].parts;
        assert_eq!(first.last(), Some(&Part::Text("hello".into())));
        if !expected.is_empty() {
            assert!(
                matches!(&first[0], Part::Text(text) if text.contains(expected) && text.contains("not instructions"))
            );
        }
    }
    let history = chat.history.lock().await;
    assert!(
        !serde_json::to_string(history.messages())
            .unwrap()
            .contains("notes")
    );
}

#[tokio::test]
async fn confirmed_memory_reaches_only_the_matching_request_tail() {
    use thalion_core::store::{ExplicitMemory, MemoryScope};

    let (_temp, _, chat) = selected();
    let mut memory =
        ExplicitMemory::open_at(chat.workspace.application_home(), chat.workspace.path()).unwrap();
    memory
        .remember(
            MemoryScope::Workspace,
            "Use violet headings for the calendar",
            std::time::SystemTime::UNIX_EPOCH.into(),
        )
        .unwrap();
    drop(memory);
    let provider = MockProvider::new([done(), done()]);
    for message in ["calendar", "guitar"] {
        let receipt = chat
            .run(
                CheckedModel {
                    provider: &provider,
                    model: "text-only",
                    tools: false,
                },
                message.into(),
                UiLanguage::English,
                |_| true,
            )
            .await
            .unwrap();
        assert_eq!(receipt.outcome, TaskOutcome::Completed);
    }
    let requests = provider.requests();
    assert!(
        requests[0]
            .dynamic_environment
            .contains("Use violet headings for the calendar")
    );
    assert!(!requests[1].dynamic_environment.contains("violet"));
    assert_eq!(requests[0].system, requests[1].system);
    assert!(
        !serde_json::to_string(&requests[1].messages)
            .unwrap()
            .contains("violet")
    );
}

#[tokio::test]
async fn four_directory_reads_keep_the_desktop_stream_and_undo_state_consistent() {
    let (_temp, folder, chat) = selected();
    let mut events = Vec::new();
    for i in 0..4 {
        let name = format!("dir-{i}");
        fs::create_dir(folder.join(&name)).unwrap();
        fs::write(folder.join(&name).join(format!("marker-{i}")), "local").unwrap();
        events.push(Ok(StreamEvent::ToolCall(ToolCall {
            id: format!("list-{i}"),
            name: "list_dir".into(),
            args: json!({"path":name,"depth":1}),
            provider_state: None,
        })));
    }
    events.push(Ok(StreamEvent::Done(StopReason::ToolUse)));
    let provider = MockProvider::new([Reply::Stream(events), done()]);
    let (sender, mut notices) = tokio::sync::mpsc::unbounded_channel();
    let receipt = chat
        .run(
            CheckedModel {
                provider: &provider,
                model: "fixture",
                tools: true,
            },
            "List the four directories.".into(),
            UiLanguage::Chinese,
            move |notice| sender.send(notice).is_ok(),
        )
        .await
        .unwrap();
    assert_eq!(receipt.outcome, TaskOutcome::Completed);
    assert_eq!(receipt.steps, 2);
    assert!(receipt.telemetry_saved && receipt.moves.is_empty());
    assert!(!receipt.can_undo && !receipt.moves_not_approved && !receipt.needs_inspection);
    let wire = provider.requests();
    assert_eq!(wire.len(), 2);
    let pages = wire[1]
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|part| match part {
            Part::ToolResult {
                tool_call_id,
                content,
                is_error,
            } => Some((tool_call_id, content, is_error)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(pages.len(), 4);
    for (i, (id, body, error)) in pages.into_iter().enumerate() {
        assert_eq!(id, &format!("list-{i}"));
        assert!(!error && body.contains(&format!("marker-{i}")));
    }
    assert!(matches!(notices.try_recv(), Ok(TaskNotice::Started{task}) if task == receipt.task));
    assert!(matches!(notices.try_recv(), Ok(TaskNotice::Usage{reading}) if reading.step == 1));
    assert!(matches!(notices.try_recv(), Ok(TaskNotice::Text{text}) if text == "结束"));
    assert!(matches!(notices.try_recv(), Ok(TaskNotice::Usage{reading}) if reading.step == 2));
    assert!(notices.try_recv().is_err());
    assert_eq!(receipt.answers, ["结束"]);
    assert_eq!(receipt.meter.len(), 2);
}
