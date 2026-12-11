//! Provider-neutral catalog of models RimZ knows, with display tiers, effort authority,
//! fast support, and provider-switch queries.
//!
//! Built strictly from already-loaded configuration and optional read-only provider catalog
//! caches (no network calls, no process spawns, no locks). Safe to build on a worker thread.

use std::collections::BTreeMap;

use crate::RuntimePaths;
use crate::config::tiers::{ModelTier, TierConfig};
use crate::config::{MachineConfig, ProfilesConfig};
use crate::ids::{AgentKind, LoginKey};

use super::capabilities::CachedModelCatalog;
use super::definition::{FastSwitch, StaticPresetMatcher};
use super::registry::{Runtime, all_definitions, spec_by_kind};
use super::tools::{find_definition_model, split_variant, strip_variants};

const USUAL_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// How an entry received its [`ModelEntry::display_tier`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayTierSource {
    /// Entry sits in a `[tiers]` routing row.
    Routing,
    /// Built-in display assignment from adapter metadata or a default `[tiers]` row.
    BuiltinDisplay,
    /// User override from `[tiers.display]`.
    ConfigDisplay,
    /// Inherited from a base model by a trailing `[...]` variant spelling (such as `opus[1m]`).
    Inherited,
}

/// How RimZ knows the effort levels for a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortAuthority {
    /// The level list is known, either from an adapter value list RimZ checks at launch or
    /// from the provider's cached account catalog.
    Authoritative,
    /// RimZ has no closed level list available offline (passes the level through, or validates
    /// against a live provider at launch) and supplies the usual five levels (`low` through `max`).
    Unchecked,
    /// The model or provider accepts no effort setting.
    None,
}

/// Effort metadata for one model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEffort {
    pub status: EffortAuthority,
    /// Ascending levels; the usual five (`low` through `max`) when `status` is
    /// [`EffortAuthority::Unchecked`], empty when [`EffortAuthority::None`].
    pub levels: Vec<String>,
    /// Model's own default effort before profile and harness-base overrides.
    pub default: Option<String>,
    /// What `max` launches as when the provider's checked list lacks `max` and lowers it.
    pub max_runs_as: Option<String>,
    /// Whether RimZ forwards effort strings outside [`Self::levels`] straight to the provider
    /// without clamping or dropping them (true when [`Self::levels`] comes from a cached provider
    /// catalog, or is narrowed by a per-model ceiling under a wider launch-enforced `ValueFlag`
    /// list), so an unlisted level may be refused at runtime.
    pub unlisted_levels_pass_through: bool,
}

/// Where a catalog entry originated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSource {
    Builtin,
    TiersConfig,
    AliasPin,
    Profile,
    ProviderCatalog,
    /// Synthesized by [`ModelCatalog::describe`] for a spelling the catalog does not list.
    Unlisted,
}

/// One model known to RimZ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    pub name: String,
    pub id: Option<String>,
    pub provider: Option<String>,
    pub display_tier: Option<ModelTier>,
    pub tier_source: Option<DisplayTierSource>,
    pub routing_tier: Option<ModelTier>,
    /// Every other spelling that selects this model at launch. An id a pin or the account
    /// catalog moved the entry off is not one.
    pub aliases: Vec<String>,
    pub effort: ModelEffort,
    /// Whether the model's provider supports RimZ's fast launch switch.
    pub fast: bool,
    pub source: ModelSource,
}

/// A `[tiers.display]` key whose model also sits in a `[tiers]` routing row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowedDisplayTier {
    pub model: String,
    pub display_tier: ModelTier,
    pub routing_tier: ModelTier,
}

/// Read-only snapshot of every model RimZ knows, ordered for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCatalog {
    entries: Vec<ModelEntry>,
    shadowed_display: Vec<ShadowedDisplayTier>,
    cached_catalogs: BTreeMap<String, CachedModelCatalog>,
    model_pins: BTreeMap<AgentKind, BTreeMap<String, String>>,
}

