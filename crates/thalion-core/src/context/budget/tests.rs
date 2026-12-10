use serde_json::json;

use crate::context::budget::{
    BudgetState, ContextBudget, ContextThresholds, OUTPUT_RESERVE_CAP, TokenEstimate,
    TokenEstimator, UsageComparison,
};
use crate::provider::{
    CapabilitySource, ChatRequest, ModelCapabilities, ToolCall, ToolSpec, Usage,
};
use crate::session::{Message, Part, Role};

const ESTIMATOR: TokenEstimator = TokenEstimator;

fn capabilities(
    context_window: u32,
    max_output: u32,
    price_step: Option<u32>,
) -> ModelCapabilities {
    ModelCapabilities {
        context_window,
        max_output,
        tools: true,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        price_step,
        source: CapabilitySource::Builtin,
    }
}

fn request(
    system: &str,
    messages: Vec<Message>,
    tools: Vec<ToolSpec>,
    max_output: u32,
) -> ChatRequest {
    ChatRequest {
        model: "gpt-5.4".to_owned(),
        system: system.to_owned(),
        messages,
        tools,
        max_output,
        dynamic_environment: String::new(),
        cache_key: None,
    }
}

fn message(role: Role, parts: Vec<Part>) -> Message {
    Message {
        role,
        parts,
        interrupted: false,
    }
}

fn text(role: Role, text: &str) -> Message {
    message(role, vec![Part::Text(text.to_owned())])
}

fn estimate_for(total: u64) -> TokenEstimate {
    TokenEstimate {
        system: 0,
        tools: 0,
        history: 0,
        current_turn: total,
        output_reserve: 0,
        total,
    }
}

#[test]
fn environment_counts_only_towards_the_current_request_and_old_captures_still_decode() {
    let baseline = request("static", vec![text(Role::User, "question")], vec![], 1024);
    let old = serde_json::to_value(&baseline).unwrap();
    assert!(old.get("dynamic_environment").is_none());
    let mut current: ChatRequest = serde_json::from_value(old).unwrap();
    assert_eq!(current, baseline);
    current.dynamic_environment = "Reply in the user's UI language: zh-CN".into();
    let before = ESTIMATOR.estimate(&baseline);
    let after = ESTIMATOR.estimate(&current);
    let added = ESTIMATOR.count_text(&current.dynamic_environment);
    assert!(added > 0);
    assert_eq!(after.total - before.total, added);
    assert_eq!(after.current_turn - before.current_turn, added);
    assert_eq!(
        (before.system, before.history),
        (after.system, after.history)
    );
    crate::prompt::layout::assert_cache_prefix_stable(&baseline, &current);
}

#[test]
fn empty_text_and_empty_request_estimate_zero() {
    assert_eq!(ESTIMATOR.count_text(""), 0);
    let estimate = ESTIMATOR.estimate(&request("", Vec::new(), Vec::new(), 4_096));
    assert_eq!(estimate.system, 0);
    assert_eq!(estimate.tools, 0);
    assert_eq!(estimate.history, 0);
    assert_eq!(estimate.current_turn, 0);
    assert_eq!(estimate.output_reserve, 4_096);
    assert_eq!(estimate.total, 4_096);
    assert_eq!(estimate.input(), 0);
}

#[test]
fn mixed_chinese_and_english_text_is_counted() {
    let english = ESTIMATOR.count_text("hello world");
    let chinese = ESTIMATOR.count_text("你好世界");
    let mixed = ESTIMATOR.count_text("hello 世界");
    assert!(english > 0);
    assert!(chinese > 0);
    assert!(mixed > 0);
    assert!(mixed >= english);
    assert!(ESTIMATOR.count_text("hello world hello world") > ESTIMATOR.count_text("hello world"));
}

#[test]
fn output_reserve_is_capped_at_eight_thousand() {
    for (max_output, expected) in [(0, 0), (4_096, 4_096), (8_000, 8_000), (8_001, 8_000)] {
        let estimate = ESTIMATOR.estimate(&request("", Vec::new(), Vec::new(), max_output));
        assert_eq!(estimate.output_reserve, expected, "max_output {max_output}");
    }
    assert_eq!(
        ESTIMATOR
            .estimate(&request("", Vec::new(), Vec::new(), 1_000_000))
            .output_reserve,
        OUTPUT_RESERVE_CAP
    );
}

