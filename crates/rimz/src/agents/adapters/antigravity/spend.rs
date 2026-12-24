use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agents::spending::{
    CachedEntry, ResponseTiming, SpendCursor, SpendParse, SpendingSource, iso_to_unix_secs,
    record_unknown_model, response_timing,
};
use crate::agents::transcript_fs::try_read_transcript_lines;
use crate::agents::{
    AgentCost, FieldPatch, LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx,
    LocalSpendFold, PriceBook, TokenSplit, TranscriptStat, pricing,
};

use super::session::{
    BRAIN_DIR, FULL_TRANSCRIPT, GENERATED_DIR, LOGS_DIR, SOURCE_MODEL, SOURCE_SYSTEM,
    TYPE_CHECKPOINT, TYPE_GENERIC, TYPE_PLANNER_RESPONSE,
};

pub(super) fn sources(provider_home: &Path) -> Vec<SpendingSource> {
    SpendingSource::tree(
        provider_home.join(BRAIN_DIR),
        format!("*/{GENERATED_DIR}/{LOGS_DIR}/{FULL_TRANSCRIPT}"),
    )
}

pub(super) fn refresh(
    path: &Path,
    ctx: &LocalContextRefreshCtx<'_>,
) -> Option<LocalContextRefresh> {
    let stat = TranscriptStat::from_path(path)?;
    let same_path = ctx.prior_transcript_path.map(Path::new) == Some(path);
    let prior_fold = same_path.then_some(ctx.prior_spend_fold).flatten();
    let stat_unchanged = same_path && ctx.changed_transcript(stat).is_none();
    if stat_unchanged && !prior_fold.is_some_and(LocalSpendFold::has_unpriced) {
        return None;
    }
    let mut fold = LocalSpendFold::resume(prior_fold, stat.len);
    if let Some(conversation) = conversation_id(path)
        && fold
            .last_message_ids()
            .any(|message_id| !is_current_message_key(message_id, conversation))
    {
        fold = LocalSpendFold::default();
    }
    let mut from = fold.cursor.offset;
    let mut resumed = prior_fold.is_some_and(|prior| prior.cursor.offset == from);
    if resumed && from == stat.len && !fold.has_unpriced() {
        return None;
    }
    let (prices, book_fingerprint) =
        pricing::cached_book_with_fingerprint(ctx.shared_pricing_cache_path);
    if fold.needs_reprice(book_fingerprint.as_deref()) {
        fold = LocalSpendFold::default();
        from = 0;
        resumed = false;
    } else if resumed && (stat_unchanged || from == stat.len) {
        return None;
    }
    let parsed = parse_pass(path, Some(&fold.cursor), &prices);
    if parsed.spend.read_error.is_some() || (resumed && parsed.spend.cursor.offset == from) {
        return None;
    }
    fold.absorb(&parsed.spend.entries);
    fold.record_pricing(
        !parsed.spend.unknown_models.is_empty(),
        book_fingerprint.as_deref(),
    );
    fold.cursor = parsed.spend.cursor;
    if let Some(prior) = prior_fold.filter(|_| !resumed) {
        fold.total_usd = fold.total_usd.max(prior.total_usd);
        fold.input = fold.input.max(prior.input);
        fold.output = fold.output.max(prior.output);
        fold.cache_write = fold.cache_write.max(prior.cache_write);
        fold.cache_read = fold.cache_read.max(prior.cache_read);
    }
    let (model_id, model_display_name, effort) =
        match parsed.observed_model.as_deref().filter(|_| !stat_unchanged) {
            Some(raw) => {
                let (base, effort) = super::split_model_effort(raw);
                (
                    FieldPatch::Set(base.to_owned()),
                    FieldPatch::Clear,
                    effort.map_or(FieldPatch::Clear, |effort| {
                        FieldPatch::Set(effort.to_owned())
                    }),
                )
            }
            None => (FieldPatch::Keep, FieldPatch::Keep, FieldPatch::Keep),
        };
    let cost = (fold.total_usd > 0.0).then(|| AgentCost {
        total_cost_usd: Some(fold.total_usd),
        ..AgentCost::default()
    });
    Some(LocalContextRefresh {
        context: LocalContextPatch {
            model_id,
            model_display_name,
            effort,
            cost: cost.map_or(FieldPatch::Keep, FieldPatch::Set),
            model_yields_to_rich: true,
            ..LocalContextPatch::default()
        },
        transcript_path: Some(path.to_string_lossy().into_owned()),
        transcript_stat: Some(stat),
        model_context_limits_key: None,
        spend_fold: FieldPatch::Set(fold),
    })
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AntigravitySpendState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_model: Option<String>,
}

