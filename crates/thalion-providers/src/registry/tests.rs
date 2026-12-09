use thalion_core::provider::{CapabilitySource, ModelCapabilities};

use super::{
    BUILTIN, BUILTIN_SNAPSHOT, BuiltinTable, CapabilityStore, Vendor, builtin, builtin_compatible,
    conservative_default,
};

const VENDORS: [Vendor; 4] = [
    Vendor::Anthropic,
    Vendor::OpenAi,
    Vendor::Google,
    Vendor::Xai,
];

fn entry(context_window: u32, max_output: u32) -> ModelCapabilities {
    ModelCapabilities {
        context_window,
        max_output,
        tools: true,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        price_step: None,
        source: CapabilitySource::Default,
    }
}

fn parse(json: &str) -> BuiltinTable {
    BuiltinTable::parse(json).expect("the snapshot must parse")
}

#[test]
fn the_embedded_snapshot_covers_every_vendor() {
    let table = parse(BUILTIN_SNAPSHOT);
    for (vendor, expected_count) in [
        (Vendor::Anthropic, 16),
        (Vendor::OpenAi, 46),
        (Vendor::Google, 24),
        (Vendor::Xai, 7),
    ] {
        let count = table
            .exact
            .keys()
            .filter(|(owner, _)| *owner == vendor)
            .count();
        assert_eq!(count, expected_count, "unexpected {vendor:?} model count");
    }

    // The table the product uses is the parsed snapshot, not the empty fallback.
    assert_eq!(BUILTIN.exact.len(), table.exact.len());
    assert!(table.exact.len() >= 80);
}

#[test]
fn every_built_in_entry_is_usable() {
    let table = parse(BUILTIN_SNAPSHOT);
    for (model, capabilities) in &table.exact {
        assert!(capabilities.context_window > 0, "{model:?} has no window");
        assert!(capabilities.max_output > 0, "{model:?} has no output limit");
        // models.dev records no streaming flag; the documented default applies.
        assert!(capabilities.streaming, "{model:?} must stream by default");
        assert_eq!(capabilities.source, CapabilitySource::Builtin);
    }
}

#[test]
fn the_snapshot_records_where_it_came_from() {
    let snapshot: serde_json::Value = serde_json::from_str(BUILTIN_SNAPSHOT).expect("valid JSON");
    assert_eq!(snapshot["repository_license"], "MIT");
    assert_eq!(
        snapshot["repository"],
        "https://github.com/anomalyco/models.dev"
    );
    for field in ["fetched_at", "repository_head_at_fetch"] {
        assert!(
            snapshot[field]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "{field} is missing"
        );
    }
    for vendor in ["anthropic", "openai", "google", "xai"] {
        let shard = &snapshot["shards"][vendor];
        assert_eq!(shard["sha256"].as_str().map(str::len), Some(64));
        assert!(shard["bytes"].as_u64().is_some_and(|bytes| bytes > 0));
    }
}

#[test]
fn unknown_models_fall_back_to_the_conservative_default() {
    let expected = ModelCapabilities {
        context_window: 128_000,
        max_output: 4_096,
        tools: false,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        price_step: None,
        source: CapabilitySource::Default,
    };
    assert_eq!(conservative_default(), expected);

    for vendor in VENDORS {
        assert_eq!(builtin(vendor, "no-such-model"), None);
        let resolved = CapabilityStore::new().resolve(vendor, "no-such-model");
        assert_eq!(resolved, expected, "{vendor:?}");
        assert_eq!(resolved.source, CapabilitySource::Default);
    }
}

#[test]
fn built_in_entries_come_from_the_data_file() {
    let claude = builtin(Vendor::Anthropic, "claude-opus-5-5").expect("listed");
    assert_eq!(claude.context_window, 1_000_000);
    assert_eq!(claude.max_output, 128_000);
    assert!(claude.tools && claude.thinking && claude.prompt_cache);
    assert!(claude.image_input && claude.pdf_input);

    let gpt = builtin(Vendor::OpenAi, "gpt-4o-mini").expect("listed");
    assert_eq!(gpt.context_window, 128_000);
    assert_eq!(gpt.max_output, 16_384);
    assert!(gpt.tools && gpt.prompt_cache && gpt.image_input);
    assert!(!gpt.thinking);

    let gemini = builtin(Vendor::Google, "gemini-4-carbon").expect("listed");
    assert_eq!(gemini.context_window, 1_048_576);
    assert_eq!(gemini.max_output, 32_768);
    assert!(gemini.tools && gemini.thinking && gemini.prompt_cache);

    // A capability models.dev marks as unsupported stays off.
    let no_cache = builtin(Vendor::OpenAi, "gpt-5-pro").expect("listed");
    assert!(!no_cache.prompt_cache);
    assert!(no_cache.tools);
}

