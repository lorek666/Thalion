//! The model capability table every provider resolves through.
//!
//! A capability record comes from one of four places. A user override beats a
//! self-check, which beats the built-in table, which beats the conservative
//! default. The built-in table is data: a snapshot of models.dev, recorded
//! with its provenance in [`BUILTIN_SNAPSHOT`]. Self-check results and user
//! overrides belong to one endpoint and live in a [`CapabilityStore`], so the
//! same model name can resolve differently on two relays.
//!
//! Snapshot source: https://github.com/anomalyco/models.dev (MIT), read on
//! 2026-12-06; the exact shards are hashed inside the file. No code was taken
//! from that repository.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::Deserialize;
use thalion_core::provider::{CapabilitySource, ModelCapabilities};

/// The snapshot the built-in table is read from. Its `repository`,
/// `repository_head_at_fetch`, `fetched_at` and `shards` fields say where it
/// came from; `THIRD_PARTY_NOTICES.md` records the borrowing.
const BUILTIN_SNAPSHOT: &str = include_str!("registry/builtin_models.json");

/// The vendors whose models the built-in table lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Vendor {
    Anthropic,
    OpenAi,
    Google,
}

/// The capabilities of a model nobody knows: 128k context, 4k output, and
/// everything off but streaming.
pub(crate) fn conservative_default() -> ModelCapabilities {
    ModelCapabilities {
        context_window: 128_000,
        max_output: 4_096,
        tools: false,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        source: CapabilitySource::Default,
    }
}

/// The built-in capabilities of `model` as served by `vendor`, or `None` when
/// the table does not list it. The lookup ignores case. A name that extends a
/// listed id at a word boundary, the way a relay names a variant, resolves to
/// that entry.
pub(crate) fn builtin(vendor: Vendor, model: &str) -> Option<ModelCapabilities> {
    BUILTIN.lookup(vendor, model)
}

static BUILTIN: LazyLock<BuiltinTable> =
    LazyLock::new(|| BuiltinTable::parse(BUILTIN_SNAPSHOT).unwrap_or_default());

/// Self-check results and user overrides of one endpoint. Each provider
/// instance owns its own store.
#[derive(Default)]
pub(crate) struct CapabilityStore {
    self_checked: RwLock<HashMap<String, ModelCapabilities>>,
    overrides: RwLock<HashMap<String, ModelCapabilities>>,
}

impl CapabilityStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The capabilities of `model`: the user override, else the self-check
    /// result, else the built-in entry, else the conservative default.
    pub(crate) fn resolve(&self, vendor: Vendor, model: &str) -> ModelCapabilities {
        if let Some(found) = read(&self.overrides).get(model).cloned() {
            return found;
        }
        if let Some(found) = read(&self.self_checked).get(model).cloned() {
            return found;
        }
        builtin(vendor, model).unwrap_or_else(conservative_default)
    }

    /// Keep what the self-check measured for `model`.
    pub(crate) fn record_self_check(&self, model: &str, mut capabilities: ModelCapabilities) {
        capabilities.source = CapabilitySource::SelfCheck;
        write(&self.self_checked).insert(model.to_owned(), capabilities);
    }

    /// Keep what the user decided about `model`. It wins over every self-check.
    pub(crate) fn set_override(&self, model: &str, mut capabilities: ModelCapabilities) {
        capabilities.source = CapabilitySource::UserOverride;
        write(&self.overrides).insert(model.to_owned(), capabilities);
    }

    /// Forget the user override of `model`. Returns whether there was one.
    pub(crate) fn clear_override(&self, model: &str) -> bool {
        write(&self.overrides).remove(model).is_some()
    }
}

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct SnapshotError(String);

/// One model of the snapshot, with the fields of [`ModelCapabilities`] that
/// models.dev records.
#[derive(Deserialize)]
struct SnapshotEntry {
    id: String,
    context_window: u32,
    max_output: u32,
    #[serde(default, deserialize_with = "deserialize_conservative_capability")]
    tools: bool,
    #[serde(default, deserialize_with = "deserialize_conservative_capability")]
    thinking: bool,
    #[serde(default, deserialize_with = "deserialize_conservative_capability")]
    prompt_cache: bool,
    #[serde(default, deserialize_with = "deserialize_conservative_capability")]
    image_input: bool,
    #[serde(default, deserialize_with = "deserialize_conservative_capability")]
    pdf_input: bool,
}

fn deserialize_conservative_capability<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(false))
}

#[derive(Deserialize)]
struct Snapshot {
    vendors: HashMap<Vendor, Vec<SnapshotEntry>>,
}

/// The built-in table, built once from the snapshot.
#[derive(Default)]
struct BuiltinTable {
    exact: HashMap<(Vendor, String), ModelCapabilities>,
    /// The entries of each vendor, longest id first.
    families: HashMap<Vendor, Vec<(String, ModelCapabilities)>>,
}

impl BuiltinTable {
    fn parse(json: &str) -> Result<Self, SnapshotError> {
        let snapshot: Snapshot = serde_json::from_str(json)
            .map_err(|error| SnapshotError(format!("the model snapshot is not valid: {error}")))?;
        let mut table = Self::default();
        for (vendor, entries) in snapshot.vendors {
            for entry in entries {
                let id = entry.id.to_ascii_lowercase();
                // An empty id would answer for every model.
                if id.is_empty() {
                    return Err(SnapshotError(format!(
                        "a model of {vendor:?} has an empty id"
                    )));
                }
                // A model without a known limit cannot be budgeted; the
                // conservative default serves better.
                if entry.context_window == 0 || entry.max_output == 0 {
                    continue;
                }
                let capabilities = ModelCapabilities {
                    context_window: entry.context_window,
                    max_output: entry.max_output,
                    tools: entry.tools,
                    // models.dev records no streaming flag. Every model it
                    // lists answers a chat request over HTTP, so streaming
                    // stays on until a self-check measures the model.
                    streaming: true,
                    thinking: entry.thinking,
                    image_input: entry.image_input,
                    pdf_input: entry.pdf_input,
                    prompt_cache: entry.prompt_cache,
                    source: CapabilitySource::Builtin,
                };
                let key = (vendor, id.clone());
                if table.exact.insert(key, capabilities.clone()).is_some() {
                    return Err(SnapshotError(format!(
                        "{id} is listed twice for {vendor:?}"
                    )));
                }
                table
                    .families
                    .entry(vendor)
                    .or_default()
                    .push((id, capabilities));
            }
        }
        for family in table.families.values_mut() {
            family.sort_by(|left, right| {
                right
                    .0
                    .len()
                    .cmp(&left.0.len())
                    .then_with(|| left.0.cmp(&right.0))
            });
        }
        Ok(table)
    }

    fn lookup(&self, vendor: Vendor, model: &str) -> Option<ModelCapabilities> {
        let model = model.to_ascii_lowercase();
        if let Some(found) = self.exact.get(&(vendor, model.clone())) {
            return Some(found.clone());
        }
        let family = self.families.get(&vendor)?;
        family
            .iter()
            .find(|(id, _)| extends(&model, id))
            .map(|(_, capabilities)| capabilities.clone())
    }
}

/// Whether `model` is `id` followed by a separator. A digit, a letter or a dot
/// after the id starts a different model, so `gpt-5` never answers for `gpt-5.1`.
fn extends(model: &str, id: &str) -> bool {
    model.strip_prefix(id).is_some_and(|rest| {
        rest.chars()
            .next()
            .is_none_or(|next| !(next.is_alphanumeric() || next == '.'))
    })
}

#[cfg(test)]
mod tests;