#[derive(Deserialize)]
struct TokenRow {
    step_index: u64,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "type")]
    record_type: Option<String>,
    created_at: String,
    model: Option<String>,
    input_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

impl TokenRow {
    fn is_model_response(&self) -> bool {
        self.source.as_deref() == Some(SOURCE_MODEL)
            && self.record_type.as_deref() == Some(TYPE_PLANNER_RESPONSE)
    }

    fn is_checkpoint(&self) -> bool {
        self.source.as_deref() == Some(SOURCE_SYSTEM)
            && self.record_type.as_deref() == Some(TYPE_CHECKPOINT)
    }

    fn model(&self) -> Option<&str> {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
    }

    fn token_split(&self) -> TokenSplit {
        TokenSplit::new(self.input_tokens, self.output_tokens).cached(0, self.cache_read_tokens)
    }

    fn pending_ts(&self) -> Option<u64> {
        (self.is_model_response() && self.token_split() != TokenSplit::default())
            .then(|| iso_to_unix_secs(&self.created_at))
            .flatten()
    }
}

#[derive(Deserialize)]
struct FollowerRow {
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "type")]
    record_type: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
}

impl FollowerRow {
    fn end_secs(&self) -> Option<u64> {
        (self.source.as_deref() == Some(SOURCE_MODEL)
            && self.record_type.as_deref() == Some(TYPE_GENERIC))
        .then_some(self.created_at.as_deref())
        .flatten()
        .and_then(iso_to_unix_secs)
    }
}

struct PendingModel {
    row: TokenRow,
    ts_secs: u64,
    start: u64,
    emitted: bool,
}

fn parse_token_row(line: &str) -> Option<TokenRow> {
    if !line.contains(r#""input_tokens""#) {
        return None;
    }
    serde_json::from_str(line).ok()
}

fn follower_end_secs(line: &str) -> Option<u64> {
    if !line.contains(r#""GENERIC""#) {
        return None;
    }
    serde_json::from_str::<FollowerRow>(line)
        .ok()
        .and_then(|row| row.end_secs())
}

struct ParsedTranscript {
    spend: SpendParse,
    observed_model: Option<String>,
}

impl ParsedTranscript {
    fn without_model(spend: SpendParse) -> Self {
        Self {
            spend,
            observed_model: None,
        }
    }
}

pub(super) fn parse(path: &Path, resume: Option<&SpendCursor>, prices: &PriceBook) -> SpendParse {
    parse_pass(path, resume, prices).spend
}

