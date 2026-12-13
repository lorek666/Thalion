use super::*;
use serde_json::json;

fn item(name: &str, repetitions: usize) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: String::new(),
        schema: json!({"type":"object","properties":{"tag":{"type":"string","enum":[" x".repeat(repetitions)]}},"additionalProperties":false}),
    }
}

fn names(specs: &[ToolSpec]) -> Vec<&str> {
    specs.iter().map(|spec| spec.name.as_str()).collect()
}

fn cost(specs: &[ToolSpec]) -> u64 {
    specs
        .iter()
        .map(|spec| TokenEstimator::new().tool_schema_tokens(spec))
        .sum()
}

#[test]
fn search_only_appears_above_the_exact_schema_limit() {
    let base = item("list_dir", 0);
    let small = item("planner__events", 1);
    let n = 4001 - cost(&[base.clone(), small]) as usize;
    let exact = vec![base.clone(), item("planner__events", n)];
    assert_eq!(cost(&exact), 4000);
    assert_eq!(Catalog::new(exact.clone()).select(None).tools, exact);
    let above = vec![item("planner__events", n + 1), base];
    assert_eq!(cost(&above), 4001);
    let initial = Catalog::new(above).select(None);
    assert_eq!(names(&initial.tools), ["list_dir", "tool_search"]);
    assert!(initial.matches.is_empty());
}

#[test]
fn search_ranks_exact_names_and_never_truncates_arguments_or_crosses_budget() {
    let mut specs: Vec<_> = (0..50)
        .rev()
        .map(|i| item(&format!("alpha__events_{i:02}"), 120))
        .collect();
    let exact = item("events", 175);
    specs.extend([
        exact.clone(),
        item("list_dir", 0),
        item("huge__report", 4050),
    ]);
    let catalog = Catalog::new(specs);
    let selected = catalog.select(Some(" EVENTS "));
    assert_eq!(
        selected.matches,
        [
            "events",
            "alpha__events_00",
            "alpha__events_01",
            "alpha__events_02",
            "alpha__events_03"
        ]
    );
    assert!(selected.tools.contains(&exact));
    assert!(names(&selected.tools).windows(2).all(|p| p[0] < p[1]));
    assert!(cost(&selected.tools) <= 4000);
    assert_eq!(selected.tools, catalog.select(Some("events")).tools);
    for query in [None, Some(" "), Some("huge__report"), Some("unknown")] {
        let empty = catalog.select(query);
        assert!(empty.matches.is_empty());
        assert_eq!(names(&empty.tools), ["list_dir", "tool_search"]);
    }
}

#[test]
fn descriptions_are_bounded_at_utf8_boundaries_before_matching() {
    let mut entry = item("planner__schedule", 1);
    entry.description = "家".repeat(342);
    entry.schema["description"] = json!(format!("calendar {}unseen", "蓝".repeat(350)));
    let catalog = Catalog::new(vec![entry, item("other__huge", 5000)]);
    let selected = catalog.select(Some("calendar"));
    assert_eq!(selected.matches, ["planner__schedule"]);
    let entry = selected
        .tools
        .iter()
        .find(|s| s.name == "planner__schedule")
        .unwrap();
    assert_eq!(entry.description, "家".repeat(341));
    assert!(entry.schema["description"].as_str().unwrap().len() <= 1024);
    assert!(catalog.select(Some("unseen")).matches.is_empty());
}

#[test]
fn narrowing_or_missing_queries_keep_the_same_cached_catalog_within_budget() {
    let catalog = Catalog::new(vec![
        item("alpha__read", 500),
        item("alpha__list", 500),
        item("other__large", 3650),
    ]);
    let first = catalog.select_recent(&["alpha".into()]);
    assert_eq!(
        first,
        catalog.select_recent(&["alpha__read".into(), "alpha".into()])
    );
    assert_eq!(
        first,
        catalog.select_recent(&["absent".into(), "alpha".into()])
    );
    let changed = catalog.select_recent(&["other__large".into(), "alpha".into()]);
    assert!(cost(&changed) <= 4000);
    assert!(names(&changed).contains(&"other__large"));
}