#[test]
fn input_limit_and_input_price_steps_are_mapped_from_the_snapshot() {
    let gpt = builtin(Vendor::OpenAi, "gpt-5").expect("listed");
    assert_eq!(gpt.context_window, 272_000);

    let gpt_with_price_step = builtin(Vendor::OpenAi, "gpt-5.4").expect("listed");
    assert_eq!(gpt_with_price_step.price_step, Some(272_000));

    let model_without_a_price_step = builtin(Vendor::OpenAi, "gpt-4o-mini").expect("listed");
    assert_eq!(model_without_a_price_step.price_step, None);

    let xai = builtin(Vendor::Xai, "grok-4.5").expect("listed");
    assert_eq!(xai.price_step, Some(200_000));

    let snapshot: serde_json::Value =
        serde_json::from_str(BUILTIN_SNAPSHOT).expect("valid embedded snapshot");
    let openai_input_limits = snapshot["vendors"]["openai"]
        .as_array()
        .expect("OpenAI entries are an array")
        .iter()
        .filter(|entry| entry["input_limit"].as_u64().is_some())
        .count();
    assert_eq!(openai_input_limits, 34);
}

#[test]
fn embedded_snapshot_contains_only_the_expected_price_increase_steps() {
    let table = parse(BUILTIN_SNAPSHOT);
    for (vendor, expected_count) in [
        (Vendor::Anthropic, 1),
        (Vendor::OpenAi, 21),
        (Vendor::Google, 5),
        (Vendor::Xai, 7),
    ] {
        let count = table
            .exact
            .iter()
            .filter(|((owner, _), capabilities)| {
                *owner == vendor && capabilities.price_step.is_some()
            })
            .count();
        assert_eq!(count, expected_count, "unexpected {vendor:?} price steps");
    }
}

#[test]
fn staircase_parser_ignores_cheaper_tiers_and_uses_the_first_price_increase() {
    let table = parse(
        r#"{"vendors":{"openai":[
            {"id":"tiered-model","context_window":1000,"max_output":100,
             "cost":{"text":{"input":{"price":1.0,"overrides":[
                 {"when":{"context":{"gt":800}},"price":0.5},
                 {"when":{"context":{"gt":900}},"price":3.0},
                 {"when":{"context":{"gt":600}},"price":2.0}
             ]}}}}
        ]}}"#,
    );
    assert_eq!(
        table
            .lookup(Vendor::OpenAi, "tiered-model")
            .expect("listed")
            .price_step,
        Some(600)
    );

    let stable_tiered = parse(
        r#"{"vendors":{"openai":[
            {"id":"stable-tiered-model","context_window":1000,"max_output":100,
             "cost":{"input":1.0,"tiers":[
                 {"tier":{"type":"context","size":800},"input":0.75},
                 {"tier":{"type":"context","size":900},"input":2.0}
             ]}}
        ]}}"#,
    );
    assert_eq!(
        stable_tiered
            .lookup(Vendor::OpenAi, "stable-tiered-model")
            .expect("listed")
            .price_step,
        Some(900)
    );
}

#[test]
fn older_capability_records_without_price_step_deserialize_to_none() {
    let old_record = r#"{
        "context_window":128000,
        "max_output":4096,
        "tools":false,
        "streaming":true,
        "thinking":false,
        "image_input":false,
        "pdf_input":false,
        "prompt_cache":false,
        "source":"builtin"
    }"#;
    let capabilities: ModelCapabilities =
        serde_json::from_str(old_record).expect("pre-T19 capability data remains readable");
    assert_eq!(capabilities.price_step, None);
}