fn parse_pass(path: &Path, resume: Option<&SpendCursor>, prices: &PriceBook) -> ParsedTranscript {
    let from = resume.map_or(0, |cursor| cursor.offset);
    let carried = resume.map_or_else(AntigravitySpendState::default, SpendCursor::state_as);
    let carried_start = carried.pending_start.filter(|&start| start < from);
    let read_from = carried_start.unwrap_or(from);
    let (bytes, next) = match try_read_transcript_lines(path, read_from) {
        Ok(Some(read)) => read,
        Ok(None) => return ParsedTranscript::without_model(SpendParse::stalled(resume)),
        Err(error) => {
            return ParsedTranscript::without_model(SpendParse {
                read_error: Some(error.kind()),
                ..SpendParse::stalled(resume)
            });
        }
    };
    if next <= from {
        return ParsedTranscript::without_model(SpendParse::stalled(resume));
    }
    let Some(conversation) = conversation_id(path) else {
        return ParsedTranscript::without_model(SpendParse {
            cursor: SpendCursor::new(next),
            ..SpendParse::default()
        });
    };
    let mut unknown_models = BTreeMap::new();
    let mut entries = Vec::new();
    let mut pending: Option<PendingModel> = None;
    let mut last_model = carried.last_model;
    let mut observed_model = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let line_start = read_from + pos as u64;
        let (raw_line, line_end, next_pos) = match bytes[pos..].iter().position(|&b| b == b'\n') {
            Some(len) => (
                &bytes[pos..pos + len],
                read_from + (pos + len + 1) as u64,
                pos + len + 1,
            ),
            None => (&bytes[pos..], read_from + bytes.len() as u64, bytes.len()),
        };
        pos = next_pos;
        let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let content_end = line_start + raw_line.len() as u64;
        if raw_line.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(raw_line);

        if line_start < from {
            if carried_start == Some(line_start)
                && (line_end == from || content_end == from)
                && let Some(row) = parse_token_row(&line)
                && let Some(ts_secs) = row.pending_ts()
            {
                pending = Some(PendingModel {
                    row,
                    ts_secs,
                    start: line_start,
                    emitted: true,
                });
            }
            continue;
        }

        if let Some(prev) = pending.take() {
            let timing = follower_end_secs(&line)
                .and_then(|end| end.checked_sub(prev.ts_secs))
                .and_then(|secs| secs.checked_mul(1_000))
                .and_then(|ms| response_timing(prev.row.output_tokens, ms));
            if (!prev.emitted || timing.is_some())
                && let Some(built) = entry(
                    conversation,
                    prev.start,
                    &prev.row,
                    timing,
                    prices,
                    &mut unknown_models,
                )
            {
                entries.push(built);
            }
        }

        let Some(mut row) = parse_token_row(&line) else {
            continue;
        };
        if row.is_model_response()
            && let Some(model) = row.model()
        {
            let model = model.to_owned();
            last_model = Some(model.clone());
            observed_model = Some(model);
        } else if row.is_checkpoint() && row.model().is_none() {
            row.model.clone_from(&last_model);
        }
        if let Some(ts_secs) = row.pending_ts() {
            pending = Some(PendingModel {
                row,
                ts_secs,
                start: line_start,
                emitted: false,
            });
        } else if let Some(built) = entry(
            conversation,
            line_start,
            &row,
            None,
            prices,
            &mut unknown_models,
        ) {
            entries.push(built);
        }
    }

    if let Some(last) = &pending
        && !last.emitted
        && let Some(built) = entry(
            conversation,
            last.start,
            &last.row,
            None,
            prices,
            &mut unknown_models,
        )
    {
        entries.push(built);
    }
    let state = AntigravitySpendState {
        pending_start: pending.map(|last| last.start),
        last_model,
    };
    let cursor = if state.pending_start.is_none() && state.last_model.is_none() {
        SpendCursor::new(next)
    } else {
        SpendCursor::with_state(next, &state)
    };

    ParsedTranscript {
        spend: SpendParse {
            entries,
            cursor,
            unknown_models,
            ..SpendParse::default()
        },
        observed_model,
    }
}

fn conversation_id(path: &Path) -> Option<&str> {
    path.ancestors()
        .nth(3)
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|id| super::session::valid_conversation_id(id))
}

fn is_current_message_key(key: &str, conversation: &str) -> bool {
    let Some(rest) = key
        .strip_prefix(conversation)
        .and_then(|rest| rest.strip_prefix(':'))
    else {
        return false;
    };
    let Some((step, line_start)) = rest.split_once(':') else {
        return false;
    };
    step.parse::<u64>().is_ok() && line_start.parse::<u64>().is_ok()
}

fn entry(
    conversation: &str,
    line_start: u64,
    row: &TokenRow,
    timing: Option<ResponseTiming>,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Option<CachedEntry> {
    let ts_secs = iso_to_unix_secs(&row.created_at)?;
    let split = row.token_split();
    if split == TokenSplit::default() {
        return None;
    }
    let model = row.model();
    let base = model.map(|model| super::split_model_effort(model).0);
    let cost = match (model, base) {
        (Some(raw), Some(base)) => {
            match prices.exact_price(raw).or_else(|| prices.exact_price(base)) {
                Some(price) => price.cost_of(split),
                None => {
                    record_unknown_model(unknown_models, base, ts_secs);
                    0.0
                }
            }
        }
        _ => 0.0,
    };
    Some(CachedEntry {
        message_id: Some(
            format!("{conversation}:{}:{line_start}", row.step_index).into_boxed_str(),
        ),
        thread_id: Some(conversation.into()),
        model: base.map(Into::into),
        timing,
        ..CachedEntry::new(ts_secs, cost, &split)
    })
}