#[test]
fn tool_schema_tokens_are_available_separately() {
    let tool = ToolSpec {
        name: "read_file".to_owned(),
        description: "Read a file inside the workspace.".to_owned(),
        schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative path." }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
    };
    let schema = ESTIMATOR.tool_schema_tokens(&tool);
    assert!(schema > 0);
    assert_eq!(schema, ESTIMATOR.count_json(&tool.schema));
    let estimate = ESTIMATOR.estimate(&request("", Vec::new(), vec![tool.clone()], 1_000));
    assert_eq!(estimate.tools, ESTIMATOR.tool_spec_tokens(&tool));
    assert!(estimate.tools >= schema);
}

#[test]
fn tool_call_arguments_and_results_are_counted() {
    let plain = ESTIMATOR.estimate(&request(
        "",
        vec![text(Role::User, "run it")],
        Vec::new(),
        1_000,
    ));
    let call = ToolCall {
        id: "call_1".to_owned(),
        name: "read_file".to_owned(),
        args: json!({ "path": "/tmp/example.txt", "limit": 10 }),
        provider_state: None,
    };
    let with_call = ESTIMATOR.estimate(&request(
        "",
        vec![
            text(Role::User, "run it"),
            message(Role::Assistant, vec![Part::ToolCall(call)]),
            message(
                Role::Tool,
                vec![Part::ToolResult {
                    tool_call_id: "call_1".to_owned(),
                    content: "file contents".to_owned(),
                    is_error: false,
                }],
            ),
        ],
        Vec::new(),
        1_000,
    ));
    assert!(with_call.current_turn > plain.current_turn);
}

#[test]
fn history_and_current_turn_split_at_the_last_user_message() {
    let history = vec![
        text(Role::User, "first question"),
        text(Role::Assistant, "first answer"),
    ];
    let current = vec![
        text(Role::User, "second question"),
        text(Role::Assistant, "working on it"),
    ];
    let mut messages = history.clone();
    messages.extend(current.clone());
    let estimate = ESTIMATOR.estimate(&request("system", messages, Vec::new(), 1_000));
    let expected_history = history
        .iter()
        .map(|message| ESTIMATOR.count_message(message))
        .sum::<u64>();
    let expected_current = current
        .iter()
        .map(|message| ESTIMATOR.count_message(message))
        .sum::<u64>();
    assert_eq!(estimate.history, expected_history);
    assert_eq!(estimate.current_turn, expected_current);
    assert_eq!(
        estimate.total,
        estimate.system
            + estimate.tools
            + estimate.history
            + estimate.current_turn
            + estimate.output_reserve
    );
    assert_eq!(estimate.input(), estimate.total - estimate.output_reserve);
}

#[test]
fn a_request_without_a_user_message_has_no_current_turn() {
    let orphan = text(Role::Assistant, "orphan");
    let estimate = ESTIMATOR.estimate(&request("", vec![orphan.clone()], Vec::new(), 1_000));
    assert_eq!(estimate.current_turn, 0);
    assert_eq!(estimate.history, ESTIMATOR.count_message(&orphan));
}

#[test]
fn thresholds_for_a_32k_window_are_ordered_and_bounded() {
    let thresholds = ContextThresholds::from_capabilities(&capabilities(32_000, 4_096, None));
    assert_eq!(thresholds.compact_at, 25_600);
    assert_eq!(thresholds.hard_limit, 30_400);
    assert_eq!(thresholds.pre_compact_at, 0);
    assert!(thresholds.pre_compact_at <= thresholds.compact_at);
    assert!(thresholds.compact_at < thresholds.hard_limit);

    assert_eq!(thresholds.state_at(0), BudgetState::PreCompact);
    assert_eq!(thresholds.state_at(25_599), BudgetState::PreCompact);
    assert_eq!(thresholds.state_at(25_600), BudgetState::PreCompact);
    assert_eq!(thresholds.state_at(25_601), BudgetState::Compact);
    assert_eq!(thresholds.state_at(30_400), BudgetState::Compact);
    assert_eq!(thresholds.state_at(30_401), BudgetState::Blocked);
}

