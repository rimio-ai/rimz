//! Read-only, sidebar-safe DeepSeek `dsh` v4 session-log spend parser.
//!
//! Both live card refresh and settled fleet walks fold records through
//! [`fold_log`]. Every `dsh` `TokenUsage` reports disjoint buckets
//! (`inputTokens` excludes both `cacheReadTokens` and `cacheWriteTokens`, verified
//! in `@deepseek-ai/dsh-llm/lib/types/types.d.ts` and `dsh-llm-deepseek`). Both
//! official dsh routes (`deepseek-official` API key and `deepseek-account`
//! sign-in) are metered API spend priced in USD through RimZ's shared
//! [`PriceBook`] at DeepSeek's standard (peak) list rate, with `cacheWriteTokens`
//! billed at the input (cache-miss) rate on DeepSeek routes because the book's
//! DeepSeek rows carry `cache_creation_input_token_cost: 0.0`. Off-peak calls
//! bill at half peak rate and CNY wallets bill at separate CNY rates (not the
//! USD rates converted), so dollar figures are peak list-rate API spend rather
//! than the actual wallet charge.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::capabilities::LaunchCapability;
use crate::agents::pricing::{self, PriceBook, TokenSplit, scoped_model_key};
use crate::agents::spending::{
    CachedEntry, SpendCursor, SpendParse, SpendUpdate, SpendingSource, SpendingSourceTree,
    is_priceable_model_name, origin_path, record_unknown_model, session_entries,
};
use crate::agents::turns::TurnRecord;
use crate::agents::{
    AgentCost, LocalSpendFold, TranscriptCompanionStat, TranscriptMessage, TranscriptStat,
};

use super::log::{
    PLAIN_LOG_FILENAME, RecordKind, SessionHeader, SessionLog, TokenUsage, ZSTD_LOG_FILENAME,
    read_session_header, read_session_log, read_session_log_result, resolve_log_path,
};
use super::session::{DirCheck, encode_segment, validated_child_dir, validated_entry_dir};

const MAX_LINEAGE_DEPTH: usize = 32;
const MAX_LIVE_CHILDREN: usize = 512;

/// Descendant child session ids persisted inside `LocalSpendFold.cursor` so
/// unchanged live ticks can stat only known children without directory scans.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct LiveSpendState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) child_ids: Vec<String>,
}

pub(super) struct FoldedSpend {
    pub(super) entries: Vec<CachedEntry>,
    pub(super) unknown_models: BTreeMap<String, u64>,
    pub(super) own_child_ids: Vec<String>,
}

pub(super) fn spending_sources(login_env: &BTreeMap<String, String>) -> Vec<SpendingSource> {
    let Some(home) = super::DeepSeekAdapter.config_home(login_env) else {
        return Vec::new();
    };
    let root = home.join("sessions");
    let trees = [ZSTD_LOG_FILENAME, PLAIN_LOG_FILENAME]
        .into_iter()
        .filter_map(|name| SpendingSourceTree::new(root.clone(), format!("*/*/{name}")))
        .collect::<Vec<_>>();
    if trees.is_empty() {
        Vec::new()
    } else {
        vec![SpendingSource::group(trees)]
    }
}

/// Cold-fold one DeepSeek v4 session log (`session.v4.jsonl[.zstd]`) into cached
/// spend entries and replace that file's entry set atomically.
///
/// Logs are multi-frame concatenated Zstandard streams (or plain JSONL) decoded
/// whole via [`super::log::read_session_log_result`]. Every valid parse stamps
/// `anchor = Some(1)` so `refresh_decision` retains `resume` across same-size or
/// shorter rewrites; empty or invalid-header reads while `resume.is_some()` stall
/// instead of wiping cached spend.
pub(super) fn parse(path: &Path, resume: Option<&SpendCursor>, prices: &PriceBook) -> SpendParse {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => {
            return SpendParse {
                read_error: Some(error.kind()),
                ..SpendParse::stalled(resume)
            };
        }
    };
    if meta.file_type().is_dir() {
        return SpendParse {
            read_error: Some(io::ErrorKind::IsADirectory),
            ..SpendParse::stalled(resume)
        };
    }
    if !meta.file_type().is_file() {
        return SpendParse {
            read_error: Some(io::ErrorKind::InvalidInput),
            ..SpendParse::stalled(resume)
        };
    }
    let len = meta.len();
    if len == 0 {
        return empty_or_stalled(resume, 0);
    }

    parse_log_result(path, len, resume, prices, read_session_log_result(path))
}

