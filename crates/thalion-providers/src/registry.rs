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
//! 2026-12-07; the exact shards are hashed inside the file. No code was taken
//! from that repository.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::Deserialize;
use thalion_core::provider::{CapabilitySource, ModelCapabilities, Provider, SelfCheckReport};
use thalion_core::store::{
    CapabilityCheckLock, CapabilityPersistence, SelfCheckRecord, StoreError,
};
use time::OffsetDateTime;

use crate::selfcheck;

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
    Xai,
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
        price_step: None,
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

/// The built-in capabilities of `model` from any vendor, as used by
/// OpenAI-compatible relays that can expose models from multiple providers.
pub(crate) fn builtin_compatible(model: &str) -> Option<ModelCapabilities> {
    BUILTIN.lookup_any(model)
}

static BUILTIN: LazyLock<BuiltinTable> =
    LazyLock::new(|| BuiltinTable::parse(BUILTIN_SNAPSHOT).unwrap_or_default());

/// Self-check results and user overrides of one endpoint.
#[derive(Default)]
pub(crate) struct CapabilityStore {
    self_checked: RwLock<HashMap<String, ModelCapabilities>>,
    overrides: RwLock<HashMap<String, ModelCapabilities>>,
    durable: Option<Durable>,
}

struct Durable {
    data: CapabilityPersistence,
    now: Box<dyn Fn() -> OffsetDateTime + Send + Sync>,
}

enum ProbeSlot {
    Cached(SelfCheckRecord),
    Locked(CapabilityCheckLock),
}

impl Durable {
    async fn next_probe(&self, model: &str, force: bool) -> Result<ProbeSlot, StoreError> {
        if !force && let Some(record) = self.fresh(model)? {
            return Ok(ProbeSlot::Cached(record));
        }
        let guard = self.data.lock_check(model).await?;
        if !force && let Some(record) = self.fresh(model)? {
            return Ok(ProbeSlot::Cached(record));
        }
        Ok(ProbeSlot::Locked(guard))
    }

    fn fresh(&self, model: &str) -> Result<Option<SelfCheckRecord>, StoreError> {
        Ok(self
            .data
            .read_check(model)?
            .filter(|record| record.is_fresh((self.now)())))
    }
}