#[test]
fn thresholds_for_a_1m_window_are_ordered_and_bounded() {
    let thresholds = ContextThresholds::from_capabilities(&capabilities(1_000_000, 32_000, None));
    assert_eq!(thresholds.compact_at, 800_000);
    assert_eq!(thresholds.pre_compact_at, 890_000);
    assert_eq!(thresholds.hard_limit, 950_000);
    assert!(thresholds.compact_at < thresholds.pre_compact_at);
    assert!(thresholds.pre_compact_at < thresholds.hard_limit);

    assert_eq!(thresholds.state_at(799_999), BudgetState::Normal);
    assert_eq!(thresholds.state_at(800_000), BudgetState::Normal);
    assert_eq!(thresholds.state_at(800_001), BudgetState::Compact);
    assert_eq!(thresholds.state_at(890_000), BudgetState::Compact);
    assert_eq!(thresholds.state_at(950_000), BudgetState::Compact);
    assert_eq!(thresholds.state_at(950_001), BudgetState::Blocked);
}

#[test]
fn price_step_lowers_the_compression_threshold() {
    let thresholds =
        ContextThresholds::from_capabilities(&capabilities(1_050_000, 128_000, Some(272_000)));
    assert_eq!(thresholds.compact_at, 272_000);
    assert_eq!(thresholds.hard_limit, 997_500);
    assert_eq!(thresholds.pre_compact_at, 937_500);
    assert!(thresholds.compact_at < thresholds.pre_compact_at);
    assert!(thresholds.pre_compact_at < thresholds.hard_limit);
}

#[test]
fn price_step_above_eighty_percent_does_not_raise_the_threshold() {
    let with_step =
        ContextThresholds::from_capabilities(&capabilities(272_000, 64_000, Some(400_000)));
    let without_step = ContextThresholds::from_capabilities(&capabilities(272_000, 64_000, None));
    assert_eq!(with_step.compact_at, 217_600);
    assert_eq!(without_step.compact_at, 217_600);
}

#[test]
fn user_override_capabilities_drive_the_thresholds() {
    let builtin = capabilities(128_000, 16_000, None);
    let mut user = capabilities(32_000, 4_000, Some(20_000));
    user.source = CapabilitySource::UserOverride;
    assert_eq!(
        ContextThresholds::from_capabilities(&builtin).compact_at,
        102_400
    );
    let thresholds = ContextThresholds::from_capabilities(&user);
    assert_eq!(thresholds.compact_at, 20_000);
    assert_eq!(thresholds.hard_limit, 30_400);
    assert_eq!(thresholds.context_window, 32_000);
}

#[test]
fn answer_budget_uses_the_remaining_window_and_model_maximum() {
    let estimate = estimate_for(250_000);
    let capped = ContextBudget::new(estimate.clone(), &capabilities(272_000, 16_000, None));
    assert_eq!(capped.estimate.input(), 250_000);
    assert_eq!(capped.answer_budget, 16_000);

    let roomy = ContextBudget::new(estimate, &capabilities(272_000, 100_000, None));
    assert_eq!(roomy.answer_budget, 22_000);
}

#[test]
fn answer_budget_never_underflows() {
    let budget = ContextBudget::new(estimate_for(300_000), &capabilities(272_000, 16_000, None));
    assert_eq!(budget.answer_budget, 0);
    assert!(budget.blocked());
}

