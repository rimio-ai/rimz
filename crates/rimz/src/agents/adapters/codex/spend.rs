use std::collections::BTreeMap;
use std::path::Path;

use crate::agents::LocalSpendFold;
use crate::agents::pricing::{PriceBook, Pricing, PricingRates, TokenSplit};
use crate::agents::spending::{
    CachedEntry, SpendCursor, SpendParse, SpendUpdate, iso_to_unix_secs, record_unknown_model,
};

mod parse;
#[cfg(test)]
mod tests;

#[cfg(test)]
use parse::{CodexLogEntry, codex_line_kind};
use parse::{CodexSpendState, parse_codex_session};

const INCLUDED_ALLOWANCE_FAST_MULTIPLIER: f64 = 2.5;
const PURCHASED_CREDITS_FAST_MULTIPLIER: f64 = 2.0;

fn pricing_rates(snapshot: Option<&super::rollout::CodexRateLimits<'_>>) -> PricingRates {
    let Some(snapshot) = snapshot.filter(|snapshot| snapshot.is_plan()) else {
        return PricingRates::List;
    };
    let fast_multiplier = if snapshot.has_credits() && snapshot.allowance_exhausted() {
        PURCHASED_CREDITS_FAST_MULTIPLIER
    } else {
        INCLUDED_ALLOWANCE_FAST_MULTIPLIER
    };
    PricingRates::Base { fast_multiplier }
}

pub(super) fn legacy_spend_relative(path: &Path) -> bool {
    path.components().next().is_none_or(|component| {
        !matches!(
            component.as_os_str().to_str(),
            Some(
                "sessions"
                    | "archived_sessions"
                    | ".tmp"
                    | "tmp"
                    | "plugins"
                    | "skills"
                    | "worktrees"
                    | "packages"
                    | "cache"
                    | "log"
                    | crate::agents::account_links::ASIDE_DIR
            )
        )
    })
}

pub(crate) fn parse_codex_spend(
    path: &Path,
    resume: Option<&SpendCursor>,
    prices: &PriceBook,
) -> SpendParse {
    let from_offset = resume.map_or(0, |cursor| cursor.offset);
    let mut state: CodexSpendState = resume.map(SpendCursor::state_as).unwrap_or_default();
    let read = parse_codex_session(path, from_offset, &mut state);
    let read_error = read.as_ref().err().map(std::io::Error::kind);
    let (events, next_offset, update) =
        read.unwrap_or_else(|_| (Vec::new(), from_offset, SpendUpdate::Extend));
    let mut out = Vec::with_capacity(events.len());
    let mut unknown_models = BTreeMap::new();
    for event in events {
        let model = event.model.as_str();
        let uncached_input = event
            .input_tokens
            .saturating_sub(event.cached_input_tokens)
            .saturating_sub(event.cache_write_input_tokens);
        let Some(ts_secs) = iso_to_unix_secs(&event.timestamp) else {
            continue;
        };
        let split = TokenSplit::new(uncached_input, event.output_tokens)
            .cached(event.cache_write_input_tokens, event.cached_input_tokens)
            .fast(event.fast);
        let cost = match prices.price(model) {
            Some(price) => price.cost_of_with_rates(codex_billed_split(price, split), event.rates),
            None => {
                record_unknown_model(&mut unknown_models, model, ts_secs);
                0.0
            }
        };
        out.push(CachedEntry {
            dedup_key: Some(codex_event_dedup_key(&event).into_boxed_str()),
            model: Some(model.into()),
            tool_calls: event.tool_calls.into(),
            timing: event.timing,
            ..CachedEntry::new(ts_secs, cost, &split)
        });
    }
    SpendParse {
        entries: out,
        origin: state.cwd.clone(),
        cursor: SpendCursor::with_state(next_offset, &state),
        unknown_models,
        update,
        read_error,
    }
}

pub(super) fn live_fast_mode(fold: &LocalSpendFold) -> Option<bool> {
    fold.cursor.state_as::<CodexSpendState>().fast
}

pub(super) fn live_fold_needs_token_counter_backfill(fold: &LocalSpendFold) -> bool {
    fold.total_usd > 0.0
        && fold.input == 0
        && fold.output == 0
        && fold.cache_write == 0
        && fold.cache_read == 0
}

pub(crate) fn resume_live_fold(
    path: &Path,
    prior: Option<&LocalSpendFold>,
    file_len: u64,
    prices: &PriceBook,
    book_fingerprint: Option<&str>,
) -> (LocalSpendFold, bool) {
    let mut fold = LocalSpendFold::resume(prior, file_len);
    if live_fold_needs_token_counter_backfill(&fold) || fold.needs_reprice(book_fingerprint) {
        fold = LocalSpendFold::default();
    }
    let parsed = parse_codex_spend(path, Some(&fold.cursor), prices);
    if parsed.update == SpendUpdate::Replace {
        fold = LocalSpendFold::default();
    }
    fold.absorb(&parsed.entries);
    fold.record_pricing(!parsed.unknown_models.is_empty(), book_fingerprint);
    fold.cursor = parsed.cursor;
    (fold, parsed.read_error.is_some())
}

pub(super) fn codex_billed_split(price: Pricing, split: TokenSplit) -> TokenSplit {
    if price.cache_read_explicit {
        split
    } else {
        TokenSplit {
            input: split.input.saturating_add(split.cache_read),
            cache_read: 0,
            ..split
        }
    }
}

fn codex_event_dedup_key(event: &parse::CodexTokenEvent) -> String {
    format!(
        "codex:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        event.timestamp.len(),
        event.timestamp,
        event.model.len(),
        event.model,
        event.input_tokens,
        event.cached_input_tokens,
        event.output_tokens,
        event.reasoning_output_tokens,
        event.total_tokens,
    )
}
