//! Bounded model-facing view of the host's registered tools.

use serde_json::json;

use super::budget::TokenEstimator;
use crate::provider::ToolSpec;

/// The local-only discovery operation reserved by the host.
pub const SEARCH: &str = "tool_search";
const MAX_SCHEMA_TOKENS: u64 = 4_000;
const MAX_DESCRIPTION: usize = 1_024;
const MAX_MATCHES: usize = 5;
const COMMON: &[&str] = &[
    "list_dir",
    "read_file",
    "read_artifact",
    "move_files",
    "edit_file",
    "write_file",
    "run_command",
    "http_request",
    "web_read",
];

/// Shared by the advertised function and the registry's argument validator.
pub fn search_spec() -> ToolSpec {
    ToolSpec {
        name: SEARCH.into(),
        description: "Search the local tool catalog by name or keyword. Matching tools become available on the next step. This does not invoke them.".into(),
        schema: json!({
            "type":"object",
            "properties":{"query":{"type":"string","minLength":1,"maxLength":128}},
            "required":["query"],"additionalProperties":false
        }),
    }
}

/// A model-facing snapshot of the local, validated registry. No remote metadata is loaded.
pub struct Catalog {
    entries: Vec<(ToolSpec, u64)>,
    searchable: bool,
}

/// Search order is independent of the stable name order used for the provider.
pub struct Selection {
    pub tools: Vec<ToolSpec>,
    pub matches: Vec<String>,
}

fn bound(text: &mut String) {
    text.truncate(text.floor_char_boundary(MAX_DESCRIPTION));
}

impl Catalog {
    /// Count the schema JSON actually sent after bounding display descriptions.
    pub fn new(mut specs: Vec<ToolSpec>) -> Self {
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        let estimator = TokenEstimator::new();
        let mut total = 0u64;
        let entries = specs
            .into_iter()
            .map(|mut spec| {
                bound(&mut spec.description);
                if let Some(serde_json::Value::String(description)) =
                    spec.schema.get_mut("description")
                {
                    bound(description);
                }
                let cost = estimator.tool_schema_tokens(&spec);
                total = total.saturating_add(cost);
                (spec, cost)
            })
            .collect();
        Self {
            entries,
            searchable: total > MAX_SCHEMA_TOKENS,
        }
    }

    /// Small registries do not expose a search operation.
    pub fn searchable(&self) -> bool {
        self.searchable
    }

    /// Preserve recently discovered schemas when a search narrows or returns
    /// no hits. Give new matches priority and never exceed the original cap.
    pub(crate) fn select_recent(&self, queries: &[String]) -> Vec<ToolSpec> {
        let mut tools = self.select(queries.first().map(String::as_str)).tools;
        if self.searchable && queries.len() > 1 {
            let estimator = TokenEstimator::new();
            let mut used = tools
                .iter()
                .map(|s| estimator.tool_schema_tokens(s))
                .sum::<u64>();
            for query in &queries[1..] {
                for spec in self.select(Some(query)).tools {
                    if tools.iter().any(|known| known.name == spec.name) {
                        continue;
                    }
                    let cost = estimator.tool_schema_tokens(&spec);
                    if used + cost <= MAX_SCHEMA_TOKENS {
                        tools.push(spec);
                        used += cost;
                    }
                }
            }
            tools.sort_by(|a, b| a.name.cmp(&b.name));
        }
        tools
    }

    /// Select whole schemas, prioritizing an exact name over keyword matches.
    pub fn select(&self, query: Option<&str>) -> Selection {
        if !self.searchable {
            return Selection {
                tools: self.entries.iter().map(|(s, _)| s.clone()).collect(),
                matches: Vec::new(),
            };
        }
        let search = search_spec();
        let mut left = MAX_SCHEMA_TOKENS - TokenEstimator::new().tool_schema_tokens(&search);
        let mut tools = vec![search];
        let mut matches = Vec::new();
        if let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) {
            let term = query.to_lowercase();
            let mut hits = self
                .entries
                .iter()
                .filter(|(tool, _)| {
                    tool.name.contains(&term)
                        || tool.description.to_lowercase().contains(&term)
                        || tool
                            .schema
                            .get("description")
                            .and_then(|v| v.as_str())
                            .is_some_and(|d| d.to_lowercase().contains(&term))
                })
                .collect::<Vec<_>>();
            hits.sort_by_key(|(tool, _)| tool.name != term);
            for (tool, cost) in hits {
                if *cost <= left {
                    left -= *cost;
                    tools.push(tool.clone());
                    matches.push(tool.name.clone());
                    if matches.len() == MAX_MATCHES {
                        break;
                    }
                }
            }
        }
        for name in COMMON {
            if let Ok(index) = self
                .entries
                .binary_search_by(|(tool, _)| tool.name.as_str().cmp(name))
            {
                let (tool, cost) = &self.entries[index];
                if *cost <= left && !matches.contains(&tool.name) {
                    left -= *cost;
                    tools.push(tool.clone());
                }
            }
        }
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Selection { tools, matches }
    }
}

#[cfg(test)]
mod tests;