#[test]
fn budget_helpers_report_each_line_independently() {
    let capabilities = capabilities(1_000_000, 32_000, None);
    let below = ContextBudget::new(estimate_for(799_999), &capabilities);
    assert!(!below.compact_due());
    assert!(!below.pre_compact_due());
    assert!(!below.blocked());
    assert_eq!(below.state, BudgetState::Normal);

    let soft = ContextBudget::new(estimate_for(800_000), &capabilities);
    assert!(!soft.compact_due());
    assert!(!soft.pre_compact_due());
    assert!(!soft.blocked());
    assert_eq!(soft.state, BudgetState::Normal);

    let above_soft = ContextBudget::new(estimate_for(800_001), &capabilities);
    assert!(above_soft.compact_due());
    assert!(!above_soft.pre_compact_due());
    assert!(!above_soft.blocked());
    assert_eq!(above_soft.state, BudgetState::Compact);

    let pre = ContextBudget::new(estimate_for(890_000), &capabilities);
    assert!(pre.pre_compact_due());
    assert_eq!(pre.state, BudgetState::Compact);

    let hard = ContextBudget::new(estimate_for(950_001), &capabilities);
    assert!(hard.blocked());
    assert_eq!(hard.state, BudgetState::Blocked);
}

#[test]
fn usage_comparison_keeps_missing_actual_usage_unknown() {
    let estimate = TokenEstimate {
        system: 10,
        tools: 20,
        history: 30,
        current_turn: 40,
        output_reserve: 50,
        total: 150,
    };
    assert!(
        UsageComparison::new(estimate.clone(), None)
            .input_delta()
            .is_none()
    );
    assert!(
        UsageComparison::new(
            estimate.clone(),
            Some(Usage {
                input: None,
                cached_input: None,
                cache_write_input: None,
                output: None,
                reasoning_output: None,
                total: None,
            })
        )
        .input_delta()
        .is_none()
    );

    let actual = Usage {
        input: Some(95),
        cached_input: Some(5),
        cache_write_input: None,
        output: Some(8),
        reasoning_output: None,
        total: Some(145),
    };
    let comparison = UsageComparison::new(estimate.clone(), Some(actual));
    assert_eq!(comparison.input_delta(), Some(5));
    assert_eq!(comparison.total_delta(), Some(5));

    let zero = Usage {
        input: Some(0),
        cached_input: None,
        cache_write_input: None,
        output: None,
        reasoning_output: None,
        total: None,
    };
    assert_eq!(
        UsageComparison::new(estimate, Some(zero)).input_delta(),
        Some(100)
    );
}

fn usage_deltas(
    estimated: u64,
    input: Option<u64>,
    total: Option<u64>,
) -> (Option<i64>, Option<i64>) {
    let actual = Usage {
        input,
        total,
        cached_input: None,
        cache_write_input: None,
        output: None,
        reasoning_output: None,
    };
    let comparison = UsageComparison::new(estimate_for(estimated), Some(actual));
    (comparison.input_delta(), comparison.total_delta())
}

#[test]
fn usage_deltas_keep_small_signed_differences_between_large_counts() {
    assert_eq!(
        usage_deltas(u64::MAX - 1, Some(u64::MAX - 2), Some(u64::MAX)),
        (Some(1), Some(-1))
    );
}

#[test]
fn usage_deltas_clamp_only_outside_the_signed_range() {
    let max = i64::MAX as u64;
    for (estimated, actual, expected) in [
        (max, 1, i64::MAX - 1),
        (max, 0, i64::MAX),
        (max + 1, 0, i64::MAX),
        (u64::MAX, 0, i64::MAX),
        (0, max, i64::MIN + 1),
        (0, max + 1, i64::MIN),
        (0, max + 2, i64::MIN),
        (0, u64::MAX, i64::MIN),
    ] {
        assert_eq!(
            usage_deltas(estimated, Some(actual), Some(actual)),
            (Some(expected), Some(expected)),
            "estimated={estimated}, actual={actual}"
        );
    }
}

#[test]
fn usage_deltas_distinguish_missing_counts_from_reported_zero() {
    let missing = UsageComparison::new(estimate_for(7), None);
    assert_eq!((missing.input_delta(), missing.total_delta()), (None, None));
    assert_eq!(usage_deltas(7, None, Some(0)), (None, Some(7)));
    assert_eq!(usage_deltas(7, Some(0), None), (Some(7), None));
    assert_eq!(usage_deltas(0, Some(0), Some(0)), (Some(0), Some(0)));
}