#[test]
fn openai_compatible_lookup_finds_other_vendors_without_changing_dedicated_scope() {
    assert_eq!(
        builtin(Vendor::Xai, "grok-4.5"),
        builtin_compatible("GROK-4.5-fast")
    );
    assert!(builtin(Vendor::OpenAi, "grok-4.5").is_none());
    assert!(builtin(Vendor::Anthropic, "grok-4.5").is_none());
    assert!(builtin(Vendor::Google, "grok-4.5").is_none());

    let xai_models = BUILTIN
        .exact
        .keys()
        .filter(|(vendor, _)| *vendor == Vendor::Xai)
        .count();
    assert_eq!(xai_models, 7);
    assert!(builtin(Vendor::Xai, "grok-imagine-image").is_none());
    assert!(builtin(Vendor::Xai, "grok-imagine-video").is_none());
}

#[test]
fn snapshot_rejects_model_ids_repeated_across_vendors() {
    let duplicate = r#"{"vendors":{
        "openai":[{"id":"shared-model","context_window":10,"max_output":10}],
        "xai":[{"id":"SHARED-MODEL","context_window":0,"max_output":20}]
    }}"#;
    let error = BuiltinTable::parse(duplicate)
        .err()
        .expect("cross-vendor duplicate must fail");
    assert!(error.to_string().contains("shared-model"));
}

#[test]
fn compatible_lookup_uses_the_longest_prefix_across_vendors() {
    let table = parse(
        r#"{"vendors":{
            "openai":[{"id":"relay-model","context_window":10,"max_output":10}],
            "xai":[{"id":"relay-model-fast","context_window":20,"max_output":20}]
        }}"#,
    );
    assert_eq!(
        table
            .lookup_any("RELAY-MODEL-FAST-preview")
            .expect("longest model family should match")
            .context_window,
        20
    );
}

#[test]
fn self_check_preserves_builtin_price_step_and_user_override_can_replace_it() {
    let store = CapabilityStore::new();
    let model = "gpt-5.4";
    let mut self_checked = entry(32_000, 4_000);
    self_checked.price_step = Some(64_000);

    store.record_self_check(model, self_checked);
    assert_eq!(
        store.resolve(Vendor::OpenAi, model).price_step,
        Some(272_000)
    );

    let mut user_override = entry(64_000, 8_000);
    user_override.price_step = Some(50_000);
    store
        .set_override(model, user_override.clone())
        .expect("set override");
    assert_eq!(
        store.resolve(Vendor::OpenAi, model).price_step,
        Some(50_000)
    );

    user_override.price_step = None;
    store
        .set_override(model, user_override)
        .expect("set override");
    assert_eq!(store.resolve(Vendor::OpenAi, model).price_step, None);
}

#[test]
fn lookup_ignores_case_and_dated_ids_resolve_exactly() {
    assert_eq!(
        builtin(Vendor::OpenAi, "GPT-4O-Mini"),
        builtin(Vendor::OpenAi, "gpt-4o-mini")
    );
    let table = parse(BUILTIN_SNAPSHOT);
    let dated = builtin(Vendor::OpenAi, "gpt-4o-2024-08-06").expect("listed");
    // A dated id is its own entry, not a match on the family.
    assert!(
        table
            .exact
            .contains_key(&(Vendor::OpenAi, "gpt-4o-2024-08-06".to_owned()))
    );
    assert!(
        table
            .exact
            .contains_key(&(Vendor::OpenAi, "gpt-4o".to_owned()))
    );
    assert_eq!(dated.source, CapabilitySource::Builtin);
}

#[test]
fn relay_names_fall_back_to_the_longest_family_entry() {
    // A relay often serves a known model under a longer name.
    assert_eq!(
        builtin(Vendor::OpenAi, "gpt-4o-mini-high"),
        builtin(Vendor::OpenAi, "gpt-4o-mini")
    );
    assert_eq!(
        builtin(Vendor::OpenAi, "gpt-5.2-pro-2026"),
        builtin(Vendor::OpenAi, "gpt-5.2-pro")
    );
    assert_eq!(
        builtin(Vendor::Anthropic, "claude-opus-5-5-thinking"),
        builtin(Vendor::Anthropic, "claude-opus-5-5")
    );

    // The family must end at a word boundary, so one version never answers for another.
    assert_eq!(builtin(Vendor::OpenAi, "gpt-5.9"), None);
    assert_eq!(builtin(Vendor::OpenAi, "gpt-4omini"), None);

    // Entries never cross vendors.
    assert_eq!(builtin(Vendor::Anthropic, "gpt-4o-mini"), None);
    assert_eq!(builtin(Vendor::Google, "gpt-4o-mini"), None);
}

