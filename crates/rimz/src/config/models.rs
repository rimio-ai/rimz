use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::Visitor;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::tiers::{ModelTier, TierConfig};
use crate::agents;
use crate::agents::definition::{
    CANONICAL_EFFORT_SCALE, DefinitionModel, LaunchSpec, canonical_effort_rank,
};
use crate::agents::{find_definition_model, keeps_model, split_variant, strip_variants};
use crate::ids::AgentKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffortSetting {
    Level(String),
    None,
}

impl fmt::Display for EffortSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Level(level) => f.write_str(level),
            Self::None => f.write_str("false"),
        }
    }
}

impl Serialize for EffortSetting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Level(level) => serializer.serialize_str(level),
            Self::None => serializer.serialize_bool(false),
        }
    }
}

impl<'de> Deserialize<'de> for EffortSetting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EffortVisitor;

        impl Visitor<'_> for EffortVisitor {
            type Value = EffortSetting;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an effort level string or `false`")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(EffortSetting::Level(value.to_owned()))
            }

            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
                if !value {
                    Ok(EffortSetting::None)
                } else {
                    Err(E::custom(
                        "expected an effort level string or `false`, got `true`",
                    ))
                }
            }
        }

        deserializer.deserialize_any(EffortVisitor)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct ModelEntryConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<ModelTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_effort: Option<String>,
}

