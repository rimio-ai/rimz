use std::collections::BTreeMap;

use crate::RuntimePaths;
use crate::config::models::ModelsConfig;
use crate::config::tiers::{ModelTier, TierConfig};
use crate::config::{MachineConfig, ProfilesConfig};
use crate::ids::LoginKey;

use super::PresetField;
use super::capabilities::CachedModelCatalog;
use super::definition::{
    CANONICAL_EFFORT_SCALE, FastSwitch, StaticPresetMatcher, canonical_effort_rank,
};
use super::registry::{Runtime, all_definitions, spec_by_kind};
use super::tools::{find_definition_model, split_variant, strip_variants};

const USUAL_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayTierSource {
    Routing,
    BuiltinDisplay,
    ConfigDisplay,
    Inherited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortAuthority {
    Authoritative,
    Unchecked,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEffort {
    pub status: EffortAuthority,
    pub levels: Vec<String>,
    pub default: Option<String>,
    pub max_runs_as: Option<String>,
    unlisted_levels_pass_through: bool,
    accepted_levels: Option<&'static [&'static str]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    pub name: String,
    pub id: Option<String>,
    pub provider: Option<String>,
    pub display_tier: Option<ModelTier>,
    pub tier_source: Option<DisplayTierSource>,
    pub effort: ModelEffort,
    pub fast: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCatalog {
    entries: Vec<ModelEntry>,
    cached_catalogs: BTreeMap<String, CachedModelCatalog>,
    models: ModelsConfig,
}

impl ModelCatalog {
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

        let models = config.models().clone();

        let mut work = Vec::new();
        collect_builtins(&mut work);
        apply_cached_targets(&cached_catalogs, &mut work);
        collect_routing_entries(&config.tiers, &models, &mut work);
        collect_model_entries(&models, &mut work);
        collect_profile_models(
            &[&config.agents.profiles, &config.subagents.profiles],
            &models,
            &mut work,
        );
        collect_cached_catalog_entries(&cached_catalogs, &mut work);
        infer_missing_providers(&models, &mut work);

        resolve_display_tiers(&config.tiers, &models, &mut work);
        let entries = finalize_and_sort(work, &cached_catalogs, &models);

        Self {
            entries,
            cached_catalogs,
            models,
        }
    }

    pub fn entries(&self) -> &[ModelEntry] {
        &self.entries
    }

    pub fn models(&self) -> &ModelsConfig {
        &self.models
    }

    pub fn entry_for(&self, spelling: &str) -> Option<&ModelEntry> {
        if let Some(kind) = self.models.infer_kind(spelling)
            && let Some(idx) = find_model_index(&self.entries, spelling, |entry| {
                entry.provider.as_deref() == Some(kind)
            })
        {
            return Some(&self.entries[idx]);
        }
        find_model_index(&self.entries, spelling, |_| true).map(|idx| &self.entries[idx])
    }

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
                let provider = self.models.infer_kind(spelling).map(str::to_owned);
                let effort = effort_for_model(
                    provider.as_deref(),
                    spelling,
                    None,
                    &self.cached_catalogs,
                    &self.models,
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
            effort,
            fast,
        }
    }

    pub fn switches_provider(&self, runtime: Runtime, model: &str) -> Option<&'static str> {
        (!runtime.runs_model(model, &self.models))
            .then(|| self.models.infer_kind(model))
            .flatten()
    }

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
            cached_catalogs.insert(definition.spec().kind.to_owned(), cached);
        }
        effort_for_model(Some(kind), model, None, &cached_catalogs, config.models())
    }
}

trait NamedModel {
    fn model_name(&self) -> &str;
    fn model_id(&self) -> Option<&str>;