fn parse_log_result(
    path: &Path,
    len: u64,
    resume: Option<&SpendCursor>,
    prices: &PriceBook,
    decoded: io::Result<SessionLog>,
) -> SpendParse {
    let session_log = match decoded {
        Ok(log) => log,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            return empty_or_stalled(resume, len);
        }
        Err(error) => {
            return SpendParse {
                read_error: Some(error.kind()),
                ..SpendParse::stalled(resume)
            };
        }
    };
    if resume.is_some_and(|cursor| len < cursor.offset) && session_log.has_torn_tail() {
        return SpendParse::stalled(resume);
    }

    let thread_id = root_thread_id(path, &session_log.header);
    let folded = fold_log(&session_log, &thread_id, prices);
    let origin = session_log
        .header
        .cwd
        .as_deref()
        .and_then(Path::to_str)
        .and_then(|cwd| origin_path(Some(cwd)));

    SpendParse {
        entries: folded.entries,
        origin,
        cursor: anchored_cursor(len),
        unknown_models: folded.unknown_models,
        update: SpendUpdate::Replace,
        read_error: None,
    }
}

/// Shared fold over one decoded `SessionLog` used by both settled (`parse`) and
/// live (`fold_live_session`) spend paths.
pub(super) fn fold_log(log: &SessionLog, thread_id: &str, prices: &PriceBook) -> FoldedSpend {
    let own_from = own_seq_start(log);
    let is_own = |seq: u64| own_from.is_some_and(|start| seq >= start);
    let is_sidechain = log.header.is_child();

    let mut route_provider: Option<&str> = None;
    let mut route_model: Option<&str> = None;
    let mut entries = Vec::new();
    let mut unknown_models = BTreeMap::new();
    let mut own_child_ids = Vec::new();

    for record in log.records_from(0) {
        let ts_secs = record.time.as_second().max(0) as u64;
        match &record.kind {
            RecordKind::SubagentDescriptor { provider, model }
            | RecordKind::ModelSelection {
                provider, model, ..
            }
            | RecordKind::RequestHeader {
                provider, model, ..
            }
            | RecordKind::RequestContext {
                provider, model, ..
            } => {
                if let Some(provider) = provider.as_deref() {
                    route_provider = Some(provider);
                }
                if let Some(model) = model.as_deref() {
                    route_model = Some(model);
                }
            }
            RecordKind::SubagentCatalog { child_id } => {
                if is_own(record.seq) && !own_child_ids.contains(child_id) {
                    own_child_ids.push(child_id.clone());
                }
            }
            RecordKind::AssistantMessage {
                message_id,
                provider,
                model,
                usage,
                ..
            } => {
                if let Some(provider) = provider.as_deref() {
                    route_provider = Some(provider);
                }
                if let Some(model) = model.as_deref() {
                    route_model = Some(model);
                }
                if is_own(record.seq)
                    && let Some(usage) = *usage
                {
                    let dedup_key = match message_id.as_deref() {
                        Some(id) => format!("deepseek:msg:{id}"),
                        None => format!("deepseek:{}:seq:{}", log.header.id, record.seq),
                    };
                    if let Some(entry) = build_entry(
                        ts_secs,
                        usage,
                        provider.as_deref().or(route_provider),
                        model.as_deref().or(route_model),
                        thread_id,
                        is_sidechain,
                        dedup_key,
                        prices,
                        &mut unknown_models,
                    ) {
                        entries.push(entry);
                    }
                }
            }
            RecordKind::AssistantAttempt { usage } => {
                if is_own(record.seq)
                    && let Some(usage) = *usage
                {
                    let dedup_key = format!("deepseek:{}:seq:{}", log.header.id, record.seq);
                    if let Some(entry) = build_entry(
                        ts_secs,
                        usage,
                        route_provider,
                        route_model,
                        thread_id,
                        is_sidechain,
                        dedup_key,
                        prices,
                        &mut unknown_models,
                    ) {
                        entries.push(entry);
                    }
                }
            }
            RecordKind::CompactionSummary {
                compaction_id,
                provider,
                model,
                usage,
            } => {
                // Summarization may run on a separate model without switching the chat route.
                if is_own(record.seq)
                    && let Some(usage) = *usage
                {
                    let dedup_key = match compaction_id.as_deref() {
                        Some(id) => format!("deepseek:cmp:{id}"),
                        None => format!("deepseek:{}:seq:{}", log.header.id, record.seq),
                    };
                    if let Some(entry) = build_entry(
                        ts_secs,
                        usage,
                        provider.as_deref().or(route_provider),
                        model.as_deref().or(route_model),
                        thread_id,
                        is_sidechain,
                        dedup_key,
                        prices,
                        &mut unknown_models,
                    ) {
                        entries.push(entry);
                    }
                }
            }
            RecordKind::TurnStart
            | RecordKind::TurnEnd { .. }
            | RecordKind::ApprovalAsked { .. }
            | RecordKind::ApprovalDecided { .. }
            | RecordKind::ToolCall { .. }
            | RecordKind::ToolResult { .. }
            | RecordKind::UserMessage { .. }
            | RecordKind::SessionEndSeed { .. } => {}
        }
    }

    FoldedSpend {
        entries,
        unknown_models,
        own_child_ids,
    }
}