impl ModelEntryConfig {
    fn written_fields(&self) -> Vec<&'static str> {
        [
            self.id.is_some().then_some("id"),
            self.tier.is_some().then_some("tier"),
            self.effort.is_some().then_some("effort"),
            self.max_effort.is_some().then_some("max-effort"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct EffectiveModel {
    #[serde(skip)]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<ModelTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_effort: Option<String>,
    #[serde(skip)]
    builtin: bool,
    #[serde(skip)]
    pub follows_family: bool,
    #[serde(skip)]
    written: Vec<&'static str>,
}

impl EffectiveModel {
    pub fn inline_table(&self) -> String {
        let mut fields = Vec::new();
        if let Some(id) = &self.id {
            fields.push(format!("id = {}", toml::Value::String(id.clone())));
        }
        if let Some(tier) = self.tier {
            fields.push(format!("tier = {}", toml::Value::String(tier.to_string())));
        }
        if let Some(effort) = &self.effort {
            let value = match effort {
                EffortSetting::Level(level) => toml::Value::String(level.clone()).to_string(),
                EffortSetting::None => "false".to_owned(),
            };
            fields.push(format!("effort = {value}"));
        }
        if let Some(max_effort) = &self.max_effort {
            fields.push(format!(
                "max-effort = {}",
                toml::Value::String(max_effort.clone())
            ));
        }
        if fields.is_empty() {
            "{}".to_owned()
        } else {
            format!("{{ {} }}", fields.join(", "))
        }
    }

    fn mark(&self) -> Option<String> {
        if !self.builtin {
            return Some("# yours".to_owned());
        }
        match (self.written.is_empty(), self.follows_family) {
            (false, true) => Some(format!(
                "# yours: {}; follows the newest {}",
                self.written.join(", "),
                self.name
            )),
            (false, false) => Some(format!("# yours: {}", self.written.join(", "))),
            (true, true) => Some(format!("# follows the newest {}", self.name)),
            (true, false) => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelsConfig {
    entries: BTreeMap<AgentKind, BTreeMap<String, ModelEntryConfig>>,
    implied_name_owners: BTreeMap<String, &'static str>,
    implied_id_owners: BTreeMap<String, &'static str>,
}

impl Serialize for ModelsConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.entries.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ModelsConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
        let mut entries = Vec::with_capacity(raw.len());
        for (kind, value) in raw {
            let Some(spec) = agents::spec_by_kind(&kind).filter(|spec| spec.kind == kind) else {
                return Err(serde::de::Error::custom(format!(
                    "models.{kind}: unknown agent kind; use one of {}",
                    agents::known_kinds().collect::<Vec<_>>().join(", ")
                )));
            };
            let Some(table) = value.as_table() else {
                return Err(serde::de::Error::custom(format!(
                    "models.{kind}: expected a table of model entries under `[models.{kind}]`"
                )));
            };
            let mut kind_entries = BTreeMap::new();
            for (name, entry_value) in table {
                if name.trim().is_empty() {
                    return Err(serde::de::Error::custom(format!(
                        "models.{kind}: model name must not be empty; remove it or name a model"
                    )));
                }
                if let Some(old_id) = entry_value.as_str() {
                    let key = format_toml_key(name);
                    return Err(serde::de::Error::custom(format!(
                        "models.{kind}.{name} uses the old string form; under `[models.{kind}]` write `{key} = {{ id = {old_id:?} }}`"
                    )));
                }
                if !entry_value.is_table() {
                    return Err(serde::de::Error::custom(format!(
                        "models.{kind}.{name}: expected a table such as `{{ id = \"...\", tier = \"...\", effort = \"...\", max-effort = \"...\" }}`"
                    )));
                }
                let entry: ModelEntryConfig = entry_value.clone().try_into().map_err(|err| {
                    serde::de::Error::custom(format!("models.{kind}.{name}: {err}"))
                })?;
                kind_entries.insert(name.clone(), entry);
            }
            entries.push((spec, kind_entries));
        }
        Self::from_entries(entries).map_err(serde::de::Error::custom)
    }
}

pub(super) fn format_toml_key(name: &str) -> String {
    toml_edit::Key::new(name).to_string()
}

pub(super) fn format_effective_model_lines(models: &[EffectiveModel]) -> String {
    use unicode_width::UnicodeWidthStr;

    let keys: Vec<String> = models
        .iter()
        .map(|model| format_toml_key(&model.name))
        .collect();
    let max_width = keys.iter().map(|key| key.width()).max().unwrap_or(0);
    let mut out = String::new();
    for (key, model) in keys.iter().zip(models) {
        let pad = max_width.saturating_sub(key.width());
        out.push_str(key);
        for _ in 0..pad {
            out.push(' ');
        }
        out.push_str(" = ");
        out.push_str(&model.inline_table());
        if let Some(mark) = model.mark() {
            out.push_str("  ");
            out.push_str(&mark);
        }
        out.push('\n');
    }
    out
}

pub(super) fn format_effective_models(groups: &[(&'static str, Vec<EffectiveModel>)]) -> String {
    let mut out = String::new();
    for (index, (kind, models)) in groups.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&format!("[models.{kind}]\n"));
        out.push_str(&format_effective_model_lines(models));
    }
    out
}

pub(super) fn canonical_display_target(model: &str) -> (Option<&'static str>, &str) {
    let kind = agents::definition_model_kind(model);
    let builtin = kind.and_then(agents::spec_by_kind).and_then(|spec| {
        let mut builtins = spec.launch.builtin_models().iter();
        builtins.find(|builtin| builtin.id == model)
    });
    (kind, builtin.map_or(model, |builtin| builtin.name))
}

fn canonical_level_for(launch: LaunchSpec, level: &str) -> Option<&'static str> {
    if let Some(values) = launch.checked_effort_values() {
        values.iter().copied().find(|&known| known == level)
    } else {
        canonical_effort_rank(level).map(|(_, known)| known)
    }
}

fn allowed_effort_levels(launch: LaunchSpec) -> &'static [&'static str] {
    launch
        .checked_effort_values()
        .unwrap_or(CANONICAL_EFFORT_SCALE)
}

fn builtin_exact_kind(model: &str) -> Option<&'static str> {
    agents::all_definitions()
        .find(|definition| {
            definition
                .spec()
                .launch
                .builtin_models()
                .iter()
                .any(|entry| entry.name == model || entry.id == model)
        })
        .map(|definition| definition.spec().kind)
}

fn builtin_prefix_kind(model: &str) -> Option<&'static str> {
    agents::all_definitions()
        .find(|definition| {
            definition
                .spec()
                .launch
                .builtin_prefixes()
                .iter()
                .any(|prefix| model.starts_with(prefix))
        })
        .map(|definition| definition.spec().kind)
}

