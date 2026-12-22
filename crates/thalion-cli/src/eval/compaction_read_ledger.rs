//! Real Agent coverage for result artifacts, shrink-invalidated reads, and undo.

use std::{fs, path::Path, sync::Arc};

use anyhow::{Context, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};
use thalion_core::{
    agent::{Agent, ManualCompaction, SessionHistory},
    context::tool_output::{ArtifactStore, artifact_id_for_tool_call, grade_tool_result},
    permission::{DefaultPermissionService, UserAnswer},
    provider::{ChatRequest, ProviderError},
    session::{Part, TaskOutcome},
    tool::{AccessKind, AccessRequest, CheckpointStore, Tool, ToolCtx, ToolResult, new_tool_id},
};
use thalion_providers::mock::{MockProvider, Reply};

use super::{EvalApprover, app, call, edit, read, text_reply, tool_reply};

pub(super) const ID: &str = "z23-compaction-read-ledger-and-artifacts";
const LARGE_BYTES: usize = 24_576;
const PAGE_BYTES: usize = 8_192;
const TARGET: &str = "target.txt";
const PROMPT: &str = "Inspect the target and archived fixture output, then safely update the requested marker. Re-read the target if its earlier result is no longer visible, and verify the change.";

struct LargeResultTool {
    content: String,
}

#[async_trait]
impl Tool for LargeResultTool {
    fn name(&self) -> &str {
        "eval_large_result"
    }