impl ModelCatalog {
    /// Build the catalog from a loaded machine config, runtime paths, and per-provider login
    /// lookup for read-only cached provider catalogs.
    pub fn build(
        config: &MachineConfig,
        paths: &RuntimePaths,
        login_for: impl Fn(&str) -> Option<LoginKey>,
    ) -> Self {
        let mut cached_catalogs = BTreeMap::new();
        for definition in all_definitions() {
            let kind = definition.spec().kind;
            if let Some(login) = login_for(kind)
                && let Some(cached) = definition.cached_model_catalog(paths, &login)
            {
                cached_catalogs.insert(kind.to_owned(), cached);
            }
        }

        let model_pins = config.models.clone();
        let default_routing_tiers: BTreeMap<String, ModelTier> = TierConfig::default()
            .entries(ModelTier::Intern)
            .map(|(tier, _, model)| (model.to_owned(), tier))
            .collect();

        let mut work = Vec::new();
        collect_builtins(&default_routing_tiers, &mut work);
        apply_cached_targets(&cached_catalogs, &mut work);
        collect_routing_entries(&config.tiers, &mut work);
        collect_model_pins(&model_pins, &mut work);
        collect_profile_models(
            &[&config.agents.profiles, &config.subagents.profiles],
            &mut work,
        );
        collect_cached_catalog_entries(&cached_catalogs, &mut work);

        let shadowed_display = resolve_display_tiers(&config.tiers, &mut work);
        let entries = finalize_and_sort(work, &cached_catalogs, &model_pins);

        Self {
            entries,
            shadowed_display,
            cached_catalogs,
            model_pins,
        }
    }

    pub fn entries(&self) -> &[ModelEntry] {
        &self.entries
    }

    pub fn shadowed_display(&self) -> &[ShadowedDisplayTier] {
        &self.shadowed_display
    }

    /// Look up a listed entry by name, provider model id, or alias.
    pub fn entry_for(&self, spelling: &str) -> Option<&ModelEntry> {
        find_model_index(&self.entries, spelling, |_| true).map(|idx| &self.entries[idx])
    }

    /// Describe any model spelling, listed in the catalog or unlisted.
    ///
    /// Returns the listed entry cloned when present; otherwise synthesizes an entry with
    /// `source: ModelSource::Unlisted` and no id, routing tier, or aliases.
    pub fn describe(&self, spelling: &str) -> ModelEntry {
        if let Some(entry) = self.entry_for(spelling) {
            return entry.clone();
        }
        let mut candidate = spelling;
        let base_entry = loop {
            let Some((base, _)) = split_variant(candidate) else {
                break None;
            };
            if let Some(entry) = self.entry_for(base) {
                break Some(entry);
            }
            candidate = base;
        };
        let (provider, display_tier, tier_source, effort, fast) =
            if let Some(base_entry) = base_entry {
                (
                    base_entry.provider.clone(),
                    base_entry.display_tier,
                    base_entry
                        .display_tier
                        .map(|_| DisplayTierSource::Inherited),
                    base_entry.effort.clone(),
                    base_entry.fast,
                )
            } else {
                let provider = super::definition_model_kind(spelling).map(str::to_owned);
                let effort = effort_for_model(
                    provider.as_deref(),
                    candidate,
                    None,
                    &self.cached_catalogs,
                    &self.model_pins,
                );
                let fast = fast_for_provider(provider.as_deref());
                (provider, None, None, effort, fast)
            };
        ModelEntry {
            name: spelling.to_owned(),
            id: None,
            provider,
            display_tier,
            tier_source,
            routing_tier: None,
            aliases: Vec::new(),
            effort,
            fast,
            source: ModelSource::Unlisted,
        }
    }