enum SpellingOwner {
    Sole(&'static str),
    Ambiguous,
    Conflict(&'static str, &'static str),
}

fn spelling_owner(kinds: &BTreeSet<&'static str>) -> SpellingOwner {
    let mut singles = kinds
        .iter()
        .copied()
        .filter(|kind| !agents::runs_other_providers_models(kind));
    if let Some(first) = singles.next() {
        return match singles.next() {
            Some(second) => SpellingOwner::Conflict(first, second),
            None => SpellingOwner::Sole(first),
        };
    }
    let mut multis = kinds.iter().copied();
    match (multis.next(), multis.next()) {
        (Some(only), None) => SpellingOwner::Sole(only),
        _ => SpellingOwner::Ambiguous,
    }
}

fn entry_takes_effort(entry: Option<&ModelEntryConfig>, builtin: Option<&DefinitionModel>) -> bool {
    match entry.and_then(|entry| entry.effort.as_ref()) {
        Some(EffortSetting::None) => false,
        Some(EffortSetting::Level(_)) => true,
        None => builtin.is_none_or(|builtin| builtin.takes_effort),
    }
}

fn resolve_id_in<'a>(
    table: &'a BTreeMap<String, ModelEntryConfig>,
    model: &str,
) -> Option<Cow<'a, str>> {
    if let Some(id) = table.get(model).and_then(|entry| entry.id.as_deref()) {
        return Some(Cow::Borrowed(id));
    }
    let mut candidate = model;
    while let Some((base, _)) = split_variant(candidate) {
        if let Some(id) = table.get(base).and_then(|entry| entry.id.as_deref()) {
            let suffix = &model[base.len()..];
            let mut held = suffix;
            while !id.ends_with(held) {
                held = split_variant(held).map_or("", |(outer, _)| outer);
            }
            return Some(Cow::Owned(format!("{id}{}", &suffix[held.len()..])));
        }
        candidate = base;
    }
    None
}

fn merged_entry_in(
    table: &BTreeMap<String, ModelEntryConfig>,
    model: &str,
) -> Option<ModelEntryConfig> {
    let spellings = std::iter::successors(Some(model), |spelling| {
        split_variant(spelling).map(|(base, _)| base)
    });
    let mut merged = spellings
        .filter_map(|spelling| table.get(spelling).cloned())
        .reduce(|variant, base| ModelEntryConfig {
            tier: variant.tier.or(base.tier),
            effort: variant.effort.or(base.effort),
            max_effort: variant.max_effort.or(base.max_effort),
            ..variant
        })?;
    merged.id = resolve_id_in(table, model).map(Cow::into_owned);
    Some(merged)
}