impl CapabilityStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn persisted(
        home: &Path,
        endpoint: &str,
        now: impl Fn() -> OffsetDateTime + Send + Sync + 'static,
    ) -> Result<Self, StoreError> {
        let data = CapabilityPersistence::open(home, endpoint)?;
        let overrides = data.load_overrides()?.into_iter().collect();
        Ok(Self {
            overrides: RwLock::new(overrides),
            durable: Some(Durable {
                data,
                now: Box::new(now),
            }),
            ..Self::default()
        })
    }

    /// The user override, else the unexpired self-check, builtin or default.
    pub(crate) fn resolve(&self, vendor: Vendor, model: &str) -> ModelCapabilities {
        self.resolve_with(
            model,
            builtin(vendor, model).unwrap_or_else(conservative_default),
        )
    }

    /// Resolve an OpenAI-compatible relay model by name across all built-ins.
    pub(crate) fn resolve_compatible(&self, model: &str) -> ModelCapabilities {
        self.resolve_with(
            model,
            builtin(Vendor::OpenAi, model)
                .or_else(|| builtin_compatible(model))
                .unwrap_or_else(conservative_default),
        )
    }

    fn resolve_with(&self, model: &str, baseline: ModelCapabilities) -> ModelCapabilities {
        let key = CapabilityPersistence::model_key(model);
        if let Some(found) = read(&self.overrides).get(&key).cloned() {
            return found;
        }
        if let Some(durable) = &self.durable {
            if let Ok(Some(record)) = durable.fresh(model) {
                return selfcheck::apply_results(baseline, &selfcheck::cached_report(record).items);
            }
        } else if let Some(found) = read(&self.self_checked).get(model).cloned() {
            return found;
        }
        baseline
    }

    /// Cache hits don't probe. On a miss (or explicit retest), recheck after
    /// taking the per-key lock so a concurrent connection need not measure twice.
    pub(crate) async fn check(
        &self,
        provider: &dyn Provider,
        model: &str,
        baseline: ModelCapabilities,
        force: bool,
    ) -> (SelfCheckReport, Result<bool, StoreError>) {
        let Some(durable) = &self.durable else {
            let (report, _) = selfcheck::measure(provider, model).await;
            self.record_self_check(model, selfcheck::apply_results(baseline, &report.items));
            return (report, Ok(false));
        };

        let _guard = match durable.next_probe(model, force).await {
            Ok(ProbeSlot::Cached(record)) => return (selfcheck::cached_report(record), Ok(true)),
            Ok(ProbeSlot::Locked(guard)) => guard,
            Err(error) => return (selfcheck::unavailable_report(), Err(error)),
        };
        let (report, settled) = selfcheck::measure(provider, model).await;
        let persisted = settled
            .map(|flags| {
                durable
                    .data
                    .write_check(model, selfcheck::record_at(flags, (durable.now)()))
            })
            .transpose()
            .map(|updated| updated.is_some());
        (report, persisted)
    }

    /// In-memory behavior for provider tests and callers without persistence.
    pub(crate) fn record_self_check(&self, model: &str, mut capabilities: ModelCapabilities) {
        capabilities.price_step = builtin_compatible(model)
            .and_then(|builtin| builtin.price_step)
            .or_else(|| {
                read(&self.self_checked)
                    .get(model)
                    .and_then(|existing| existing.price_step)
            });
        capabilities.source = CapabilitySource::SelfCheck;
        write(&self.self_checked).insert(model.to_owned(), capabilities);
    }

    /// Keep the user override only after a successful durable write.
    pub(crate) fn set_override(
        &self,
        model: &str,
        mut capabilities: ModelCapabilities,
    ) -> Result<(), StoreError> {
        capabilities.source = CapabilitySource::UserOverride;
        let mut overrides = write(&self.overrides);
        if let Some(durable) = &self.durable {
            durable
                .data
                .write_override(model, Some(capabilities.clone()))?;
        }
        overrides.insert(CapabilityPersistence::model_key(model), capabilities);
        Ok(())
    }

    /// Remove the override on disk before changing the current view.
    pub(crate) fn clear_override(&self, model: &str) -> Result<bool, StoreError> {
        let mut overrides = write(&self.overrides);
        let saved = if let Some(durable) = &self.durable {
            durable.data.write_override(model, None)?
        } else {
            false
        };
        Ok(overrides
            .remove(&CapabilityPersistence::model_key(model))
            .is_some()
            || saved)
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
    #[serde(default)]
    input_limit: Option<u32>,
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
    #[serde(default)]
    cost: Option<SnapshotCost>,
}

#[derive(Deserialize)]
struct SnapshotCost {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    tiers: Vec<SnapshotPriceTier>,
    #[serde(default)]
    text: Option<SnapshotTextCost>,
}

