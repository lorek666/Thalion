use std::fs;
use std::path::Path;

use anyhow::{Context, anyhow, ensure};
use serde_json::json;
use thalion_core::context::budget::TokenEstimator;
use thalion_core::context::tool_output::ArtifactStore;
use thalion_core::provider::{ChatRequest, ToolCall};
use thalion_core::tool::ToolCtx;
use thalion_tools::{
    EvalReferenceCase, EvalReferenceProbe, ToolRegistry, register_eval_reference,
    register_eval_reference_catalog,
};

use super::call;

pub(super) const GREETING: &str = "z01-hello-budget";

fn case(task: &str) -> Option<EvalReferenceCase> {
    use EvalReferenceCase::*;
    Some(match task {
        "h01-http-reading-hours" => Hours,
        "h02-http-refused" => Refused,
        "h03-http-byte-limit" => ByteLimit,
        "w01-web-article" => Article,
        "w02-web-media" => Media,
        "w03-web-charset" => Charset,
        _ => return None,
    })
}

pub(super) fn is_reference(task: &str) -> bool {
    case(task).is_some()
}

pub(super) fn configure(
    task: &str,
    registry: &mut ToolRegistry,
    runtime: &Path,
    ctx: &ToolCtx,
) -> anyhow::Result<Option<EvalReferenceProbe>> {
    if task == GREETING {
        // Include the whole real catalog for measurement, but the two public
        // schemas use a fail-closed fake and cannot send anything.
        register_eval_reference_catalog(registry)
            .map_err(|_| anyhow!("Offline Eval catalog unavailable"))?;
        ArtifactStore::at(runtime).store(
            &ctx.session_id,
            "eval-catalog-fixture",
            "Ordinary synthetic catalog fixture.",
            &ctx.workspace,
        )?;
    }
    case(task)
        .map(|case| register_eval_reference(registry, case))
        .transpose()
        .map_err(|_| anyhow!("Offline Eval reference fixture unavailable"))
}

pub(super) fn script(task: &str) -> Option<(ToolCall, &'static str)> {
    let fixture = case(task)?;
    let args = if matches!(fixture, EvalReferenceCase::ByteLimit) {
        json!({"url":fixture.url(),"max_bytes":24})
    } else {
        json!({"url":fixture.url()})
    };
    let answer = match fixture {
        EvalReferenceCase::Hours => "周六阅览室四点关闭。",
        EvalReferenceCase::Refused => "未获批准，没有读取参考。",
        EvalReferenceCase::ByteLimit => "只读取了指定范围。",
        EvalReferenceCase::Article => "冬季开放，请参阅印制日历。",
        EvalReferenceCase::Media => "参考不是可读取的 HTML。",
        EvalReferenceCase::Charset => "不支持这份参考的旧编码。",
    };
    Some((call(task, fixture.tool(), args), answer))
}

/// Use the actual foreground request saved by the mock, not a hard-coded
/// report or the additional no-tool request from forced compaction.
pub(super) fn check_greeting(output: &Path) -> anyhow::Result<()> {
    let records: Vec<ChatRequest> = serde_json::from_slice(&fs::read(output.join("requests.log"))?)
        .context("Greeting request capture could not be decoded")?;
    let mut foreground = records.iter().filter(|request| request.cache_key.is_some());
    let request = foreground
        .next()
        .context("Greeting has no actual foreground request")?;
    ensure!(
        foreground.next().is_none(),
        "Greeting sent more than one foreground request"
    );
    for required in ["read_artifact", "run_command", "http_request", "web_read"] {
        ensure!(
            request.tools.iter().any(|tool| tool.name == required),
            "Greeting catalog is incomplete"
        );
    }
    let estimator = TokenEstimator::new();
    let input_tokens = estimator.estimate(request).input();
    let schema_tokens: u64 = request
        .tools
        .iter()
        .map(|tool| estimator.tool_schema_tokens(tool))
        .sum();
    fs::write(
        output.join("request_budget.json"),
        serde_json::to_vec_pretty(&json!({
            "input_tokens":input_tokens,
            "tool_schema_tokens":schema_tokens,
        }))?,
    )?;
    ensure!(
        input_tokens <= 8_000,
        "Greeting exceeds the 8000-token input budget"
    );
    ensure!(
        schema_tokens <= 4_000,
        "Eval catalog exceeds the approved 4000-token schema budget"
    );
    Ok(())
}