fn validate_model_entry(
    spec: &'static agents::AgentSpec,
    table: &BTreeMap<String, ModelEntryConfig>,
    name: &str,
    entry: &ModelEntryConfig,
) -> Result<(), String> {
    let kind = spec.kind;
    let launch = spec.launch;
    let allowed = allowed_effort_levels(launch);
    if name.contains(['"', '\'']) {
        let unquoted = name.replace(['"', '\''], "");
        return Err(format!(
            "models.{kind}.{name}: a model name cannot contain a quote mark; use the key `models.{kind}.{unquoted}`"
        ));
    }
    let base_name = strip_variants(name);
    if base_name == super::engine::INHERIT_MODEL || ModelTier::from_model(base_name).is_some() {
        return Err(format!(
            "models.{kind}.{name}: `{base_name}` is reserved and cannot be used as a model name"
        ));
    }
    if let Some(builtin) = launch
        .builtin_models()
        .iter()
        .find(|b| b.id == base_name && b.name != base_name)
    {
        return Err(format!(
            "models.{kind}.{name}: `{base_name}` is the ID of built-in `{}`; configure `{}` under `[models.{kind}]` instead",
            builtin.name, builtin.name
        ));
    }
    if let Some(id) = entry.id.as_deref() {
        if id.trim().is_empty() {
            return Err(format!(
                "models.{kind}.{name}.id: model ID must not be empty"
            ));
        }
        if resolve_id_in(table, id).is_some_and(|resolved| resolved != id)
            || agents::find_definition(kind)
                .is_some_and(|adapter| adapter.is_model_alias(strip_variants(id)))
        {
            return Err(format!(
                "models.{kind}.{name}.id: {id} is an alias; pin a full model id"
            ));
        }
    }
    if !launch.supports_preset(agents::PresetField::Effort) {
        if matches!(entry.effort, Some(EffortSetting::Level(_))) {
            return Err(format!(
                "models.{kind}.{name}.effort: `{kind}` does not take effort; remove `effort` or set `effort = false`"
            ));
        }
        if entry.max_effort.is_some() {
            return Err(format!(
                "models.{kind}.{name}.max-effort: `{kind}` does not take effort; remove `max-effort`"
            ));
        }
    }
    if let Some(EffortSetting::Level(level)) = &entry.effort
        && !allowed.contains(&level.as_str())
    {
        return Err(format!(
            "models.{kind}.{name}.effort: unknown effort `{level}`; valid values: {}",
            allowed.join(", ")
        ));
    }
    if let Some(max_level) = entry.max_effort.as_deref()
        && !allowed.contains(&max_level)
    {
        return Err(format!(
            "models.{kind}.{name}.max-effort: unknown effort `{max_level}`; valid values: {}",
            allowed.join(", ")
        ));
    }
    if let (Some(EffortSetting::Level(level)), Some(max_level)) =
        (&entry.effort, entry.max_effort.as_deref())
        && let (Some((level_rank, _)), Some((max_rank, _))) = (
            canonical_effort_rank(level),
            canonical_effort_rank(max_level),
        )
        && level_rank > max_rank
    {
        return Err(format!(
            "models.{kind}.{name}: `effort = \"{level}\"` exceeds `max-effort = \"{max_level}\"`; lower `effort` or raise `max-effort`"
        ));
    }
    if entry.max_effort.is_some() {
        if matches!(entry.effort, Some(EffortSetting::None)) {
            return Err(format!(
                "models.{kind}.{name}: `effort = false` cannot be combined with `max-effort`; remove `max-effort` or set an effort level"
            ));
        }
        let merged = merged_entry_in(table, name);
        let id = merged.as_ref().and_then(|merged| merged.id.as_deref());
        let builtin = id
            .and_then(|id| find_definition_model(launch.builtin_models(), id))
            .or_else(|| find_definition_model(launch.builtin_models(), name));
        if !entry_takes_effort(merged.as_ref(), builtin) {
            return Err(format!(
                "models.{kind}.{name}: `{name}` takes no effort by default, so `max-effort` cannot be set without setting `effort` to a level"
            ));
        }
    }
    if let Some(owner) = agents::definition_model_kind(name)
        && owner != kind
        && !keeps_model(kind, name)
    {
        return Err(format!(
            "models.{kind}.{name}: `{name}` belongs to `{owner}` and `{kind}` cannot run it; pick another name or move the entry under `[models.{owner}]`"
        ));
    }
    Ok(())
}

impl ModelsConfig {
    fn from_entries(
        validated: Vec<(
            &'static agents::AgentSpec,
            BTreeMap<String, ModelEntryConfig>,
        )>,
    ) -> Result<Self, String> {
        let mut user_name_kinds: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
        let mut user_id_kinds: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
        let mut entries = BTreeMap::new();

        for (spec, table) in validated {
            let kind = spec.kind;
            for (name, entry) in &table {
                validate_model_entry(spec, &table, name, entry)?;
                if let Some(id) = entry.id.as_deref() {
                    let base_id = strip_variants(id);
                    if agents::definition_model_kind(base_id).is_none() {
                        user_id_kinds
                            .entry(base_id.to_owned())
                            .or_default()
                            .insert(kind);
                    }
                }
                if agents::definition_model_kind(name).is_none() {
                    user_name_kinds
                        .entry(strip_variants(name).to_owned())
                        .or_default()
                        .insert(kind);
                }
            }
            entries.insert(AgentKind::new_unchecked(kind.to_owned()), table);
        }

        user_id_kinds.retain(|id, _| !user_name_kinds.contains_key(id));

        let mut implied_name_owners = BTreeMap::new();
        for (base_name, kinds) in user_name_kinds {
            match spelling_owner(&kinds) {
                SpellingOwner::Sole(owner) => {
                    implied_name_owners.insert(base_name, owner);
                }
                SpellingOwner::Ambiguous => {}
                SpellingOwner::Conflict(first, second) => {
                    return Err(format!(
                        "model `{base_name}` is declared under both `[models.{first}]` and `[models.{second}]`; rename one of the entries"
                    ));
                }
            }
        }

        let implied_id_owners = user_id_kinds
            .into_iter()
            .filter_map(|(base_id, kinds)| match spelling_owner(&kinds) {
                SpellingOwner::Sole(owner) => Some((base_id, owner)),
                SpellingOwner::Ambiguous | SpellingOwner::Conflict(_, _) => None,
            })
            .collect();

        Ok(Self {
            entries,
            implied_name_owners,
            implied_id_owners,
        })
    }