    fn match_rank(&self, spelling: &str) -> Option<u8> {
        if self.model_name() == spelling {
            Some(0)
        } else if self.model_id() == Some(spelling) {
            Some(1)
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
}

struct WorkEntry {
    name: String,
    id: Option<String>,
    provider: Option<String>,
    display_tier: Option<ModelTier>,
    tier_source: Option<DisplayTierSource>,
    routing_tier: Option<ModelTier>,
    routing_index: Option<usize>,
    adapter_order: usize,
}

impl WorkEntry {
    fn new(name: String, provider: Option<String>) -> Self {
        Self {
            name,
            id: None,
            provider,
            display_tier: None,
            tier_source: None,
            routing_tier: None,
            routing_index: None,
            adapter_order: usize::MAX,
        }
    }

    fn retarget(&mut self, id: &str) {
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
}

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

fn collect_builtins(work: &mut Vec<WorkEntry>) {
    for definition in all_definitions() {
        let spec = definition.spec();
        let kind = spec.kind;
        for (adapter_order, model) in spec.launch.definitions.models.iter().enumerate() {
            let has_id = model.id != model.name || spelling_is_provider_id(kind, model.id);
            let mut entry = WorkEntry::new(model.name.to_owned(), Some(kind.to_owned()));
            entry.id = has_id.then(|| model.id.to_owned());
            entry.adapter_order = adapter_order;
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

fn infer_provider_with_variant(
    work: &[WorkEntry],
    models: &ModelsConfig,
    spelling: &str,
) -> Option<String> {
    if let Some(kind) = models.infer_kind(spelling) {
        return Some(kind.to_owned());
    }
    let mut candidate = spelling;
    while let Some((base, _)) = split_variant(candidate) {
        if let Some(idx) = find_model_index(work, base, |entry| entry.provider.is_some()) {
            return work[idx].provider.clone();
        }
        candidate = base;
    }
    None
}

fn collect_routing_entries(tiers: &TierConfig, models: &ModelsConfig, work: &mut Vec<WorkEntry>) {
    for (index, (tier, inferred_kind, model)) in tiers.entries(ModelTier::Intern).enumerate() {
        if let Some(existing) = work.iter().position(|entry| entry.name == model) {
            if work[existing].routing_tier.is_none() {
                work[existing].routing_tier = Some(tier);
                work[existing].routing_index = Some(index);
            }
            continue;
        }
        let provider = inferred_kind
            .map(str::to_owned)
            .or_else(|| infer_provider_with_variant(work, models, model));
        let id = inferred_id(provider.as_deref(), model);
        let mut entry = WorkEntry::new(model.to_owned(), provider);
        entry.id = id;
        entry.routing_tier = Some(tier);
        entry.routing_index = Some(index);
        work.push(entry);
    }
}

fn collect_model_entries(models: &ModelsConfig, work: &mut Vec<WorkEntry>) {
    for (kind, name, model_entry) in models.user_entries() {
        if let Some(idx) = work.iter().position(|entry| {
            entry.name == name
                && (entry.provider.as_deref() == Some(kind) || entry.provider.is_none())
        }) {
            if work[idx].provider.is_none() {
                work[idx].provider = Some(kind.to_owned());
            }
            if let Some(pinned_id) = model_entry.id.as_deref() {
                work[idx].retarget(pinned_id);
            }
            continue;
        }
        let mut entry = WorkEntry::new(name.to_owned(), Some(kind.to_owned()));
        if let Some(pinned_id) = model_entry.id.as_deref() {
            entry.retarget(pinned_id);
        }
        work.push(entry);
    }
}

fn collect_profile_models(
    profiles: &[&ProfilesConfig],
    models: &ModelsConfig,
    work: &mut Vec<WorkEntry>,
) {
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
            let provider = infer_provider_with_variant(work, models, model).or(fallback_provider);
            let id = inferred_id(provider.as_deref(), model);
            let mut entry = WorkEntry::new(model.to_owned(), provider);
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
            let mut entry = WorkEntry::new(cached_entry.id.clone(), Some(kind.clone()));
            entry.id = Some(cached_entry.id.clone());
            entry.adapter_order = after_adapter_table + position;
            work.push(entry);
        }
    }
}

fn infer_missing_providers(models: &ModelsConfig, work: &mut [WorkEntry]) {
    for idx in 0..work.len() {
        if work[idx].provider.is_some() {
            continue;
        }
        let provider = infer_provider_with_variant(work, models, &work[idx].name);
        let id = inferred_id(provider.as_deref(), &work[idx].name);
        work[idx].provider = provider;
        work[idx].id = work[idx].id.take().or(id);
    }
}

fn resolve_display_tiers(tiers: &TierConfig, models: &ModelsConfig, work: &mut [WorkEntry]) {
    for entry in work.iter_mut() {
        if let Some(kind) = entry.provider.as_deref() {
            if let Some((tier, source)) = models.effective_tier(tiers, kind, &entry.name) {
                entry.display_tier = Some(tier);
                entry.tier_source = Some(source);
                if source == DisplayTierSource::Routing && entry.routing_index.is_none() {
                    entry.routing_index = tiers
                        .entries(ModelTier::Intern)
                        .position(|(_, _, row_model)| row_model == entry.name);
                }
            }
        } else if let Some(routing_tier) = entry.routing_tier {
            entry.display_tier = Some(routing_tier);
            entry.tier_source = Some(DisplayTierSource::Routing);
        }
    }

    let inherited: Vec<(usize, ModelTier)> = work
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.display_tier.is_none())
        .filter_map(|(idx, entry)| {
            let mut candidate = entry.name.as_str();
            while let Some((base, _)) = split_variant(candidate) {
                let same_engine =
                    |row: &WorkEntry| entry.provider.is_none() || row.provider == entry.provider;
                if let Some(base_idx) = find_model_index(work, base, same_engine)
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
}

fn finalize_and_sort(
    work: Vec<WorkEntry>,
    cached_catalogs: &BTreeMap<String, CachedModelCatalog>,
    models: &ModelsConfig,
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

    let mut attached_to: Vec<Option<usize>> = vec![None; work.len()];
    let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, entry) in work.iter().enumerate() {
        if entry.routing_index.is_some() {
            continue;
        }
        if let Some(base_idx) = base_indices[idx]
            && work[base_idx].display_tier == entry.display_tier
            && !std::iter::successors(Some(base_idx), |&at| attached_to[at]).any(|at| at == idx)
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
        .map(|entry| {
            let effort = effort_for_model(
                entry.provider.as_deref(),
                &entry.name,
                entry.id.as_deref(),
                cached_catalogs,
                models,
            );
            let fast = fast_for_provider(entry.provider.as_deref());
            Some(ModelEntry {
                name: entry.name,
                id: entry.id,
                provider: entry.provider,
                display_tier: entry.display_tier,
                tier_source: entry.tier_source,
                effort,
                fast,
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
    pub fn may_refuse(&self, level: &str) -> bool {
        self.unlisted_levels_pass_through
            && !self.levels.iter().any(|entry| entry == level)
            && !(level == "max" && self.max_runs_as.is_some())
            && self
                .accepted_levels
                .is_none_or(|accepted| accepted.contains(&level))
    }

    fn none() -> Self {
        Self {
            status: EffortAuthority::None,
            levels: Vec::new(),
            default: None,
            max_runs_as: None,
            unlisted_levels_pass_through: false,
            accepted_levels: None,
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
            accepted_levels: None,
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

fn cap_effort_levels(levels: Vec<String>, cap: &str, extend_to_cap: bool) -> Vec<String> {
    let Some((cap_rank, cap_name)) = canonical_effort_rank(cap) else {
        return levels;
    };
    let mut capped: Vec<String> = levels
        .into_iter()
        .filter(|level| canonical_effort_rank(level).is_none_or(|(rank, _)| rank <= cap_rank))
        .collect();
    if capped.is_empty() {
        capped = CANONICAL_EFFORT_SCALE[..=cap_rank]
            .iter()
            .map(|&level| level.to_owned())
            .collect();
    } else if extend_to_cap
        && capped
            .last()
            .and_then(|last| canonical_effort_rank(last))
            .is_some_and(|(last_rank, _)| last_rank < cap_rank)
    {
        capped.push(cap_name.to_owned());
    }
    capped
}

fn effort_for_model(
    provider: Option<&str>,
    name: &str,
    id: Option<&str>,
    cached_catalogs: &BTreeMap<String, CachedModelCatalog>,
    models: &ModelsConfig,
) -> ModelEffort {
    let Some(spec) = provider.and_then(spec_by_kind) else {
        return ModelEffort::unchecked(None);
    };
    let kind = spec.kind;
    let launch = &spec.launch;
    if !launch.supports_preset(PresetField::Effort) || !models.takes_effort(kind, Some(name)) {
        return ModelEffort::none();
    }
    let default = models.effort_default(kind, Some(name)).map(str::to_owned);
    let ceiling = models.effort_ceiling(kind, Some(name));
    let max_runs_as = launch
        .max_effort_runs_as(kind, Some(name), models)
        .map(str::to_owned);

    match launch.presets.effort {
        Some(StaticPresetMatcher::ValueFlag { values, .. }) => {
            let slice = launch
                .effort_range(kind, Some(name), models)
                .unwrap_or(values);
            return ModelEffort {
                status: EffortAuthority::Authoritative,
                levels: slice.iter().map(|level| (*level).to_owned()).collect(),
                default,
                max_runs_as,
                unlisted_levels_pass_through: slice.len() < values.len(),
                accepted_levels: Some(values),
            };
        }
        Some(StaticPresetMatcher::Flag(_) | StaticPresetMatcher::ConfigKey { .. }) => {
            if let Some(cached) = cached_catalogs.get(kind) {
                let peeled = strip_variants(name);
                let resolved_pin = models.resolve_id(kind, name);
                let target_id = resolved_pin
                    .as_deref()
                    .map(strip_variants)
                    .or_else(|| cached.targets.get(peeled).map(String::as_str))
                    .or_else(|| {
                        find_definition_model(launch.definitions.models, peeled)
                            .map(|entry| entry.id)
                    })
                    .or_else(|| id.map(strip_variants))
                    .unwrap_or(peeled);
                if let Some(found) = cached
                    .entries
                    .iter()
                    .find(|entry| entry.id == target_id && !entry.efforts.is_empty())
                {
                    let levels = match ceiling {
                        Some(cap) => cap_effort_levels(found.efforts.clone(), cap, false),
                        None => found.efforts.clone(),
                    };
                    return ModelEffort {
                        status: EffortAuthority::Authoritative,
                        levels,
                        default,
                        max_runs_as,
                        unlisted_levels_pass_through: true,
                        accepted_levels: None,
                    };
                }
            }
        }
        None if launch.model_session_step => {}
        _ => return ModelEffort::none(),
    }

    let mut effort = ModelEffort::unchecked(default);
    effort.max_runs_as = max_runs_as;
    if let Some(cap) = ceiling {
        effort.levels = cap_effort_levels(effort.levels, cap, true);
        effort.unlisted_levels_pass_through = true;
    }
    effort
}

#[cfg(test)]
mod tests;