pub(super) fn session_spend_transcripts(
    session_id: &str,
    prior_path: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> Vec<PathBuf> {
    let Some(main) = super::session::session_transcript(session_id, prior_path, login_env) else {
        return Vec::new();
    };
    let mut paths = vec![main.clone()];
    paths.extend(descendant_subagent_logs(&main, session_id));
    paths
}

pub(super) fn session_turns(
    path: &Path,
    messages: &[TranscriptMessage],
    entries: &[CachedEntry],
    session_id: &str,
    session_open: bool,
    prices: &PriceBook,
) -> Vec<TurnRecord> {
    let children = descendant_subagent_logs(path, session_id);
    if children.is_empty() {
        return crate::agents::turns::session_turns(messages, entries, session_id, session_open);
    }
    let mut combined = entries.to_vec();
    for child_path in children {
        combined.extend(parse(&child_path, None, prices).entries);
    }
    crate::agents::turns::session_turns(messages, &combined, session_id, session_open)
}

fn merge_companion_stat(total: &mut Option<TranscriptCompanionStat>, next: TranscriptStat) {
    let next = TranscriptCompanionStat::from(next);
    match total {
        Some(acc) => {
            acc.len = acc.len.saturating_add(next.len);
            (acc.mtime_secs, acc.mtime_nanos) =
                (acc.mtime_secs, acc.mtime_nanos).max((next.mtime_secs, next.mtime_nanos));
        }
        None => *total = Some(next),
    }
}

/// Combined companion stat for already-known descendant child session logs.
/// Performs no directory enumeration or file opens.
pub(super) fn companion_stat(
    main_path: &Path,
    child_ids: &[String],
) -> Option<TranscriptCompanionStat> {
    if child_ids.is_empty() {
        return None;
    }
    let (bucket, canonical_bucket) = canonical_bucket_dir(main_path)?;
    let mut total = None;
    for child_id in child_ids {
        if let Some(child_path) = resolve_bucket_session_log(&bucket, &canonical_bucket, child_id)
            && let Some(stat) = TranscriptStat::from_path(&child_path)
        {
            merge_companion_stat(&mut total, stat);
        }
    }
    total
}

/// Fold live cumulative spend for `main_log` plus any `subagent/catalog`
/// descendant logs, loading the shared price book only when billable activity or
/// cataloged subagents exist.
pub(super) fn fold_live_session(
    main_path: &Path,
    main_log: &SessionLog,
    main_len: u64,
    pricing_cache_path: &Path,
) -> (
    LocalSpendFold,
    Option<AgentCost>,
    Option<TranscriptCompanionStat>,
) {
    if !has_own_spend_or_children(main_log) {
        return (LocalSpendFold::default(), None, None);
    }
    let (prices, book_fingerprint) = pricing::cached_book_with_fingerprint(pricing_cache_path);
    fold_live_session_with_book(
        main_path,
        main_log,
        main_len,
        &prices,
        book_fingerprint.as_deref(),
    )
}

pub(super) fn fold_live_session_with_book(
    main_path: &Path,
    main_log: &SessionLog,
    main_len: u64,
    prices: &PriceBook,
    book_fingerprint: Option<&str>,
) -> (
    LocalSpendFold,
    Option<AgentCost>,
    Option<TranscriptCompanionStat>,
) {
    let root_id = main_log.header.id.as_str();
    let root_folded = fold_log(main_log, root_id, prices);
    let mut all_entries = root_folded.entries;
    let mut has_unknown = !root_folded.unknown_models.is_empty();

    let mut visited = HashSet::from([root_id.to_owned()]);
    let mut queue = VecDeque::<(String, String, usize)>::new();
    let mut known_child_ids = Vec::new();
    for child_id in root_folded.own_child_ids {
        if visited.insert(child_id.clone()) && known_child_ids.len() < MAX_LIVE_CHILDREN {
            known_child_ids.push(child_id.clone());
            queue.push_back((root_id.to_owned(), child_id, 1));
        }
    }

    let mut companion = None;
    if let Some((bucket, canonical_bucket)) = (!queue.is_empty())
        .then(|| canonical_bucket_dir(main_path))
        .flatten()
    {
        while let Some((parent_id, child_id, depth)) = queue.pop_front() {
            let Some(child_path) =
                resolve_bucket_session_log(&bucket, &canonical_bucket, &child_id)
            else {
                continue;
            };
            // Stat each child before reading so an append during or after the read
            // invalidates the saved companion stat on the next tick instead of being skipped.
            if let Some(child_stat) = TranscriptStat::from_path(&child_path) {
                merge_companion_stat(&mut companion, child_stat);
            }
            let Some(child_log) = read_session_log(&child_path) else {
                continue;
            };
            if child_log.header.id != child_id
                || !child_log.header.is_child()
                || child_log.header.parent_session.as_deref() != Some(parent_id.as_str())
            {
                continue;
            }
            let child_folded = fold_log(&child_log, root_id, prices);
            all_entries.extend(child_folded.entries);
            has_unknown |= !child_folded.unknown_models.is_empty();
            if depth < MAX_LINEAGE_DEPTH {
                for grand_id in child_folded.own_child_ids {
                    if visited.insert(grand_id.clone()) && known_child_ids.len() < MAX_LIVE_CHILDREN
                    {
                        known_child_ids.push(grand_id.clone());
                        queue.push_back((child_id.clone(), grand_id, depth + 1));
                    }
                }
            }
        }
    }

    known_child_ids.sort();
    let mut fold = LocalSpendFold::default();
    for entry in session_entries(&all_entries, root_id) {
        fold.absorb(std::slice::from_ref(entry));
    }
    fold.record_pricing(has_unknown, book_fingerprint);
    fold.cursor = if known_child_ids.is_empty() {
        SpendCursor::new(main_len)
    } else {
        SpendCursor::with_state(
            main_len,
            &LiveSpendState {
                child_ids: known_child_ids.clone(),
            },
        )
    };
    let cost = (fold.total_usd.is_finite() && fold.total_usd > 0.0).then(|| AgentCost {
        total_cost_usd: Some(fold.total_usd),
        ..AgentCost::default()
    });
    (fold, cost, companion)
}

/// First `seq` belonging to this session itself (`None` while a seeded log has
/// not closed its inherited prefix with `session/end-seed { inherited: true }`).
fn own_seq_start(log: &SessionLog) -> Option<u64> {
    let last_inherited = log
        .records_from(0)
        .iter()
        .rev()
        .find_map(|record| match record.kind {
            RecordKind::SessionEndSeed { inherited: true } => Some(record.seq),
            _ => None,
        });
    match last_inherited {
        Some(cut) => cut.checked_add(1),
        None if log.header.is_seeded => None,
        None => Some(0),
    }
}

fn has_own_spend_or_children(log: &SessionLog) -> bool {
    let Some(start) = own_seq_start(log) else {
        return false;
    };
    log.records_from(start).iter().any(|record| {
        matches!(
            record.kind,
            RecordKind::AssistantMessage {
                usage: Some(usage),
                ..
            } | RecordKind::AssistantAttempt { usage: Some(usage) }
                | RecordKind::CompactionSummary {
                    usage: Some(usage),
                    ..
                } if !usage.is_empty()
        ) || matches!(record.kind, RecordKind::SubagentCatalog { .. })
    })
}

fn empty_or_stalled(resume: Option<&SpendCursor>, len: u64) -> SpendParse {
    if resume.is_some() {
        SpendParse::stalled(resume)
    } else {
        SpendParse {
            cursor: anchored_cursor(len),
            update: SpendUpdate::Replace,
            ..SpendParse::default()
        }
    }
}

fn anchored_cursor(len: u64) -> SpendCursor {
    let mut cursor = SpendCursor::new(len);
    cursor.anchor = Some(1);
    cursor
}

#[expect(clippy::too_many_arguments)]
fn build_entry(
    ts_secs: u64,
    usage: TokenUsage,
    provider: Option<&str>,
    model: Option<&str>,
    thread_id: &str,
    is_sidechain: bool,
    dedup_key: String,
    prices: &PriceBook,
    unknown_models: &mut BTreeMap<String, u64>,
) -> Option<CachedEntry> {
    if usage.is_empty() {
        return None;
    }
    let input = usage.input_tokens;
    let output = usage.output_tokens;
    let cache_read = usage.cache_read_tokens.unwrap_or(0);
    let cache_write = usage.cache_write_tokens.unwrap_or(0);
    let raw_split = TokenSplit::new(input, output).cached(cache_write, cache_read);
    let model = model.map(str::trim).filter(|value| !value.is_empty());

    let cost_usd = match model.filter(|name| is_priceable_model_name(name)) {
        Some(model_name) => {
            let candidates = price_candidates(model_name, provider);
            // DeepSeek has no distinct cache-write rate and bills cache-miss input
            // (including `cacheWriteTokens`) at the input rate; the book's DeepSeek
            // rows set `cache_creation_input_token_cost: 0.0`.
            let pricing_split = if is_deepseek_provider(provider) {
                TokenSplit::new(input.saturating_add(cache_write), output).cached(0, cache_read)
            } else {
                raw_split
            };
            let resolved = candidates
                .iter()
                .find_map(|candidate| prices.exact_price(candidate))
                .or_else(|| {
                    candidates
                        .iter()
                        .find_map(|candidate| prices.price(candidate))
                });
            match resolved {
                Some(price) => {
                    let cost = price.cost_of(pricing_split);
                    if cost.is_finite() && cost > 0.0 {
                        cost
                    } else {
                        0.0
                    }
                }
                None => {
                    for candidate in &candidates {
                        record_unknown_model(unknown_models, candidate, ts_secs);
                    }
                    0.0
                }
            }
        }
        None => 0.0,
    };

    Some(CachedEntry {
        dedup_key: Some(dedup_key.into_boxed_str()),
        thread_id: Some(thread_id.into()),
        is_sidechain,
        model: model.map(Into::into),
        ..CachedEntry::new(ts_secs, cost_usd, &raw_split)
    })
}

fn is_deepseek_provider(provider: Option<&str>) -> bool {
    matches!(
        provider.map(str::trim).filter(|value| !value.is_empty()),
        None | Some("deepseek" | "deepseek-official" | "deepseek-account" | "deepseek-vision")
    )
}

fn price_candidates(model: &str, provider: Option<&str>) -> Vec<String> {
    let model = model.trim();
    if model.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if is_deepseek_provider(provider) {
        if let Some(bare) = model.strip_prefix("deepseek/") {
            push_unique(&mut out, model.to_owned());
            push_unique(&mut out, bare.to_owned());
        } else if model.contains('/') {
            push_unique(&mut out, model.to_owned());
        } else {
            push_unique(&mut out, format!("deepseek/{model}"));
            push_unique(&mut out, model.to_owned());
        }
    } else if let Some(provider) = provider.map(str::trim).filter(|value| !value.is_empty()) {
        let scoped = scoped_model_key(provider, model);
        let prefix = format!("{}/", provider.replace('-', "_"));
        if !model.starts_with(&prefix) {
            push_unique(&mut out, scoped);
        }
        push_unique(&mut out, model.to_owned());
    } else {
        push_unique(&mut out, model.to_owned());
    }
    out
}

fn push_unique(out: &mut Vec<String>, value: String) {
    if !value.is_empty() && !out.contains(&value) {
        out.push(value);
    }
}

/// Walk `origin: "subagent"` headers inside the same project bucket to find the
/// non-subagent session (root or `/fork`) that owns this child's spend.
fn root_thread_id(path: &Path, header: &SessionHeader) -> String {
    if !header.is_child() {
        return header.id.clone();
    }
    let Some(mut next_parent) = header.parent_session.clone() else {
        return header.id.clone();
    };
    let bucket = canonical_bucket_dir(path);
    let mut visited = HashSet::from([header.id.clone()]);
    let mut owner = header.id.clone();
    for _ in 0..MAX_LINEAGE_DEPTH {
        if !visited.insert(next_parent.clone()) {
            break;
        }
        owner = next_parent.clone();
        let Some((bucket_dir, canonical_bucket)) = bucket.as_ref() else {
            break;
        };
        let Some(parent_log) =
            resolve_bucket_session_log(bucket_dir, canonical_bucket, &next_parent)
        else {
            break;
        };
        let Some(parent_header) = read_session_header(&parent_log) else {
            break;
        };
        if parent_header.id != next_parent || !parent_header.is_child() {
            break;
        }
        let Some(grandparent) = parent_header.parent_session else {
            break;
        };
        next_parent = grandparent;
    }
    owner
}

/// Discover every descendant `origin: "subagent"` session log in `main_path`'s
/// project bucket whose subagent ancestry reaches `root_id`.
fn descendant_subagent_logs(main_path: &Path, root_id: &str) -> Vec<PathBuf> {
    let Some((bucket, canonical_bucket)) = canonical_bucket_dir(main_path) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&bucket) else {
        return Vec::new();
    };
    let mut children = HashMap::<String, (String, PathBuf)>::new();
    for entry in entries.filter_map(Result::ok) {
        if !matches!(
            validated_entry_dir(&entry, &canonical_bucket),
            DirCheck::Valid(_)
        ) {
            continue;
        }
        let Some(candidate) = resolve_log_path(&entry.path()) else {
            continue;
        };
        if candidate == main_path {
            continue;
        }
        let Some(header) = read_session_header(&candidate) else {
            continue;
        };
        if header.is_child()
            && let Some(parent_id) = header.parent_session
        {
            children.insert(header.id, (parent_id, candidate));
        }
    }

    let mut matched = Vec::new();
    for (child_id, (_, path)) in &children {
        if subagent_belongs_to(child_id, root_id, &children) {
            matched.push(path.clone());
        }
    }
    matched.sort();
    matched.dedup();
    matched
}