    /// When running `model` on `runtime` moves the launch to another provider, returns the
    /// provider kind it moves to; returns `None` when `runtime` keeps `model`.
    pub fn switches_provider(runtime: Runtime, model: &str) -> Option<&'static str> {
        (!runtime.runs_model(model))
            .then(|| super::definition_model_kind(model))
            .flatten()
    }

    /// Effort metadata for `model` running on `kind`, reading only `kind`'s cached provider
    /// catalog (when `runtime` and `login` are supplied) and `config.models` pins.
    pub fn effort_for(
        config: &MachineConfig,
        runtime: Option<&RuntimePaths>,
        login: Option<&LoginKey>,
        kind: &str,
        model: &str,
    ) -> ModelEffort {
        let mut cached_catalogs = BTreeMap::new();
        if let (Some(runtime), Some(login)) = (runtime, login)
            && let Some(definition) = super::registry::find_definition(kind)
            && let Some(cached) = definition.cached_model_catalog(runtime, login)
        {
            cached_catalogs.insert(kind.to_owned(), cached);
        }
        effort_for_model(
            Some(kind),
            strip_variants(model),
            None,
            &cached_catalogs,
            &config.models,
        )
    }
}

trait NamedModel {
    fn model_name(&self) -> &str;
    fn model_id(&self) -> Option<&str>;
    fn model_aliases(&self) -> &[String];

    fn match_rank(&self, spelling: &str) -> Option<u8> {
        if self.model_name() == spelling {
            Some(0)
        } else if self.model_id() == Some(spelling) {
            Some(1)
        } else if self.model_aliases().iter().any(|alias| alias == spelling) {
            Some(2)
        } else {
            None
        }
    }
}

impl NamedModel for ModelEntry {
    fn model_name(&self) -> &str {
        &self.name
    }

    fn model_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    fn model_aliases(&self) -> &[String] {
        &self.aliases
    }
}

struct WorkEntry {
    name: String,
    id: Option<String>,
    provider: Option<String>,
    display_tier: Option<ModelTier>,
    tier_source: Option<DisplayTierSource>,
    routing_tier: Option<ModelTier>,
    routing_index: Option<usize>,
    builtin_display_tier: Option<ModelTier>,
    adapter_order: usize,
    aliases: Vec<String>,
    source: ModelSource,
}

impl WorkEntry {
    fn new(name: String, provider: Option<String>, source: ModelSource) -> Self {
        Self {
            name,
            id: None,
            provider,
            display_tier: None,
            tier_source: None,
            routing_tier: None,
            routing_index: None,
            builtin_display_tier: None,
            adapter_order: usize::MAX,
            aliases: Vec::new(),
            source,
        }
    }

    fn push_alias(&mut self, alias: &str) {
        if alias != self.name && !self.aliases.iter().any(|existing| existing == alias) {
            self.aliases.push(alias.to_owned());
        }
    }

    /// Point the entry at `id`. The id it replaces stops being an alias: launch runs that
    /// spelling as written, so it now selects a different model than this entry.
    fn retarget(&mut self, id: &str) {
        if let Some(replaced) = self.id.take() {
            self.aliases.retain(|alias| *alias != replaced);
        }
        self.push_alias(id);
        self.id = Some(id.to_owned());
    }
}

impl NamedModel for WorkEntry {
    fn model_name(&self) -> &str {
        &self.name
    }

    fn model_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    fn model_aliases(&self) -> &[String] {
        &self.aliases
    }
}

/// Match `spelling` against `entries` with precedence name -> id -> alias, filtered by
/// `predicate`. Ties break by earliest entry.
fn find_model_index<T: NamedModel>(
    entries: &[T],
    spelling: &str,
    predicate: impl Fn(&T) -> bool,
) -> Option<usize> {
    let mut best: Option<(u8, usize)> = None;
    for (idx, entry) in entries.iter().enumerate() {
        if !predicate(entry) {
            continue;
        }
        let Some(rank) = entry.match_rank(spelling) else {
            continue;
        };
        if rank == 0 {
            return Some(idx);
        }
        if best.is_none_or(|(best_rank, _)| rank < best_rank) {
            best = Some((rank, idx));
        }
    }
    best.map(|(_, idx)| idx)
}

fn spelling_is_provider_id(kind: &str, spelling: &str) -> bool {
    spec_by_kind(kind).is_some_and(|spec| {
        spec.launch
            .definitions
            .prefixes
            .iter()
            .any(|prefix| spelling.starts_with(prefix))
    })
}

fn inferred_id(provider: Option<&str>, spelling: &str) -> Option<String> {
    provider
        .is_some_and(|kind| spelling_is_provider_id(kind, spelling))
        .then(|| spelling.to_owned())
}