#[test]
fn resolution_prefers_override_then_self_check_then_builtin_then_default() {
    let store = CapabilityStore::new();

    let built_in = store.resolve(Vendor::OpenAi, "gpt-4o-mini");
    assert_eq!(built_in.source, CapabilitySource::Builtin);

    let mut checked = entry(64_000, 2_000);
    store.record_self_check("gpt-4o-mini", checked.clone());
    let after_check = store.resolve(Vendor::OpenAi, "gpt-4o-mini");
    checked.source = CapabilitySource::SelfCheck;
    assert_eq!(after_check, checked);

    checked.context_window = 1_000;
    store
        .set_override("gpt-4o-mini", checked.clone())
        .expect("set override");
    let overridden = store.resolve(Vendor::OpenAi, "gpt-4o-mini");
    assert_eq!(overridden.context_window, 1_000);
    assert_eq!(overridden.source, CapabilitySource::UserOverride);
}

#[test]
fn clearing_an_override_falls_back_to_the_next_level() {
    let store = CapabilityStore::new();
    assert!(!store.clear_override("gpt-4o-mini").expect("clear override"));

    store
        .set_override("gpt-4o-mini", entry(1_000, 1_000))
        .expect("set override");
    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-4o-mini").source,
        CapabilitySource::UserOverride
    );

    assert!(store.clear_override("gpt-4o-mini").expect("clear override"));
    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-4o-mini").source,
        CapabilitySource::Builtin
    );
    assert!(!store.clear_override("gpt-4o-mini").expect("clear override"));

    store.record_self_check("gpt-4o-mini", entry(2_000, 2_000));
    store
        .set_override("gpt-4o-mini", entry(1_000, 1_000))
        .expect("set override");
    assert!(store.clear_override("gpt-4o-mini").expect("clear override"));
    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-4o-mini").context_window,
        2_000
    );
}

#[test]
fn the_source_follows_where_the_value_came_from() {
    let store = CapabilityStore::new();

    // A caller cannot smuggle a wrong source in.
    store.record_self_check("m", entry(1, 1));
    assert_eq!(
        store.resolve(Vendor::OpenAi, "m").source,
        CapabilitySource::SelfCheck
    );
    store.set_override("m", entry(1, 1)).expect("set override");
    assert_eq!(
        store.resolve(Vendor::OpenAi, "m").source,
        CapabilitySource::UserOverride
    );
}

#[test]
fn stores_do_not_share_state() {
    let relay_a = CapabilityStore::new();
    let relay_b = CapabilityStore::new();

    relay_a.record_self_check("gpt-4o-mini", entry(32_000, 1_000));
    relay_a
        .set_override("gpt-5", entry(7_000, 700))
        .expect("set override");

    assert_eq!(
        relay_a
            .resolve(Vendor::OpenAi, "gpt-4o-mini")
            .context_window,
        32_000
    );
    assert_eq!(
        relay_b.resolve(Vendor::OpenAi, "gpt-4o-mini").source,
        CapabilitySource::Builtin
    );
    assert_eq!(
        relay_a.resolve(Vendor::OpenAi, "gpt-5").context_window,
        7_000
    );
    assert_eq!(
        relay_b.resolve(Vendor::OpenAi, "gpt-5").source,
        CapabilitySource::Builtin
    );
}

#[test]
fn every_vendor_resolves_through_the_same_code() {
    let store = CapabilityStore::new();
    for (vendor, model) in [
        (Vendor::Anthropic, "claude-opus-5-5"),
        (Vendor::OpenAi, "gpt-5"),
        (Vendor::Google, "gemini-4-carbon"),
        (Vendor::Xai, "grok-4.5"),
    ] {
        assert_eq!(
            store.resolve(vendor, model).source,
            CapabilitySource::Builtin,
            "{model}"
        );
        store.record_self_check(model, entry(5_000, 500));
        assert_eq!(
            store.resolve(vendor, model).source,
            CapabilitySource::SelfCheck,
            "{model}"
        );
    }
}

#[test]
fn a_snapshot_that_does_not_parse_yields_no_built_ins() {
    assert!(BuiltinTable::parse("{ not json").is_err());
    assert!(
        BuiltinTable::default()
            .lookup(Vendor::OpenAi, "gpt-4o-mini")
            .is_none()
    );
}