fn subagent_belongs_to(
    child_id: &str,
    root_id: &str,
    children: &HashMap<String, (String, PathBuf)>,
) -> bool {
    let mut visited = HashSet::from([child_id]);
    let mut current = child_id;
    for _ in 0..MAX_LINEAGE_DEPTH {
        let Some((parent_id, _)) = children.get(current) else {
            return false;
        };
        if parent_id == root_id {
            return true;
        }
        if !visited.insert(parent_id.as_str()) {
            return false;
        }
        current = parent_id.as_str();
    }
    false
}

fn canonical_bucket_dir(log_path: &Path) -> Option<(PathBuf, PathBuf)> {
    let bucket = log_path.parent()?.parent()?.to_path_buf();
    let canonical = fs::canonicalize(&bucket).ok()?;
    Some((bucket, canonical))
}

fn resolve_bucket_session_log(
    bucket: &Path,
    canonical_bucket: &Path,
    session_id: &str,
) -> Option<PathBuf> {
    let encoded = encode_segment(session_id)?;
    let dir = bucket.join(encoded);
    matches!(
        validated_child_dir(&dir, canonical_bucket),
        DirCheck::Valid(_)
    )
    .then(|| resolve_log_path(&dir))
    .flatten()
}

#[cfg(test)]
pub(super) fn spend_fixture() -> crate::agents::SpendFixture {
    const BODY: &str = concat!(
        r#"{"type":"session","version":4,"id":"sess-spend","createdAt":1760000000000,"cwd":"/workspace/project","isSeeded":false,"delegationDepth":0}"#,
        "\n",
        r#"{"type":"request/header","seq":0,"time":1760000001000,"data":{"header":{"config":{"provider":"deepseek-account","model":"deepseek-flash","reasoningEffort":"max"}},"reason":"initial"}}"#,
        "\n",
        r#"{"type":"assistant/message","seq":1,"time":1760000002000,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"id":"msg-spend-1","role":"assistant","content":[{"type":"text","text":"ok"}],"source":{"kind":"model","provider":"deepseek-account","model":"deepseek-flash"}},"stream":[],"usage":{"inputTokens":10000,"outputTokens":2000,"cacheReadTokens":500,"cacheWriteTokens":100}}}"#,
        "\n",
    );
    crate::agents::SpendFixture {
        session_id: "sess-spend",
        file_name: "sessions/--workspace-project--/sess-spend/session.v4.jsonl",
        body: crate::agents::SpendFixtureBody::Jsonl(BODY),
    }
}

#[cfg(test)]
#[path = "spend/tests.rs"]
mod tests;