fn collect_builtins(
    default_routing_tiers: &BTreeMap<String, ModelTier>,
    work: &mut Vec<WorkEntry>,
) {
    for definition in all_definitions() {
        let spec = definition.spec();
        let kind = spec.kind;
        for (adapter_order, model) in spec.launch.definitions.models.iter().enumerate() {
            let has_id = model.id != model.name || spelling_is_provider_id(kind, model.id);
            let mut entry = WorkEntry::new(
                model.name.to_owned(),
                Some(kind.to_owned()),
                ModelSource::Builtin,
            );
            entry.id = has_id.then(|| model.id.to_owned());
            entry.builtin_display_tier = model
                .display_tier
                .or_else(|| default_routing_tiers.get(model.name).copied());
            entry.adapter_order = adapter_order;
            entry.push_alias(model.id);
            work.push(entry);
        }
    }
}

fn apply_cached_targets(
    cached_catalogs: &BTreeMap<String, CachedModelCatalog>,
    work: &mut [WorkEntry],
) {
    for (kind, cached) in cached_catalogs {
        for (alias, target_id) in &cached.targets {
            if let Some(idx) = find_model_index(work, alias, |entry| {
                entry.provider.as_deref() == Some(kind.as_str())
            }) {
                work[idx].retarget(target_id);
            }
        }
    }
}

fn infer_provider_with_variant(work: &[WorkEntry], spelling: &str) -> Option<String> {
    if let Some(kind) = super::definition_model_kind(spelling) {
        return Some(kind.to_owned());
    }
    let mut candidate = spelling;
    while let Some((base, _)) = split_variant(candidate) {
        if let Some(idx) = find_model_index(work, base, |_| true) {
            return work[idx].provider.clone();
        }
        candidate = base;
    }
    None
}

fn collect_routing_entries(tiers: &TierConfig, work: &mut Vec<WorkEntry>) {
    for (index, (tier, inferred_kind, model)) in tiers.entries(ModelTier::Intern).enumerate() {
        // A row is its own spelling: routing hands launch the text as written, so an alias and
        // the id behind it are separate entries with separate tiers.
        if let Some(existing) = work.iter().position(|entry| entry.name == model) {
            if work[existing].routing_tier.is_none() {
                work[existing].routing_tier = Some(tier);
                work[existing].routing_index = Some(index);
            }
            continue;
        }
        let provider = inferred_kind
            .map(str::to_owned)
            .or_else(|| infer_provider_with_variant(work, model));
        let id = inferred_id(provider.as_deref(), model);
        let mut entry = WorkEntry::new(model.to_owned(), provider, ModelSource::TiersConfig);
        entry.id = id;
        entry.routing_tier = Some(tier);
        entry.routing_index = Some(index);
        work.push(entry);
    }
}

fn collect_model_pins(
    model_pins: &BTreeMap<AgentKind, BTreeMap<String, String>>,
    work: &mut Vec<WorkEntry>,
) {
    for (kind, pins) in model_pins {
        for (alias, pinned_id) in pins {
            if let Some(idx) = find_model_index(work, alias, |entry| {
                entry.provider.as_deref() == Some(kind.as_str()) || entry.provider.is_none()
            }) {
                if work[idx].provider.is_none() {
                    work[idx].provider = Some(kind.as_str().to_owned());
                }
                work[idx].retarget(pinned_id);
                continue;
            }
            let mut entry = WorkEntry::new(
                alias.clone(),
                Some(kind.as_str().to_owned()),
                ModelSource::AliasPin,
            );
            entry.retarget(pinned_id);
            work.push(entry);
        }
    }
}

fn collect_profile_models(profiles: &[&ProfilesConfig], work: &mut Vec<WorkEntry>) {
    for table in profiles {
        for (_, _, profile) in table.doorway() {
            if profile.model_tier.is_some() {
                continue;
            }
            let Some(model) = profile.model.as_deref() else {
                continue;
            };
            let fallback_provider = (!profile.agent.is_empty()).then(|| profile.agent.clone());
            if let Some(existing) = find_model_index(work, model, |_| true) {
                if work[existing].provider.is_none() {
                    work[existing].provider = fallback_provider;
                }
                continue;
            }
            let provider = infer_provider_with_variant(work, model).or(fallback_provider);
            let id = inferred_id(provider.as_deref(), model);
            let mut entry = WorkEntry::new(model.to_owned(), provider, ModelSource::Profile);
            entry.id = id;
            work.push(entry);
        }
    }
}

