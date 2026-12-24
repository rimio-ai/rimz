//! Read-only Kimi Wire token spend parser.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agents::non_empty_trimmed;
use crate::agents::pricing::{PriceBook, TokenSplit};
use crate::agents::spending::{
    CachedEntry, SpendCursor, SpendParse, SpendUpdate, price_split, record_unknown_model,
};

use super::wire;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct KimiSpendState {
    request: Option<wire::RequestAttribution>,
}

pub(super) fn parse(path: &Path, resume: Option<&SpendCursor>, prices: &PriceBook) -> SpendParse {
    let from = resume.map_or(0, |cursor| cursor.offset);
    let (records, next) = match wire::try_read_records(path, from) {
        Ok(Some(read)) => read,
        Ok(None) => return SpendParse::stalled(resume),
        Err(error) => {
            return SpendParse {
                read_error: Some(error.kind()),
                ..SpendParse::stalled(resume)
            };
        }
    };
    fold_records(path, &records, next, resume, prices)
}

pub(super) fn parse_snapshot(
    path: &Path,
    snapshot: &wire::WireSnapshot,
    prices: &PriceBook,
) -> SpendParse {
    fold_records(
        path,
        snapshot.records(),
        snapshot.consumed_offset(),
        None,
        prices,
    )
}

fn fold_records(
    path: &Path,
    records: &[wire::WireRecord],
    next: u64,
    resume: Option<&SpendCursor>,
    prices: &PriceBook,
) -> SpendParse {
    let mut state: KimiSpendState = resume.map(SpendCursor::state_as).unwrap_or_default();
    let thread_id = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    let mut entries = Vec::new();
    let mut unknown_models = BTreeMap::new();
    for wire_record in records {
        let record = match &wire_record.event {
            wire::WireEvent::LlmRequest(request) => {
                state.request = Some(request.clone());
                continue;
            }
            wire::WireEvent::Usage(record) => record,
            _ => continue,
        };
        let Some(timestamp) = wire_record.time else {
            continue;
        };
        let usage = &record.usage;
        let fresh = usage.input_other.unwrap_or(0);
        let cache_read = usage.input_cache_read.unwrap_or(0);
        let cache_write = usage.input_cache_creation.unwrap_or(0);
        let output = usage.output.unwrap_or(0);
        let ts_secs = (timestamp / 1_000.0) as u64;
        let split = TokenSplit::new(fresh, output).cached(cache_write, cache_read);
        let priced = non_empty_trimmed(&record.model)
            .filter(|model| prices.price(model).is_some())
            .or_else(|| {
                state
                    .request
                    .as_ref()
                    .and_then(request_model_key)
                    .filter(|model| prices.price(model).is_some())
            })
            .or_else(|| {
                state
                    .request
                    .as_ref()
                    .and_then(|request| request.model.as_deref())
                    .filter(|model| prices.price(model).is_some())
                    .map(ToOwned::to_owned)
            });
        let (model_label, cost_usd) = match priced {
            Some(model) => {
                let cost_usd =
                    price_split(prices, &model, split, ts_secs, &mut unknown_models).unwrap_or(0.0);
                (model, cost_usd)
            }
            None => {
                let Some(unknown_label) = state
                    .request
                    .as_ref()
                    .and_then(|request| request.model_alias.as_deref())
                    .map(wire::normalize_model_alias)
                    .or_else(|| non_empty_trimmed(&record.model))
                else {
                    continue;
                };
                record_unknown_model(&mut unknown_models, &unknown_label, ts_secs);
                (unknown_label, 0.0)
            }
        };
        entries.push(CachedEntry {
            thread_id: thread_id.map(Into::into),
            model: Some(model_label.as_str().into()),
            ..CachedEntry::new(ts_secs, cost_usd, &split)
        });
    }
    SpendParse {
        entries,
        origin: None,
        cursor: SpendCursor::with_state(next, &state),
        unknown_models,
        update: SpendUpdate::Extend,
        read_error: None,
    }
}

fn request_model_key(request: &wire::RequestAttribution) -> Option<String> {
    let provider = request.provider.as_deref().and_then(non_empty_trimmed)?;
    let model = request.model.as_deref().and_then(non_empty_trimmed)?;
    if model.starts_with(&format!("{provider}/")) {
        Some(model)
    } else {
        Some(format!("{provider}/{model}"))
    }
}

pub(super) fn configured_model(login_env: &BTreeMap<String, String>) -> Option<String> {
    let path = super::install::config_path_in(login_env)?;
    configured_model_at(&path)
}

fn configured_model_at(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let root: toml::Table = toml::from_str(&text).ok()?;
    root.get("default_model")
        .and_then(toml::Value::as_str)
        .and_then(non_empty_trimmed)
}
