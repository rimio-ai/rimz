use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Deserialize;

use super::payloads::normalized_generated_output;
use crate::agents::context::reading::{
    ContextReading, Occupancy, OccupancyMeasure, positive_window,
};
use crate::agents::context::{AgentContext, AgentCost, AgentTokenUsage, CostCoverage};
use crate::agents::pricing::PriceBook;
use crate::agents::transcript_fs::{
    deserialize_optional_f64_lossy, deserialize_optional_object_lossy,
    deserialize_optional_u64_lossy,
};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct StatuslinePayload {
    pub(super) session_id: Option<String>,
    version: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    model: Option<Model>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    context_window: Option<ContextWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    metrics: Option<Metrics>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    vim: Option<Vim>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Model {
    display_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ContextWindow {
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    context_window_size: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_f64_lossy")]
    used_percentage: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    current_usage: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Metrics {
    #[serde(deserialize_with = "deserialize_models_lossy")]
    models: BTreeMap<String, ModelMetrics>,
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    files: Option<FileMetrics>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelMetrics {
    #[serde(default, deserialize_with = "deserialize_optional_object_lossy")]
    tokens: Option<ModelTokens>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelTokens {
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    prompt: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    completion: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    total: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    cached: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    thoughts: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FileMetrics {
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    total_lines_added: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_lossy")]
    total_lines_removed: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Vim {
    mode: Option<String>,
}

fn deserialize_models_lossy<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, ModelMetrics>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let Some(models) = value.as_object() else {
        return Ok(BTreeMap::new());
    };
    Ok(models
        .iter()
        .filter_map(|(model, value)| {
            Deserialize::deserialize(value)
                .ok()
                .map(|metrics| (model.clone(), metrics))
        })
        .collect())
}

impl ModelTokens {
    fn priced_tokens(&self) -> Option<(u64, u64, u64)> {
        let cached = self.cached.unwrap_or(0);
        let input = self.prompt.unwrap_or(0).saturating_sub(cached);
        let output =
            normalized_generated_output(self.prompt, self.completion, self.thoughts, self.total)
                .unwrap_or(0);
        (input > 0 || output > 0 || cached > 0).then_some((input, output, cached))
    }
}

pub(super) fn strip_provider_decoration(model: &str) -> &str {
    let model = model.trim();
    model
        .strip_prefix('[')
        .and_then(|rest| rest.find(']').map(|end| rest[end + 1..].trim_start()))
        .filter(|suffix| !suffix.is_empty())
        .unwrap_or(model)
}

fn model_display_name(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let model = strip_provider_decoration(&value);
        (!model.is_empty()).then(|| model.to_owned())
    })
}

pub(super) fn has_observed_context(context: &AgentContext) -> bool {
    context.model_display_name.is_some()
        || context.vim_mode.is_some()
        || context.agent_version.is_some()
        || context.cost.is_some()
        || context.tokens.is_some()
}

impl StatuslinePayload {
    pub(super) fn cost(&self, prices: &dyn Fn() -> std::sync::Arc<PriceBook>) -> Option<AgentCost> {
        let prices = std::cell::LazyCell::new(prices);
        let mut total_cost_usd = 0.0;
        for (model, metrics) in self
            .metrics
            .as_ref()
            .into_iter()
            .flat_map(|metrics| &metrics.models)
        {
            let Some(tokens) = metrics.tokens.as_ref() else {
                continue;
            };
            let Some((input, output, cached)) = tokens.priced_tokens() else {
                continue;
            };
            let price = prices.price(strip_provider_decoration(model))?;
            let cost = price.session_cost(input, output, 0, cached);
            if !cost.is_finite() {
                return None;
            }
            total_cost_usd += cost;
        }
        (total_cost_usd.is_finite() && total_cost_usd > 0.0).then(|| AgentCost {
            total_cost_usd: Some(total_cost_usd),
            coverage: CostCoverage::Session,
            ..AgentCost::default()
        })
    }

    pub(super) fn into_context(self, source: &str, observed_at: Timestamp) -> AgentContext {
        let context_window = self.context_window.unwrap_or_default();
        let window = context_window.context_window_size;
        let raw_pct = context_window
            .used_percentage
            .filter(|pct| pct.is_finite())
            .map(|pct| pct.clamp(0.0, 100.0));
        let occupancy = context_window
            .current_usage
            .map(Occupancy::tokens)
            .or_else(|| raw_pct.and_then(Occupancy::percent));
        let companion = raw_pct.filter(|_| {
            positive_window(window).is_none() && context_window.current_usage.is_some()
        });
        let reading = occupancy.map(|occ| {
            ContextReading::occupancy_only(occ, OccupancyMeasure::CallInput, observed_at)
                .with_optional_companion_percent(companion)
        });
        let tokens = match reading {
            Some(reading) => {
                Some(AgentTokenUsage::from_reading(reading).with_context_window(window))
            }
            None if window.is_some() => {
                Some(AgentTokenUsage::default().with_context_window(window))
            }
            None => None,
        };
        let files = self
            .metrics
            .and_then(|metrics| metrics.files)
            .unwrap_or_default();
        let cost =
            (files.total_lines_added.is_some() || files.total_lines_removed.is_some()).then(|| {
                AgentCost {
                    total_lines_added: files.total_lines_added,
                    total_lines_removed: files.total_lines_removed,
                    ..AgentCost::default()
                }
            });
        AgentContext {
            model_display_name: model_display_name(self.model.and_then(|model| model.display_name)),
            vim_mode: self.vim.and_then(|vim| vim.mode),
            agent_version: self.version,
            cost,
            tokens,
            ..AgentContext::new(source, observed_at)
        }
    }
}