fn collect_cached_catalog_entries(
    cached_catalogs: &BTreeMap<String, CachedModelCatalog>,
    work: &mut Vec<WorkEntry>,
) {
    for (kind, cached) in cached_catalogs {
        let after_adapter_table =
            spec_by_kind(kind).map_or(0, |spec| spec.launch.definitions.models.len());
        for (position, cached_entry) in cached.entries.iter().enumerate() {
            if cached_entry.hidden {
                continue;
            }
            if let Some(existing) = find_model_index(work, &cached_entry.id, |_| true) {
                if work[existing].provider.is_none() {
                    work[existing].provider = Some(kind.clone());
                    work[existing].id = Some(cached_entry.id.clone());
                }
                continue;
            }
            let mut entry = WorkEntry::new(
                cached_entry.id.clone(),
                Some(kind.clone()),
                ModelSource::ProviderCatalog,
            );
            entry.id = Some(cached_entry.id.clone());
            entry.adapter_order = after_adapter_table + position;
            work.push(entry);
        }
    }
}

fn resolve_display_tiers(
    tiers: &TierConfig,
    work: &mut Vec<WorkEntry>,
) -> Vec<ShadowedDisplayTier> {
    for entry in work.iter_mut() {
        if let Some(routing_tier) = entry.routing_tier {
            entry.display_tier = Some(routing_tier);
            entry.tier_source = Some(DisplayTierSource::Routing);
        }
    }

    let mut shadowed = Vec::new();
    for (model, &display_tier) in tiers.display() {
        if let Some(existing) = find_model_index(work, model, |_| true) {
            if let Some(routing_tier) = work[existing].routing_tier {
                shadowed.push(ShadowedDisplayTier {
                    model: model.clone(),
                    display_tier,
                    routing_tier,
                });
            } else {
                work[existing].display_tier = Some(display_tier);
                work[existing].tier_source = Some(DisplayTierSource::ConfigDisplay);
            }
            continue;
        }
        let provider = infer_provider_with_variant(work, model);
        let id = inferred_id(provider.as_deref(), model);
        let mut entry = WorkEntry::new(model.clone(), provider, ModelSource::TiersConfig);
        entry.id = id;
        entry.display_tier = Some(display_tier);
        entry.tier_source = Some(DisplayTierSource::ConfigDisplay);
        work.push(entry);
    }

    for entry in work.iter_mut() {
        if entry.display_tier.is_none()
            && let Some(tier) = entry.builtin_display_tier
        {
            entry.display_tier = Some(tier);
            entry.tier_source = Some(DisplayTierSource::BuiltinDisplay);
        }
    }

    let inherited: Vec<(usize, ModelTier)> = work
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.display_tier.is_none())
        .filter_map(|(idx, entry)| {
            let mut candidate = entry.name.as_str();
            while let Some((base, _)) = split_variant(candidate) {
                if let Some(base_idx) = find_model_index(work, base, |_| true)
                    && base_idx != idx
                    && let Some(tier) = work[base_idx].display_tier
                {
                    return Some((idx, tier));
                }
                candidate = base;
            }
            None
        })
        .collect();
    for (idx, tier) in inherited {
        work[idx].display_tier = Some(tier);
        work[idx].tier_source = Some(DisplayTierSource::Inherited);
    }

    shadowed
}

