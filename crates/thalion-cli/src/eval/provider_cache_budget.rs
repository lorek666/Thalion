//! Offline Eval for provider request prefixes, cache controls, and tiered budget.

use std::{fs, path::Path};

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use thalion_core::{
    context::budget::{BudgetState, ContextBudget, TokenEstimate},
    provider::{CapabilitySource, ChatRequest, ModelCapabilities, ToolSpec},
    session::{Message, Part, Role},
};

pub(super) const ID: &str = "z22-provider-cache-and-tiered-budget";
const CACHE_KEY: &str = "fixture-session-cache-key";
const CURRENT_TEXT: &str = "fixture-current-request";
const DYNAMIC_TEXT: &str = "fixture-dynamic-environment";
const SECRET_MARKER: &str = concat!("sk-test-", "provider-secret-never-in-body");

fn message(role: Role, text: &str) -> Message {
    Message {
        role,
        parts: vec![Part::Text(text.to_owned())],
        interrupted: false,
    }
}

fn capabilities() -> ModelCapabilities {
    ModelCapabilities {
        context_window: 1_000,
        max_output: 300,
        tools: true,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: true,
        price_step: Some(800),
        source: CapabilitySource::SelfCheck,
    }
}

fn count_key(value: &Value, expected: &str) -> usize {
    match value {
        Value::Object(object) => {
            usize::from(object.contains_key(expected))
                + object
                    .values()
                    .map(|value| count_key(value, expected))
                    .sum::<usize>()
        }
        Value::Array(items) => items.iter().map(|item| count_key(item, expected)).sum(),
        _ => 0,
    }
}

pub(super) fn run(output: &Path) -> anyhow::Result<()> {
    let capabilities = capabilities();
    let budget = ContextBudget::new(
        TokenEstimate {
            system: 100,
            tools: 100,
            history: 500,
            current_turn: 150,
            output_reserve: 100,
            total: 950,
        },
        &capabilities,
    );
    ensure!(budget.state == BudgetState::Compact && budget.compact_due());
    ensure!(!budget.blocked() && budget.answer_budget == 150);

    let request = ChatRequest {
        model: "fixture-model".into(),
        system: "fixture-static-system-prefix".into(),
        messages: vec![
            message(Role::User, "fixture-earlier-user"),
            message(Role::Assistant, "fixture-earlier-assistant"),
            message(Role::User, CURRENT_TEXT),
        ],
        dynamic_environment: DYNAMIC_TEXT.into(),
        tools: vec![
            ToolSpec {
                name: "z-tool".into(),
                description: "Fixture later tool".into(),
                schema: json!({"type":"object","properties":{}}),
            },
            ToolSpec {
                name: "a-tool".into(),
                description: "Fixture first tool".into(),
                schema: json!({"type":"object","properties":{}}),
            },
        ],
        max_output: u32::try_from(budget.answer_budget).context("answer budget overflowed")?,
        cache_key: Some(CACHE_KEY.into()),
    };
    let bodies = thalion_providers::offline_eval::request_bodies(request, capabilities.clone())
        .map_err(anyhow::Error::msg)?;
    let anthropic = &bodies["anthropic"];
    let openai = &bodies["openai"];
    let gemini = &bodies["gemini"];
    let anthropic_breakpoints = count_key(anthropic, "cache_control");
    let ordered_tools = ["a-tool", "z-tool"];
    ensure!(anthropic_breakpoints <= 4);
    ensure!(openai["prompt_cache_key"] == CACHE_KEY);
    ensure!(anthropic["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .map(|message| message["role"].as_str().unwrap_or_default())
            .eq(["user", "assistant", "user"])
    }));
    ensure!(openai["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .map(|message| message["role"].as_str().unwrap_or_default())
            .eq(["system", "user", "assistant", "user"])
    }));
    ensure!(gemini["contents"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .map(|message| message["role"].as_str().unwrap_or_default())
            .eq(["user", "model", "user"])
    }));
    let body_text = serde_json::to_string(&bodies)?;
    let credential_marker_absent = !body_text.contains(SECRET_MARKER);
    ensure!(credential_marker_absent);
    ensure!(anthropic["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default())
            .eq(ordered_tools)
    }));
    ensure!(openai["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap_or_default())
            .eq(ordered_tools)
    }));
    ensure!(
        gemini["tools"][0]["functionDeclarations"]
            .as_array()
            .is_some_and(|tools| {
                tools
                    .iter()
                    .map(|tool| tool["name"].as_str().unwrap_or_default())
                    .eq(ordered_tools)
            })
    );

    fs::write(
        output.join("provider-bodies.json"),
        serde_json::to_vec_pretty(&bodies)?,
    )?;
    fs::write(
        output.join("provider-cache-budget.json"),
        serde_json::to_vec_pretty(&json!({
            "budget": {
                "context_window": budget.thresholds.context_window,
                "price_step": capabilities.price_step,
                "estimated_input": budget.estimate.input(),
                "estimated_total": budget.estimate.total,
                "compact_at": budget.thresholds.compact_at,
                "hard_limit": budget.thresholds.hard_limit,
                "answer_budget": budget.answer_budget,
                "state": "compact",
                "compact_due": budget.compact_due(),
                "blocked": budget.blocked()
            },
            "anthropic_cache_breakpoints": anthropic_breakpoints,
            "openai_cache_key": CACHE_KEY,
            "credential_marker_absent": credential_marker_absent,
            "ordered_tools": ordered_tools
        }))?,
    )?;
    Ok(())
}