#[test]
fn entries_without_limits_are_dropped_and_duplicate_ids_are_an_error() {
    let dropped = parse(
        r#"{"vendors":{"openai":[
            {"id":"gpt-x","context_window":0,"max_output":10,"tools":false,"thinking":false,"prompt_cache":false,"image_input":false,"pdf_input":false},
            {"id":"gpt-y","context_window":10,"max_output":0,"tools":false,"thinking":false,"prompt_cache":false,"image_input":false,"pdf_input":false},
            {"id":"gpt-z","context_window":10,"max_output":10,"tools":false,"thinking":false,"prompt_cache":false,"image_input":false,"pdf_input":false}
        ]}}"#,
    );
    assert_eq!(dropped.lookup(Vendor::OpenAi, "gpt-x"), None);
    assert_eq!(dropped.lookup(Vendor::OpenAi, "gpt-y"), None);
    assert!(dropped.lookup(Vendor::OpenAi, "gpt-z").is_some());

    let duplicate = r#"{"vendors":{"openai":[
            {"id":"gpt-z","context_window":10,"max_output":10,"tools":false,"thinking":false,"prompt_cache":false,"image_input":false,"pdf_input":false},
            {"id":"gpt-z","context_window":20,"max_output":10,"tools":false,"thinking":false,"prompt_cache":false,"image_input":false,"pdf_input":false}
        ]}}"#;
    assert!(BuiltinTable::parse(duplicate).is_err());

    // An empty id would make its entry answer for every model.
    assert!(BuiltinTable::parse(
        r#"{"vendors":{"openai":[
            {"id":"","context_window":10,"max_output":10,"tools":false,"thinking":false,"prompt_cache":false,"image_input":false,"pdf_input":false}
        ]}}"#
    )
    .is_err());
}

#[test]
fn missing_or_null_snapshot_capabilities_use_defaults_without_losing_known_values() {
    let table = parse(
        r#"{"vendors":{"openai":[
            {"id":"gpt-unknown-flags","context_window":32,"max_output":8,
             "thinking":null,"prompt_cache":null,"image_input":true},
            {"id":"gpt-known-flags","context_window":64,"max_output":16,
             "tools":true,"thinking":true,"prompt_cache":true,"image_input":true,"pdf_input":true}
        ]}}"#,
    );

    let partial = table
        .lookup(Vendor::OpenAi, "gpt-unknown-flags")
        .expect("missing capabilities must not discard a model entry");
    assert_eq!(partial.context_window, 32);
    assert_eq!(partial.max_output, 8);
    assert!(!partial.tools);
    assert!(partial.streaming);
    assert!(!partial.thinking);
    assert!(partial.image_input);
    assert!(!partial.pdf_input);
    assert!(!partial.prompt_cache);

    let complete = table
        .lookup(Vendor::OpenAi, "gpt-known-flags")
        .expect("a neighboring entry must remain available");
    assert!(complete.tools);
    assert!(complete.streaming);
    assert!(complete.thinking);
    assert!(complete.image_input);
    assert!(complete.pdf_input);
    assert!(complete.prompt_cache);
}

#[test]
fn runtime_overrides_and_self_checks_match_only_the_exact_model_id() {
    let store = CapabilityStore::new();
    store
        .set_override("gpt-4o-mini", entry(9_999, 999))
        .expect("set override");
    store.record_self_check("gpt-5", entry(32_000, 3_200));

    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-4o-mini").source,
        CapabilitySource::UserOverride
    );
    assert!(!store.clear_override("GPT-4O-MINI").expect("clear override"));
    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-4o-mini").source,
        CapabilitySource::UserOverride,
        "clearing is bound to the exact model id"
    );
    assert_eq!(
        store.resolve(Vendor::OpenAi, "GPT-4O-MINI").source,
        CapabilitySource::Builtin,
        "case-insensitive matching applies only to built-in entries"
    );
    assert_eq!(
        store
            .resolve(Vendor::OpenAi, "gpt-4o-mini-high")
            .context_window,
        builtin(Vendor::OpenAi, "gpt-4o-mini-high")
            .expect("built-in relay variant resolves through the table")
            .context_window,
        "an override must not apply to a built-in variant"
    );
    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-5").context_window,
        32_000
    );
    assert_eq!(
        store.resolve(Vendor::OpenAi, "GPT-5").source,
        CapabilitySource::Builtin,
        "self-check state remains bound to the exact checked id"
    );
    assert_eq!(
        store.resolve(Vendor::OpenAi, "gpt-5.2").source,
        CapabilitySource::Builtin,
        "a self-check for the base model must not apply to a different model id"
    );
}