#[test]
fn realistic_request_estimates_every_category() {
    let tools = vec![
        ToolSpec {
            name: "read_file".to_owned(),
            description: "Read a file.".to_owned(),
            schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "write_file".to_owned(),
            description: "Write a file.".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "run_command".to_owned(),
            description: "Run an approved command.".to_owned(),
            schema: json!({
                "type": "object",
                "properties": { "argv": { "type": "array", "items": { "type": "string" } } },
                "required": ["argv"]
            }),
        },
    ];
    let messages = vec![
        text(Role::User, "Please tidy the folder."),
        text(Role::Assistant, "I will inspect it first."),
        text(Role::User, "Use the report folder."),
        text(Role::Assistant, "Understood."),
        text(Role::User, "Now list the files."),
        message(
            Role::Assistant,
            vec![Part::ToolCall(ToolCall {
                id: "call_1".to_owned(),
                name: "run_command".to_owned(),
                args: json!({ "argv": ["ls", "-la"] }),
                provider_state: None,
            })],
        ),
        message(
            Role::Tool,
            vec![Part::ToolResult {
                tool_call_id: "call_1".to_owned(),
                content: "a.txt\nb.txt".to_owned(),
                is_error: false,
            }],
        ),
    ];
    let request = request(
        "You are Thalion. Reply in the user's language and stay inside the workspace.",
        messages,
        tools,
        16_000,
    );
    let estimate = ESTIMATOR.estimate(&request);
    assert!(estimate.system > 0);
    assert!(estimate.tools > 0);
    assert!(estimate.history > 0);
    assert!(estimate.current_turn > 0);
    assert_eq!(estimate.output_reserve, 8_000);
    assert_eq!(
        estimate.total,
        estimate.system
            + estimate.tools
            + estimate.history
            + estimate.current_turn
            + estimate.output_reserve
    );
    assert_eq!(estimate.input(), estimate.total - estimate.output_reserve);

    let capabilities = capabilities(200_000, 16_000, Some(200_000));
    let budget = ContextBudget::new(estimate.clone(), &capabilities);
    assert_eq!(budget.thresholds.compact_at, 160_000);
    assert_eq!(budget.thresholds.hard_limit, 190_000);
    assert_eq!(
        budget.answer_budget,
        16_000_u64.min(200_000_u64.saturating_sub(estimate.input()))
    );
    assert_eq!(budget.state, budget.thresholds.state_at(estimate.total));
}

#[test]
fn very_large_input_is_counted_without_overflow() {
    let huge = "a".repeat(200_000);
    let estimate = ESTIMATOR.estimate(&request("", vec![text(Role::User, &huge)], Vec::new(), 0));
    assert!(estimate.current_turn > 0);
    assert_eq!(estimate.total, estimate.current_turn);
}

#[test]
fn estimates_are_deterministic() {
    let request = request(
        "system",
        vec![
            text(Role::User, "first"),
            text(Role::Assistant, "second"),
            text(Role::User, "third"),
        ],
        Vec::new(),
        4_096,
    );
    assert_eq!(ESTIMATOR.estimate(&request), ESTIMATOR.estimate(&request));
}

#[test]
fn token_estimate_round_trips_through_json() {
    let estimate = estimate_for(42);
    let json = serde_json::to_string(&estimate).unwrap();
    let back: TokenEstimate = serde_json::from_str(&json).unwrap();
    assert_eq!(back, estimate);
}

#[test]
fn evaluate_combines_estimation_with_capabilities() {
    let request = request("system", vec![text(Role::User, "hello")], Vec::new(), 4_096);
    let capabilities = capabilities(32_000, 4_096, None);
    let budget = ContextBudget::evaluate(&request, &capabilities);
    assert_eq!(budget.estimate, ESTIMATOR.estimate(&request));
    assert_eq!(budget.thresholds.compact_at, 25_600);
    assert_eq!(
        budget.answer_budget,
        4_096_u64.min(32_000_u64.saturating_sub(budget.estimate.input()))
    );
}

#[test]
fn context_budget_round_trips_through_json() {
    let budget = ContextBudget::new(estimate_for(42), &capabilities(32_000, 4_096, None));
    let json = serde_json::to_string(&budget).unwrap();
    let back: ContextBudget = serde_json::from_str(&json).unwrap();
    assert_eq!(back, budget);
}
