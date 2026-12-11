use super::*;
use serde_json::json;
use std::fs;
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
