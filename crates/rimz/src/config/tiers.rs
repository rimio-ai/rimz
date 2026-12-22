use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::agents;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Intern,
    Junior,
    Senior,
    Principal,
}

impl ModelTier {
    pub(crate) fn from_model(model: &str) -> Option<Self> {
        model.parse().ok()
    }
}

impl std::str::FromStr for ModelTier {
    type Err = TierError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "intern" => Ok(Self::Intern),
            "junior" => Ok(Self::Junior),
            "senior" => Ok(Self::Senior),
            "principal" => Ok(Self::Principal),
            _ => Err(TierError(unknown_key(value, false))),
        }
    }
}

impl std::fmt::Display for ModelTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Intern => "intern",
            Self::Junior => "junior",
            Self::Senior => "senior",
            Self::Principal => "principal",
        })
    }
}

pub(super) fn relative_effort(effort: &str) -> bool {
    effort
        .strip_prefix(['+', '-'])
        .is_some_and(|steps| !steps.is_empty() && steps.bytes().all(|byte| byte.is_ascii_digit()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierProvenance {
    pub tier: ModelTier,
    pub fell_back: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TierPreference {
    pub model: Option<String>,
    pub family: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TierWalkPass<R = agents::TierSkipReason> {
    Unavailable { model: String, reason: R },
    Unbuildable { model: String, error: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TierPick<R> {
    pub kind: String,
    pub model: String,
    pub used_tier: Option<ModelTier>,
    pub skipped: Vec<(String, R)>,
    pub unbuildable: Vec<agents::TierUnbuildable>,
    pub passes: Vec<TierWalkPass<R>>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TierConfig {
    pub routing: Routing,
    #[serde(flatten)]
    rows: BTreeMap<ModelTier, Vec<String>>,
    #[serde(skip)]
    models: super::models::ModelsConfig,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Routing {
    #[default]
    Fallback,
    Off,
}

impl Default for TierConfig {
    fn default() -> Self {
        Self {
            routing: Routing::Fallback,
            rows: [
                (ModelTier::Intern, vec!["luna", "haiku"]),
                (ModelTier::Junior, vec!["sol", "sonnet"]),
                (ModelTier::Senior, vec!["opus", "astra"]),
                (ModelTier::Principal, vec!["fable"]),
            ]
            .into_iter()
            .map(|(tier, models)| (tier, models.into_iter().map(str::to_owned).collect()))
            .collect(),
            models: super::models::ModelsConfig::default(),
        }
    }
}

impl<'de> Deserialize<'de> for TierConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut rows = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
        let display = rows.remove("display");
        let mut table = Self::default();
        for (key, value) in rows {
            if key == "routing" {
                table.routing = value.try_into().map_err(serde::de::Error::custom)?;
                continue;
            }
            let tier: ModelTier = key
                .parse()
                .map_err(|_| serde::de::Error::custom(unknown_key(&key, true)))?;
            if value.is_table() {
                let models = table.rows[&tier]
                    .iter()
                    .map(|model| format!("{model:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(serde::de::Error::custom(format!(
                    "tiers.{tier} uses the old table form; use {tier} = [{models}], preference first; effort moved to each definition's `effort:`"
                )));
            }
            let models: Vec<String> = value.try_into().map_err(serde::de::Error::custom)?;
            for model in &models {
                if model.trim().is_empty() {
                    return Err(serde::de::Error::custom(format!(
                        "tiers.{tier} has an empty model name; remove it or name a model"
                    )));
                }
            }
            table.rows.insert(tier, models);
        }
        if let Some(value) = display {
            let replacements: Vec<String> = value
                .as_table()
                .into_iter()
                .flat_map(|entries| entries.iter())
                .map(|(model, tier_value)| {
                    let (kind, canonical) = super::models::canonical_display_target(model);
                    let kind = kind.unwrap_or("<kind>");
                    let tier_str = tier_value.as_str().unwrap_or("<tier>");
                    let row_tier = table.rows.iter().find_map(|(&t, models)| {
                        models.iter().any(|m| m == canonical).then_some(t)
                    });
                    if let (Some(row_tier), Ok(written_tier)) =
                        (row_tier, tier_str.parse::<ModelTier>())
                        && row_tier != written_tier
                    {
                        format!(
                            "drop `{model}` (`{canonical}` is already in `tiers.{row_tier}`; move it in `[tiers]` to change its tier)"
                        )
                    } else {
                        let key = super::models::format_toml_key(canonical);
                        format!("under `[models.{kind}]` write `{key} = {{ tier = {tier_str:?} }}`")
                    }
                })
                .collect();
            let detail = if replacements.is_empty() {
                "tiers.display was removed; set `tier` under `[models.<kind>]` instead (for example `argon = { tier = \"principal\" }` under `[models.antigravity]`)".to_owned()
            } else {
                format!("tiers.display was removed; {}", replacements.join("; "))
            };
            return Err(serde::de::Error::custom(detail));
        }
        let mut seen = BTreeMap::new();
        for (tier, models) in &table.rows {
            for model in models {
                if let Some(previous) = seen.insert(model.as_str(), tier) {
                    if previous == tier {
                        return Err(serde::de::Error::custom(format!(
                            "model {model:?} appears more than once in {tier}; keep it once"
                        )));
                    }
                    return Err(serde::de::Error::custom(format!(
                        "model {model:?} appears in both {previous} and {tier}; keep it in one tier"
                    )));
                }
            }
        }
        Ok(table)
    }
}

fn unknown_key(key: &str, config_key: bool) -> String {
    let names =
        &["intern", "junior", "senior", "principal", "routing"][..if config_key { 5 } else { 4 }];
    let nearest = names
        .iter()
        .min_by_key(|name| {
            let mut row: Vec<_> = (0..=name.chars().count()).collect();
            for (i, left) in key.chars().enumerate() {
                let mut diagonal = row[0];
                row[0] = i + 1;
                for (j, right) in name.chars().enumerate() {
                    let above = row[j + 1];
                    row[j + 1] = (diagonal + usize::from(left != right))
                        .min(above + 1)
                        .min(row[j] + 1);
                    diagonal = above;
                }
            }
            row[name.chars().count()]
        })
        .expect("nonempty tier key list");
    format!(
        "unknown tier key {key:?}; did you mean {nearest:?}? Valid keys: {}",
        names.join(", ")
    )
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TierError(pub(super) String);

impl TierConfig {
    pub fn models(&self) -> &super::models::ModelsConfig {
        &self.models
    }

    pub(super) fn attach_models(
        &mut self,
        models: super::models::ModelsConfig,
    ) -> Result<(), String> {
        models.validate_against_tiers(self)?;
        self.models = models;
        Ok(())
    }

    pub fn tier_for_model(&self, kind: &str, model: &str) -> Option<ModelTier> {
        self.rows.iter().find_map(|(tier, row)| {
            row.iter()
                .any(|entry| self.models.infer_kind(entry) == Some(kind) && entry == model)
                .then_some(*tier)
        })
    }

    pub fn entries(
        &self,
        tier: ModelTier,
    ) -> impl Iterator<Item = (ModelTier, Option<&'static str>, &str)> {
        self.rows.range(tier..).flat_map(move |(tier, row)| {
            row.iter()
                .map(move |model| (*tier, self.models.infer_kind(model), model.as_str()))
        })
    }

    pub(super) fn walk<'a, R: Clone>(
        &self,
        tier: ModelTier,
        preference: &TierPreference,
        pinned: Option<agents::Runtime>,
        unbuildable: impl Fn(&str) -> Option<&'a str>,
        mut unavailable: impl FnMut(&str, &str) -> Option<R>,
    ) -> Result<TierPick<R>, TierError> {
        let mut first = None;
        let mut skipped = Vec::new();
        let mut build_passes = Vec::new();
        let mut passes = Vec::new();
        let mut refused = BTreeMap::new();
        let engine = pinned
            .map(agents::Runtime::kind)
            .or(preference.family.as_deref())
            .filter(|kind| agents::runs_other_providers_models(kind));
        for (candidate_tier, row) in self.rows.range(tier..) {
            let mut entries: Vec<_> = row.iter().collect();
            entries.sort_by_key(|model| {
                let kind = self.models.infer_kind(model);
                let exact = *candidate_tier == tier && preference.model.as_ref() == Some(*model);
                if exact {
                    0
                } else if engine.is_none()
                    && (*candidate_tier != tier || preference.model.is_none())
                    && preference.family.as_deref() == kind
                {
                    1
                } else {
                    2
                }
            });
            for model in entries {
                let Some(kind) = (match pinned {
                    Some(harness) => harness
                        .runs_tier_model(model, &self.models)
                        .then(|| harness.kind()),
                    None => engine.or_else(|| self.models.infer_kind(model)),
                }) else {
                    continue;
                };
                if let Some(error) = unbuildable(kind) {
                    refused.insert(kind.to_owned(), error);
                    build_passes.push(agents::TierUnbuildable {
                        model: model.clone(),
                        error: error.to_owned(),
                    });
                    passes.push(TierWalkPass::Unbuildable {
                        model: model.clone(),
                        error: error.to_owned(),
                    });
                    continue;
                }
                let used_tier = (*candidate_tier != tier).then_some(*candidate_tier);
                if self.routing == Routing::Fallback
                    && let Some(reason) = unavailable(kind, model)
                {
                    if first.is_none() {
                        first = Some((
                            kind.to_owned(),
                            model.clone(),
                            used_tier,
                            build_passes.len(),
                            passes.len(),
                        ));
                    }
                    passes.push(TierWalkPass::Unavailable {
                        model: model.clone(),
                        reason: reason.clone(),
                    });
                    skipped.push((model.clone(), reason));
                    continue;
                }
                return Ok(TierPick {
                    kind: kind.to_owned(),
                    model: model.clone(),
                    used_tier,
                    skipped,
                    unbuildable: build_passes,
                    passes,
                });
            }
        }
        if let Some((kind, model, used_tier, build_pass_count, first_pass_index)) = first {
            build_passes.truncate(build_pass_count);
            passes.remove(first_pass_index);
            return Ok(TierPick {
                kind,
                model,
                used_tier,
                skipped: Vec::new(),
                unbuildable: build_passes,
                passes,
            });
        }
        let reasons: String = refused
            .iter()
            .map(|(kind, reason)| format!("; {kind}: {reason}"))
            .collect();
        Err(TierError(format!(
            "no eligible model at tier {tier} or above{reasons}"
        )))
    }
}

#[cfg(test)]
mod tests;