fn finalize_and_sort(
    work: Vec<WorkEntry>,
    cached_catalogs: &BTreeMap<String, CachedModelCatalog>,
    model_pins: &BTreeMap<AgentKind, BTreeMap<String, String>>,
) -> Vec<ModelEntry> {
    let base_indices: Vec<Option<usize>> = work
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let mut candidate = entry.name.as_str();
            while let Some((base, _)) = split_variant(candidate) {
                if let Some(base_idx) = find_model_index(&work, base, |_| true)
                    && base_idx != idx
                {
                    return Some(base_idx);
                }
                candidate = base;
            }
            None
        })
        .collect();

    let mut efforts: Vec<Option<ModelEffort>> = vec![None; work.len()];
    for (idx, entry) in work.iter().enumerate() {
        if base_indices[idx].is_some() {
            continue;
        }
        let lookup_name = strip_variants(&entry.name);
        efforts[idx] = Some(effort_for_model(
            entry.provider.as_deref(),
            lookup_name,
            entry.id.as_deref(),
            cached_catalogs,
            model_pins,
        ));
    }
    for (idx, entry) in work.iter().enumerate() {
        if efforts[idx].is_some() {
            continue;
        }
        let mut cursor = base_indices[idx];
        let mut inherited = None;
        for _ in 0..work.len() {
            let Some(base_idx) = cursor else {
                break;
            };
            if let Some(effort) = efforts[base_idx].clone() {
                inherited = Some(effort);
                break;
            }
            cursor = base_indices[base_idx];
        }
        efforts[idx] = Some(inherited.unwrap_or_else(|| {
            let lookup_name = strip_variants(&entry.name);
            effort_for_model(
                entry.provider.as_deref(),
                lookup_name,
                entry.id.as_deref(),
                cached_catalogs,
                model_pins,
            )
        }));
    }

    // Group variants right after their base when both share the same display group and the
    // variant is not pinned into a specific `[tiers]` routing position.
    let mut attached_to: Vec<Option<usize>> = vec![None; work.len()];
    let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, entry) in work.iter().enumerate() {
        if entry.routing_index.is_some() {
            continue;
        }
        if let Some(base_idx) = base_indices[idx]
            && work[base_idx].display_tier == entry.display_tier
        {
            attached_to[idx] = Some(base_idx);
            children.entry(base_idx).or_default().push(idx);
        }
    }
    for list in children.values_mut() {
        list.sort_by(|&a, &b| work[a].name.cmp(&work[b].name));
    }

    let mut roots: Vec<usize> = (0..work.len())
        .filter(|&idx| attached_to[idx].is_none())
        .collect();
    roots.sort_by(|&a, &b| {
        let left = &work[a];
        let right = &work[b];
        (
            group_rank(left.display_tier),
            left.routing_index.is_none(),
            left.routing_index.unwrap_or(0),
            provider_rank(left.provider.as_deref()),
            left.adapter_order,
            left.name.as_str(),
        )
            .cmp(&(
                group_rank(right.display_tier),
                right.routing_index.is_none(),
                right.routing_index.unwrap_or(0),
                provider_rank(right.provider.as_deref()),
                right.adapter_order,
                right.name.as_str(),
            ))
    });

    // Depth-first, so a variant of a variant (`x[a][b]`) follows `x[a]`.
    let mut ordered_indices = Vec::with_capacity(work.len());
    let mut pending: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(idx) = pending.pop() {
        ordered_indices.push(idx);
        if let Some(variants) = children.get(&idx) {
            pending.extend(variants.iter().rev().copied());
        }
    }

    let mut entries: Vec<Option<ModelEntry>> = work
        .into_iter()
        .zip(efforts)
        .map(|(entry, effort)| {
            let fast = fast_for_provider(entry.provider.as_deref());
            Some(ModelEntry {
                name: entry.name,
                id: entry.id,
                provider: entry.provider,
                display_tier: entry.display_tier,
                tier_source: entry.tier_source,
                routing_tier: entry.routing_tier,
                aliases: entry.aliases,
                effort: effort.unwrap_or_else(ModelEffort::none),
                fast,
                source: entry.source,
            })
        })
        .collect();

    ordered_indices
        .into_iter()
        .filter_map(|idx| entries[idx].take())
        .collect()
}

fn group_rank(tier: Option<ModelTier>) -> u8 {
    match tier {
        Some(ModelTier::Principal) => 0,
        Some(ModelTier::Senior) => 1,
        Some(ModelTier::Junior) => 2,
        Some(ModelTier::Intern) => 3,
        None => 4,
    }
}