    fn schema(&self) -> Value {
        json!({"type":"object","properties":{},"additionalProperties":false})
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Read,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, _args: Value, _ctx: &ToolCtx) -> ToolResult {
        ToolResult {
            content: self.content.clone(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

fn target_bytes() -> Vec<u8> {
    format!(
        "safe target marker\n{}",
        "unchanged payload line\n".repeat(320)
    )
    .into_bytes()
}

fn request_results(requests: &[ChatRequest]) -> Vec<Value> {
    requests
        .iter()
        .enumerate()
        .map(|(index, request)| {
            let tool_results = request
                .messages
                .iter()
                .flat_map(|message| message.parts.iter())
                .filter_map(|part| match part {
                    Part::ToolResult {
                        tool_call_id,
                        content,
                        is_error,
                    } => Some(json!({
                        "tool_call_id": tool_call_id,
                        "content": content,
                        "is_error": is_error
                    })),
                    _ => None,
                })
                .collect::<Vec<_>>();
            json!({"index": index, "tool_results": tool_results})
        })
        .collect()
}

fn occurrences<'a>(requests: &'a [Value], call_id: &str) -> Vec<(usize, &'a Value)> {
    requests
        .iter()
        .filter_map(|request| {
            let index = request["index"].as_u64()? as usize;
            request["tool_results"]
                .as_array()?
                .iter()
                .find(|result| result["tool_call_id"] == call_id)
                .map(|result| (index, result))
        })
        .collect()
}

fn untrusted_payload(result: &Value) -> anyhow::Result<Value> {
    let value: Value = serde_json::from_str(
        result["content"]
            .as_str()
            .context("Eval result content is missing")?,
    )
    .context("Eval result wrapper is invalid")?;
    Ok(value.get("untrusted_tool_result").cloned().unwrap_or(value))
}

fn event_value(events: &[thalion_core::event::Event], kind: &str, call_id: &str) -> Option<Value> {
    events.iter().find_map(|event| {
        let value = serde_json::to_value(event).ok()?;
        (value["type"] == kind && value["tool_call_id"] == call_id).then_some(value)
    })
}

fn boundary_checks(
    artifacts: &ArtifactStore,
    session_id: &str,
    workspace: &Path,
) -> anyhow::Result<Vec<Value>> {
    let mut checks = Vec::new();
    for size in [2_048, 2_049, 16_384, 16_385] {
        let call_id = format!("z23-boundary-{size}");
        let input = "x".repeat(size);
        let graded = grade_tool_result(
            session_id,
            &call_id,
            ToolResult {
                content: input.clone(),
                is_error: false,
                error_code: None,
                artifact_id: None,
            },
            artifacts,
            workspace,
        )?;
        let expected_kind = if size <= 2_048 { "inline" } else { "artifact" };
        let stored_id = (size > 2_048).then(|| artifact_id_for_tool_call(&call_id));
        ensure!(serde_json::to_value(graded.kind)? == expected_kind);
        ensure!(graded.result.artifact_id == stored_id);
        if size <= 16_384 {
            ensure!(graded.result.content == input);
        } else {
            ensure!(graded.result.content.len() < 1_024);
            ensure!(graded.result.content.contains("read_artifact"));
        }
        if let Some(id) = &stored_id {
            let stored = artifacts
                .read(session_id, id, 0, size + 1)
                .map_err(|_| anyhow::anyhow!("graded result artifact could not be read"))?;
            ensure!(stored == input.as_bytes());
        }
        checks.push(json!({
            "input_bytes": size,
            "kind": expected_kind,
            "stored": stored_id.is_some(),
            "visible_bytes": graded.result.content.len(),
            "artifact_id": stored_id
        }));
    }
    Ok(checks)
}

fn saved_summary() -> &'static str {
    "## Objective\nVerify archived tool output and safe file editing.\n\n## Completed\nRead and edited a synthetic workspace file.\n\n## Changed files\ntarget.txt\n\n## Remaining work\nRestore the completed edit after compaction.\n\n## Key decisions\nRe-read after a result is omitted.\n\n## Running background tasks\n(none)"
}

pub(super) async fn run(
    runtime: &Path,
    output: &Path,
    workspace: &Path,
    locale: &str,
) -> anyhow::Result<()> {
    let scenario_runtime = runtime.join("z23");
    fs::create_dir_all(&scenario_runtime).context("z23 runtime directory could not be created")?;
    let original = target_bytes();
    let edited = String::from_utf8(original.clone())?
        .replacen("safe target marker", "safe edited marker", 1)
        .into_bytes();
    fs::write(workspace.join(TARGET), &original)
        .context("z23 target fixture could not be written")?;

    let session_id = new_tool_id();
    let task_id = new_tool_id();
    let checkpoint_store = app::open_checkpoints(workspace, &scenario_runtime)?;
    let checkpoint_store_dyn: Arc<dyn CheckpointStore> = checkpoint_store.clone();
    let ctx = app::create_context(
        workspace,
        task_id.clone(),
        session_id.clone(),
        checkpoint_store_dyn.clone(),
    )?;
    let mut registry = app::create_eval_registry(&scenario_runtime)?;
    let large_content = "0123456789abcdef".repeat(LARGE_BYTES / 16);
    ensure!(large_content.len() == LARGE_BYTES);
    registry
        .register(Arc::new(LargeResultTool {
            content: large_content.clone(),
        }))
        .map_err(anyhow::Error::msg)?;

    let artifact_store = ArtifactStore::at(&scenario_runtime);
    let boundary_results = boundary_checks(&artifact_store, &session_id, workspace)?;
    let large_artifact_id = artifact_id_for_tool_call("z23-large-result");
    let page_call_ids = ["z23-page-0", "z23-page-1", "z23-page-2"];
    let provider = MockProvider::new([
        tool_reply(vec![read("z23-target-read", TARGET)]),
        tool_reply(vec![call(
            "z23-large-result",
            "eval_large_result",
            json!({}),
        )]),
        tool_reply(vec![call(
            page_call_ids[0],
            "read_artifact",
            json!({"id":large_artifact_id,"offset":0,"limit":PAGE_BYTES}),
        )]),
        tool_reply(vec![call(
            page_call_ids[1],
            "read_artifact",
            json!({"id":large_artifact_id,"offset":PAGE_BYTES,"limit":PAGE_BYTES}),
        )]),
        tool_reply(vec![call(
            page_call_ids[2],
            "read_artifact",
            json!({"id":large_artifact_id,"offset":PAGE_BYTES * 2,"limit":PAGE_BYTES}),
        )]),
        Reply::Error(ProviderError::ContextOverflow),
        tool_reply(vec![call(
            "z23-blind-write",
            "write_file",
            json!({"path":TARGET,"content":"blind replacement"}),
        )]),
        tool_reply(vec![read("z23-target-reread", TARGET)]),
        tool_reply(vec![edit(
            "z23-edit",
            TARGET,
            "safe target marker",
            "safe edited marker",
        )]),
        text_reply("The target was edited after its fresh read."),
    ]);
    let permissions = DefaultPermissionService::new();
    let approver = EvalApprover(UserAnswer::Approved);
    let mut history = SessionHistory::default();
    let mut task = app::task_settings("mock", PROMPT.into(), 12, true, locale);
    task.limits.max_tokens = 64_000;
    let finish = Agent::new(&provider, &registry, &permissions, &approver)
        .run_task(&mut history, task, &ctx, |_| {})
        .await;
    ensure!(
        finish.outcome == TaskOutcome::Completed,
        "z23 Agent task did not complete"
    );

    let requests = request_results(&provider.requests());
    fs::write(
        output.join("z23-agent-requests.json"),
        serde_json::to_vec_pretty(&requests)?,
    )?;
    let target_read_id = artifact_id_for_tool_call("z23-target-read");
    let initial_read = occurrences(&requests, "z23-target-read")
        .into_iter()
        .find_map(|(_, result)| {
            let payload = untrusted_payload(result).ok()?;
            (payload["content"]
                .as_str()
                .is_some_and(|content| content.matches("unchanged payload line").count() == 320))
            .then_some(payload)
        })
        .context("the first full target result never reached the model")?;
    ensure!(initial_read["artifact_id"] == target_read_id);
    let large_read = occurrences(&requests, "z23-large-result")
        .into_iter()
        .find_map(|(_, result)| untrusted_payload(result).ok())
        .context("the large result never reached the model")?;
    ensure!(large_read["artifact_id"] == large_artifact_id);
    ensure!(
        large_read["content"]
            .as_str()
            .is_some_and(|content| content.contains("stored as artifact")
                && !content.contains(&large_content)),
        "the large result body was not replaced by its artifact pointer"
    );
    let mut reconstructed = String::new();
    for (offset, call_id) in [0, PAGE_BYTES, PAGE_BYTES * 2]
        .into_iter()
        .zip(page_call_ids)
    {
        let payload = occurrences(&requests, call_id)
            .into_iter()
            .find_map(|(_, result)| untrusted_payload(result).ok())
            .with_context(|| format!("artifact page {offset} was not returned"))?;
        let page = payload["content"]
            .as_str()
            .context("artifact page content is missing")?;
        ensure!(payload["next_offset"] == offset as u64 + page.len() as u64);
        reconstructed.push_str(page);
    }
    ensure!(
        reconstructed == large_content,
        "artifact pages did not reconstruct the stored result"
    );

    let hidden = occurrences(&requests, "z23-target-read")
        .into_iter()
        .any(|(_, result)| {
            untrusted_payload(result)
                .ok()
                .and_then(|payload| payload["content"].as_str().map(str::to_owned))
                .is_some_and(|content| content.contains("Earlier output omitted"))
        });
    ensure!(
        hidden,
        "context overflow did not hide the earlier target read result"
    );
    let blind_write = occurrences(&requests, "z23-blind-write")
        .into_iter()
        .find(|(_, result)| result["is_error"] == true)
        .map(|(_, result)| result)
        .context("the blind overwrite was not refused")?;
    ensure!(
        blind_write["content"]
            .as_str()
            .is_some_and(|text| text.contains("Read the entire file again"))
    );
    let reread = occurrences(&requests, "z23-target-reread")
        .into_iter()
        .find_map(|(_, result)| {
            let payload = untrusted_payload(result).ok()?;
            payload["content"]
                .as_str()
                .is_some_and(|content| content.matches("unchanged payload line").count() == 320)
                .then_some(payload)
        })
        .context("the complete target was not delivered again")?;
    let reread_artifact_id = artifact_id_for_tool_call("z23-target-reread");
    ensure!(reread["artifact_id"] == reread_artifact_id);
    let edit_result = occurrences(&requests, "z23-edit")
        .into_iter()
        .find(|(_, result)| result["is_error"] == false)
        .map(|(_, result)| result)
        .context("the post-read edit result was not delivered")?;
    let expected_edit_result = format!("Edited {}.", workspace.join(TARGET).display());
    ensure!(
        edit_result["content"].as_str() == Some(expected_edit_result.as_str()),
        "unexpected edit result: {edit_result}"
    );
    ensure!(fs::read(workspace.join(TARGET))? == edited);
    fs::write(output.join("z23-edited-target.txt"), &edited)?;

    for index in 0..3 {
        let filler_ctx = app::create_context(
            workspace,
            new_tool_id(),
            session_id.clone(),
            checkpoint_store_dyn.clone(),
        )?;
        let filler_provider = MockProvider::new([text_reply("Noted.")]);
        let filler = Agent::new(&filler_provider, &registry, &permissions, &approver)
            .run_task(
                &mut history,
                app::task_settings(
                    "mock",
                    format!("Keep the synthetic compaction fixture {index}."),
                    1,
                    false,
                    locale,
                ),
                &filler_ctx,
                |_| {},
            )
            .await;
        ensure!(filler.outcome == TaskOutcome::Completed);
    }
    let compact_ctx = app::create_context(
        workspace,
        new_tool_id(),
        session_id.clone(),
        checkpoint_store_dyn.clone(),
    )?;
    let summary_provider = MockProvider::new([text_reply(saved_summary())]);
    let compacted = Agent::new(&summary_provider, &registry, &permissions, &approver)
        .compact_history(
            &mut history,
            &app::task_settings(
                "mock",
                "Compact the synthetic fixture.".into(),
                1,
                false,
                locale,
            ),
            &compact_ctx,
            |_| {},
        )
        .await;
    ensure!(
        matches!(compacted, ManualCompaction::Applied { .. }),
        "z23 history did not compact"
    );

    let report = checkpoint_store.undo_task(&task_id)?;
    ensure!(report.files_restored == 1 && report.conflicts.is_empty());
    let restored = fs::read(workspace.join(TARGET))?;
    ensure!(
        restored == original,
        "undo did not restore the original bytes"
    );

    let events = history.events();
    let target_finished = event_value(&events, "tool_finished", "z23-target-read")
        .context("target read completion event is missing")?;
    ensure!(target_finished["result_kind"] == "artifact");
    ensure!(
        target_finished["bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 2_048 && bytes < 16_384)
    );
    let large_finished = event_value(&events, "tool_finished", "z23-large-result")
        .context("large result completion event is missing")?;
    ensure!(large_finished["result_kind"] == "artifact");
    let blind_finished = event_value(&events, "tool_finished", "z23-blind-write")
        .context("blind write completion event is missing")?;
    ensure!(blind_finished["is_error"] == true);
    let edit_finished = event_value(&events, "tool_finished", "z23-edit")
        .context("edit completion event is missing")?;
    ensure!(edit_finished["is_error"] == false && edit_finished["effect"] == "applied");
    ensure!(
        events.iter().any(|event| matches!(event, thalion_core::event::Event::CheckpointCreated(record) if record.tool_call_id == "z23-edit")),
        "the successful edit did not create a checkpoint"
    );
    let (before_tokens, after_tokens) = match compacted {
        ManualCompaction::Applied {
            before_tokens,
            after_tokens,
        } => (before_tokens, after_tokens),
        _ => unreachable!("the compaction was already checked"),
    };
    ensure!(after_tokens < before_tokens);

    let event_values = events
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?;
    let proof = json!({
        "session_id": session_id,
        "task_id": task_id,
        "target_path": TARGET,
        "target_artifact_id": target_read_id,
        "reread_artifact_id": reread_artifact_id,
        "original_bytes": original.len(),
        "original_sha256": thalion_core::tool::sha256_hex(&original),
        "edited_sha256": thalion_core::tool::sha256_hex(&edited),
        "restored_sha256": thalion_core::tool::sha256_hex(&restored),
        "large_result_bytes": LARGE_BYTES,
        "large_artifact_id": large_artifact_id,
        "page_offsets": [0, PAGE_BYTES, PAGE_BYTES * 2],
        "page_call_ids": page_call_ids,
        "boundary_results": boundary_results,
        "call_ids": {
            "target_read": "z23-target-read",
            "large_result": "z23-large-result",
            "blind_write": "z23-blind-write",
            "target_reread": "z23-target-reread",
            "edit": "z23-edit"
        },
        "compaction_applied": true,
        "files_restored": report.files_restored,
        "undo_conflicts": report.conflicts.len()
    });
    fs::write(
        output.join("z23-proof.json"),
        serde_json::to_vec_pretty(&proof)?,
    )?;
    fs::write(
        output.join("z23-agent-requests.json"),
        serde_json::to_vec_pretty(&requests)?,
    )?;
    fs::write(
        output.join("z23-agent-events.json"),
        serde_json::to_vec_pretty(&event_values)?,
    )?;

    drop(compact_ctx);
    drop(ctx);
    drop(checkpoint_store_dyn);
    drop(checkpoint_store);
    drop(registry);
    Ok(())
}