impl SnapshotCost {
    fn price_step(&self) -> Option<u32> {
        let mut candidates = Vec::new();

        if let Some(input) = self.text.as_ref().and_then(|text| text.input.as_ref())
            && let Some(base_price) = input.price
        {
            for override_price in &input.overrides {
                let context = override_price
                    .when
                    .as_ref()
                    .and_then(|when| when.context.as_ref());
                let step = context.and_then(|context| context.gt.or(context.gte));
                if let (Some(price), Some(step)) = (override_price.price, step)
                    && price > base_price
                {
                    candidates.push(step);
                }
            }
        }

        if let Some(base_price) = self.input {
            for tier in &self.tiers {
                let tier_type = tier.tier.as_ref().and_then(|tier| tier.r#type.as_deref());
                let size = tier.tier.as_ref().and_then(|tier| tier.size);
                if tier_type.is_none_or(|tier_type| tier_type == "context")
                    && let (Some(price), Some(size)) = (tier.input, size)
                    && price > base_price
                {
                    candidates.push(size);
                }
            }
        }

        candidates.into_iter().min()
    }
}

#[derive(Deserialize)]
struct SnapshotTextCost {
    #[serde(default)]
    input: Option<SnapshotInputCost>,
}

#[derive(Deserialize)]
struct SnapshotInputCost {
    #[serde(default)]
    price: Option<f64>,
    #[serde(default)]
    overrides: Vec<SnapshotInputOverride>,
}

#[derive(Deserialize)]
struct SnapshotInputOverride {
    #[serde(default)]
    when: Option<SnapshotInputCondition>,
    #[serde(default)]
    price: Option<f64>,
}

#[derive(Deserialize)]
struct SnapshotInputCondition {
    #[serde(default)]
    context: Option<SnapshotContextCondition>,
}

#[derive(Deserialize)]
struct SnapshotContextCondition {
    #[serde(default)]
    gt: Option<u32>,
    #[serde(default)]
    gte: Option<u32>,
}

#[derive(Deserialize)]
struct SnapshotPriceTier {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    tier: Option<SnapshotTierCondition>,
}

#[derive(Deserialize)]
struct SnapshotTierCondition {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    size: Option<u32>,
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
    exact_by_name: HashMap<String, ModelCapabilities>,
    /// The entries of each vendor, longest id first.
    families: HashMap<Vendor, Vec<(String, ModelCapabilities)>>,
    /// The entries of all vendors, longest id first.
    families_any: Vec<(String, ModelCapabilities)>,
}

impl BuiltinTable {
    fn parse(json: &str) -> Result<Self, SnapshotError> {
        let snapshot: Snapshot = serde_json::from_str(json)
            .map_err(|error| SnapshotError(format!("the model snapshot is not valid: {error}")))?;
        let mut table = Self::default();
        let mut owners = HashMap::new();
        for (vendor, entries) in snapshot.vendors {
            for entry in entries {
                let id = entry.id.to_ascii_lowercase();
                // An empty id would answer for every model.
                if id.is_empty() {
                    return Err(SnapshotError(format!(
                        "a model of {vendor:?} has an empty id"
                    )));
                }
                if let Some(owner) = owners.insert(id.clone(), vendor) {
                    return Err(SnapshotError(format!(
                        "{id} is listed for both {owner:?} and {vendor:?}"
                    )));
                }
                // A model without a known limit cannot be budgeted; the
                // conservative default serves better.
                let context_window = entry.input_limit.unwrap_or(entry.context_window);
                if context_window == 0 || entry.max_output == 0 {
                    continue;
                }
                let capabilities = ModelCapabilities {
                    context_window,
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
                    price_step: entry.cost.as_ref().and_then(SnapshotCost::price_step),
                    source: CapabilitySource::Builtin,
                };
                let key = (vendor, id.clone());
                table.exact.insert(key, capabilities.clone());
                table.exact_by_name.insert(id.clone(), capabilities.clone());
                table
                    .families
                    .entry(vendor)
                    .or_default()
                    .push((id.clone(), capabilities.clone()));
                table.families_any.push((id, capabilities));
            }
        }
        for family in table.families.values_mut() {
            sort_families(family);
        }
        sort_families(&mut table.families_any);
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

    fn lookup_any(&self, model: &str) -> Option<ModelCapabilities> {
        let model = model.to_ascii_lowercase();
        if let Some(found) = self.exact_by_name.get(&model) {
            return Some(found.clone());
        }
        self.families_any
            .iter()
            .find(|(id, _)| extends(&model, id))
            .map(|(_, capabilities)| capabilities.clone())
    }
}

fn sort_families(family: &mut [(String, ModelCapabilities)]) {
    family.sort_by(|left, right| {
        right
            .0
            .len()
            .cmp(&left.0.len())
            .then_with(|| left.0.cmp(&right.0))
    });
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