    pub fn infer_kind(&self, model: &str) -> Option<&'static str> {
        let mut candidate = model;
        loop {
            if let Some(&kind) = self.implied_name_owners.get(candidate) {
                return Some(kind);
            }
            if let Some(kind) = builtin_exact_kind(candidate) {
                return Some(kind);
            }
            let Some((base, _)) = split_variant(candidate) else {
                break;
            };
            candidate = base;
        }
        if let Some(kind) = builtin_prefix_kind(model) {
            return Some(kind);
        }
        let mut candidate = model;
        loop {
            if let Some(&kind) = self.implied_id_owners.get(candidate) {
                return Some(kind);
            }
            let Some((base, _)) = split_variant(candidate) else {
                break;
            };
            candidate = base;
        }
        None
    }

    fn merged_entry(&self, kind: &str, model: &str) -> Option<ModelEntryConfig> {
        merged_entry_in(self.entries.get(kind)?, model)
    }

    fn entry_name_by_id(&self, kind: &str, model: &str) -> Option<&str> {
        let table = self.entries.get(kind)?;
        let mut candidate = model;
        loop {
            let mut matches = table
                .iter()
                .filter(|(_, entry)| entry.id.as_deref() == Some(candidate));
            if let Some((name, _)) = matches.next() {
                return matches.next().is_none().then_some(name.as_str());
            }
            let (base, _) = split_variant(candidate)?;
            candidate = base;
        }
    }

    pub fn resolve_id<'a>(&'a self, kind: &str, model: &str) -> Option<Cow<'a, str>> {
        resolve_id_in(self.entries.get(kind)?, model)
    }

    fn resolve_builtins(
        &self,
        launch: LaunchSpec,
        kind: &str,
        model: Option<&str>,
    ) -> (
        Option<ModelEntryConfig>,
        Option<&'static DefinitionModel>,
        Option<&'static DefinitionModel>,
    ) {
        let Some(model) = model else {
            return (None, None, None);
        };
        if let Some(entry) = self.merged_entry(kind, model) {
            let builtin_by_id = entry
                .id
                .as_deref()
                .and_then(|id| find_definition_model(launch.builtin_models(), id));
            let builtin_by_name = find_definition_model(launch.builtin_models(), model);
            return (Some(entry), builtin_by_id, builtin_by_name);
        }
        if let Some(builtin) = find_definition_model(launch.builtin_models(), model) {
            let entry = self.user_entry(kind, builtin.name).filter(|entry| {
                entry
                    .id
                    .as_deref()
                    .is_none_or(|id| id == builtin.id || id == model)
            });
            return (entry.cloned(), Some(builtin), Some(builtin));
        }
        if let Some(entry_name) = self.entry_name_by_id(kind, model) {
            let builtin_by_name = find_definition_model(launch.builtin_models(), entry_name);
            return (self.merged_entry(kind, entry_name), None, builtin_by_name);
        }
        (None, None, None)
    }

    pub fn takes_effort(&self, kind: &str, model: Option<&str>) -> bool {
        let Some(spec) = agents::spec_by_kind(kind) else {
            return false;
        };
        let launch = spec.launch;
        if !launch.supports_preset(agents::PresetField::Effort) {
            return false;
        }
        let (entry, builtin_by_id, builtin_by_name) = self.resolve_builtins(launch, kind, model);
        entry_takes_effort(entry.as_ref(), builtin_by_id.or(builtin_by_name))
    }

    pub fn effort_ceiling(&self, kind: &str, model: Option<&str>) -> Option<&'static str> {
        let spec = agents::spec_by_kind(kind)?;
        let launch = spec.launch;
        let model = model?;
        if !self.takes_effort(kind, Some(model)) {
            return None;
        }
        let (entry, builtin_by_id, builtin_by_name) =
            self.resolve_builtins(launch, kind, Some(model));
        let entry = entry.as_ref();
        if let Some(max_level) = entry.and_then(|entry| entry.max_effort.as_deref()) {
            return canonical_level_for(launch, max_level);
        }
        let id = entry.and_then(|entry| entry.id.as_deref());
        if builtin_by_id.is_none()
            && let Some(level) = id.and_then(|id| launch.foreign_prefix_ceiling(id))
        {
            return Some(level);
        }
        builtin_by_id
            .or(builtin_by_name)
            .and_then(|builtin| builtin.max_effort)
            .or_else(|| launch.foreign_prefix_ceiling(id.unwrap_or(model)))
    }

    pub fn effort_default(&self, kind: &str, model: Option<&str>) -> Option<&'static str> {
        let spec = agents::spec_by_kind(kind)?;
        let launch = spec.launch;
        if !launch.supports_preset(agents::PresetField::Effort) {
            return None;
        }
        if !self.takes_effort(kind, model) {
            return None;
        }
        let (entry, builtin_by_id, builtin_by_name) = self.resolve_builtins(launch, kind, model);
        let chosen = match entry.as_ref().and_then(|entry| entry.effort.as_ref()) {
            Some(EffortSetting::Level(level)) => canonical_level_for(launch, level)?,
            _ => builtin_by_id
                .or(builtin_by_name)
                .and_then(|b| b.effort)
                .or_else(|| launch.kind_default_effort())?,
        };
        if let Some(cap) = self.effort_ceiling(kind, model)
            && let (Some((chosen_rank, _)), Some((cap_rank, _))) =
                (canonical_effort_rank(chosen), canonical_effort_rank(cap))
            && chosen_rank > cap_rank
        {
            return Some(cap);
        }
        Some(chosen)
    }

    pub fn user_entry(&self, kind: &str, name: &str) -> Option<&ModelEntryConfig> {
        self.entries.get(kind).and_then(|table| table.get(name))
    }

    pub fn user_entries(&self) -> impl Iterator<Item = (&str, &str, &ModelEntryConfig)> {
        self.entries.iter().flat_map(|(kind, table)| {
            table
                .iter()
                .map(move |(name, entry)| (kind.as_str(), name.as_str(), entry))
        })
    }

    fn tier_in_rows(&self, tiers: &TierConfig, kind: &str, name: &str) -> Option<ModelTier> {
        tiers
            .entries(ModelTier::Intern)
            .find_map(|(row_tier, _, row_model)| {
                let owner_compatible = self
                    .infer_kind(row_model)
                    .is_none_or(|inferred| inferred == kind);
                (row_model == name && owner_compatible).then_some(row_tier)
            })
    }

    pub(super) fn validate_against_tiers(&self, tiers: &TierConfig) -> Result<(), String> {
        for (kind, name, entry) in self.user_entries() {
            let Some(written_tier) = entry.tier else {
                continue;
            };
            if let Some(row_tier) = self.tier_in_rows(tiers, kind, name)
                && row_tier != written_tier
            {
                return Err(format!(
                    "models.{kind}.{name}.tier is `{written_tier}`, which conflicts with `tiers.{row_tier}` holding {name:?}; remove `tier` from `models.{kind}.{name}` or update `[tiers]`"
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn effective_tier(
        &self,
        tiers: &TierConfig,
        kind: &str,
        name: &str,
    ) -> Option<(ModelTier, agents::DisplayTierSource)> {
        let spec = agents::spec_by_kind(kind)?;
        let launch = spec.launch;
        let defaults = TierConfig::default();
        let mut candidate = name;
        loop {
            let entry = self.user_entry(kind, candidate);
            let builtin = launch
                .builtin_models()
                .iter()
                .find(|builtin| builtin.name == candidate)
                .or_else(|| find_definition_model(launch.builtin_models(), entry?.id.as_deref()?));
            let resolved = self
                .tier_in_rows(tiers, kind, candidate)
                .map(|tier| (tier, agents::DisplayTierSource::Routing))
                .or_else(|| Some((entry?.tier?, agents::DisplayTierSource::ConfigDisplay)))
                .or_else(|| {
                    let name = builtin.map_or(candidate, |builtin| builtin.name);
                    let tier = builtin
                        .and_then(|builtin| builtin.display_tier)
                        .or_else(|| self.tier_in_rows(&defaults, kind, name))?;
                    Some((tier, agents::DisplayTierSource::BuiltinDisplay))
                });
            match resolved {
                Some(found) if candidate == name => return Some(found),
                Some((tier, _)) => return Some((tier, agents::DisplayTierSource::Inherited)),
                None => candidate = split_variant(candidate)?.0,
            }
        }
    }

    pub(super) fn effective_model(
        &self,
        tiers: &TierConfig,
        kind: &str,
        name: &str,
    ) -> Option<EffectiveModel> {
        let spec = agents::spec_by_kind(kind)?;
        let launch = spec.launch;
        let builtin_by_name = launch.builtin_models().iter().find(|b| b.name == name);
        let entry = self.user_entry(kind, name);
        if builtin_by_name.is_none() && entry.is_none() {
            return None;
        }
        let merged = self.merged_entry(kind, name).unwrap_or_default();
        let user_id = merged.id;
        let follows_family =
            builtin_by_name.is_some() && user_id.is_none() && launch.has_dynamic_aliases();
        let id = if user_id.is_some() {
            user_id
        } else if follows_family {
            None
        } else if let Some(b) = builtin_by_name
            && b.id != b.name
        {
            Some(b.id.to_owned())
        } else {
            None
        };
        let tier = self
            .effective_tier(tiers, spec.kind, name)
            .map(|(tier, _)| tier);
        let takes_effort = self.takes_effort(spec.kind, Some(name));
        let effort = if !takes_effort {
            if launch.supports_preset(agents::PresetField::Effort)
                || matches!(merged.effort, Some(EffortSetting::None))
            {
                Some(EffortSetting::None)
            } else {
                None
            }
        } else {
            self.effort_default(spec.kind, Some(name))
                .map(|level| EffortSetting::Level(level.to_owned()))
        };
        let max_effort = self
            .effort_ceiling(spec.kind, Some(name))
            .map(str::to_owned);
        let written = entry
            .map(ModelEntryConfig::written_fields)
            .unwrap_or_default();

        Some(EffectiveModel {
            name: name.to_owned(),
            id,
            tier,
            effort,
            max_effort,
            builtin: builtin_by_name.is_some(),
            follows_family,
            written,
        })
    }

    pub(super) fn effective_models_for_kind(
        &self,
        tiers: &TierConfig,
        kind: &str,
    ) -> Vec<EffectiveModel> {
        let Some(spec) = agents::spec_by_kind(kind) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for builtin in spec.launch.builtin_models() {
            if let Some(model) = self.effective_model(tiers, spec.kind, builtin.name) {
                seen.insert(builtin.name);
                out.push(model);
            }
        }
        if let Some(table) = self.entries.get(spec.kind) {
            for name in table.keys() {
                if !seen.contains(name.as_str())
                    && let Some(model) = self.effective_model(tiers, spec.kind, name)
                {
                    out.push(model);
                }
            }
        }
        out
    }

    pub fn effective_models(&self, tiers: &TierConfig) -> Vec<(&'static str, Vec<EffectiveModel>)> {
        agents::all_definitions()
            .filter_map(|definition| {
                let kind = definition.spec().kind;
                let models = self.effective_models_for_kind(tiers, kind);
                (!models.is_empty()).then_some((kind, models))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