fn provider_rank(provider: Option<&str>) -> (u8, &str) {
    match provider {
        Some("claude") => (0, ""),
        Some("codex") => (1, ""),
        Some("antigravity") => (2, ""),
        Some("opencode") => (3, ""),
        Some(other) => (4, other),
        None => (5, ""),
    }
}

impl ModelEffort {
    /// Whether RimZ forwards `level` to the provider even though it is outside [`Self::levels`],
    /// so the model or provider may refuse it at runtime.
    pub fn may_refuse(&self, level: &str) -> bool {
        self.unlisted_levels_pass_through && !self.levels.iter().any(|entry| entry == level)
    }

    fn none() -> Self {
        Self {
            status: EffortAuthority::None,
            levels: Vec::new(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    }

    fn unchecked(default: Option<String>) -> Self {
        Self {
            status: EffortAuthority::Unchecked,
            levels: USUAL_EFFORT_LEVELS
                .iter()
                .map(|level| (*level).to_owned())
                .collect(),
            default,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
        }
    }
}

fn fast_for_provider(provider: Option<&str>) -> bool {
    provider.and_then(spec_by_kind).is_some_and(|spec| {
        matches!(
            spec.launch.presets.fast,
            FastSwitch::Args { .. } | FastSwitch::ExtensionEnv
        )
    })
}

fn effort_for_model(
    provider: Option<&str>,
    name: &str,
    id: Option<&str>,
    cached_catalogs: &BTreeMap<String, CachedModelCatalog>,
    model_pins: &BTreeMap<AgentKind, BTreeMap<String, String>>,
) -> ModelEffort {
    let Some(spec) = provider.and_then(spec_by_kind) else {
        return ModelEffort::unchecked(None);
    };
    let kind = spec.kind;
    let launch = &spec.launch;
    let pinned = model_pins
        .get(kind)
        .and_then(|pins| pins.get(name))
        .map(String::as_str);
    let lookup = id.or(pinned).unwrap_or(name);
    if find_definition_model(launch.definitions.models, lookup)
        .is_some_and(|entry| !entry.takes_effort)
    {
        return ModelEffort::none();
    }

    let default = match pinned {
        Some(target) => super::pinned_definition_defaults(kind, name, target).effort,
        None => super::definition_defaults(kind, Some(name)).effort,
    }
    .map(str::to_owned);

    match launch.presets.effort {
        Some(StaticPresetMatcher::ValueFlag { values, .. }) => {
            let slice = match launch
                .effort_ceiling(Some(lookup))
                .and_then(|cap| values.iter().position(|level| *level == cap))
            {
                Some(idx) => &values[..=idx],
                None => values,
            };
            let max_runs_as = launch.max_effort_runs_as(Some(lookup)).map(str::to_owned);
            ModelEffort {
                status: EffortAuthority::Authoritative,
                levels: slice.iter().map(|level| (*level).to_owned()).collect(),
                default,
                max_runs_as,
                unlisted_levels_pass_through: slice.len() < values.len(),
            }
        }
        Some(StaticPresetMatcher::Flag(_) | StaticPresetMatcher::ConfigKey { .. }) => {
            if let Some(cached) = cached_catalogs.get(kind) {
                let target_id = pinned
                    .or_else(|| cached.targets.get(name).map(String::as_str))
                    .or_else(|| {
                        find_definition_model(launch.definitions.models, name).map(|entry| entry.id)
                    })
                    .or(id)
                    .unwrap_or(name);
                if let Some(found) = cached
                    .entries
                    .iter()
                    .find(|entry| entry.id == target_id && !entry.efforts.is_empty())
                {
                    return ModelEffort {
                        status: EffortAuthority::Authoritative,
                        levels: found.efforts.clone(),
                        default,
                        max_runs_as: None,
                        unlisted_levels_pass_through: true,
                    };
                }
            }
            ModelEffort::unchecked(default)
        }
        None if launch.model_session_step => ModelEffort::unchecked(default),
        _ => ModelEffort::none(),
    }
}

#[cfg(test)]
mod tests;
