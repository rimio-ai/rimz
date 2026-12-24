use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

use super::SpendingFile;
use crate::agents::pricing::{PriceBook, TokenSplit};
use crate::agents::{AgentDefinition, TranscriptStat};
use crate::ids::LoginKey;

use super::aggregate::stamp_file_origin;
use super::aggregate::{
    cold_parse_out_of_window, normalized_absolute_path, within_raw_retain_age,
    within_widest_window_age,
};
use super::cache::{
    CachedEntry, FailedRead, FileCacheEntry, SpendCursor, SpendParse, SpendUpdate,
    SpendingDiskCache, compact_spending_cache,
};
use super::{FastHashMap, FastHashSet, SpendProgress, WalkStats};

const MAX_SPENDING_PARSE_WORKERS: usize = 8;
pub(super) const FAILED_READ_RETRY_SECS: u64 = 15 * 60;

type BeforeCompact<'a> =
    dyn FnMut(&mut SpendingDiskCache, &[&SpendingFile], &[&SpendingFile], &[(LoginKey, u64)]) + 'a;

#[derive(Default)]
struct PricingChecks(
    Vec<(
        &'static AgentDefinition,
        Option<crate::agents::capabilities::SpendPricingCheck>,
    )>,
);

impl PricingChecks {
    fn is_current(&mut self, adapter: &'static AgentDefinition, cursor: &SpendCursor) -> bool {
        let check = match self
            .0
            .iter()
            .position(|(cached, _)| std::ptr::eq(*cached, adapter))
        {
            Some(index) => &self.0[index].1,
            None => {
                let check = adapter.spend_pricing_check();
                self.0.push((adapter, check));
                &self.0[self.0.len() - 1].1
            }
        };
        check.as_ref().is_none_or(|is_current| is_current(cursor))
    }
}

pub(crate) fn refresh_spending_cache(
    files: &[SpendingFile],
    cache: &mut SpendingDiskCache,
    prices: &PriceBook,
    now_secs: u64,
    origin_overrides: &HashMap<PathBuf, PathBuf>,
    stats: &mut WalkStats,
    callbacks: &mut RefreshCallbacks<'_>,
) {
    let total_files = files.len();
    let mut finished_files = 0;
    let mut jobs = Vec::new();
    let mut parsed_files = Vec::new();
    let mut unread_files = Vec::new();
    let mut pricing_checks = PricingChecks::default();
    for spending_file in files {
        let SpendingFile {
            adapter,
            path: file,
            ..
        } = spending_file;
        let key = file.to_string_lossy();
        let entry = cache.files.get(key.as_ref());
        if let Some(stat) = adapter.transcript_stat(file) {
            let heals = entry.is_some_and(|entry| {
                has_healed_unknown(entry, prices, now_secs)
                    || !pricing_checks.is_current(adapter, &entry.cursor)
            });
            let override_origin = || {
                origin_overrides
                    .get(file)
                    .and_then(|origin| normalized_absolute_path(origin))
            };
            match refresh_decision(entry, stat, heals, now_secs) {
                RefreshDecision::Parse { resume } => {
                    if cache
                        .failed_reads
                        .get(key.as_ref())
                        .is_some_and(|failed| suppresses_failed_read(*failed, stat, now_secs))
                    {
                        if entry.is_none() {
                            unread_files.push(spending_file);
                        }
                    } else {
                        let parse_origin = override_origin()
                            .or_else(|| entry.and_then(|entry| entry.origin_path.clone()));
                        stats.parse_jobs = stats.parse_jobs.saturating_add(1);
                        stats.parse_bytes = stats.parse_bytes.saturating_add(
                            resume
                                .as_ref()
                                .map_or(stat.len, |cursor| stat.len.saturating_sub(cursor.offset)),
                        );
                        parsed_files.push(spending_file);
                        jobs.push(SpendingParseJob {
                            adapter,
                            file,
                            key: key.into_owned(),
                            stat,
                            resume,
                            parse_origin,
                            now_secs,
                        });
                        continue;
                    }
                }
                RefreshDecision::Unchanged => {
                    if !cache.failed_reads.is_empty() {
                        cache.failed_reads.remove(key.as_ref());
                    }
                    if let Some(origin) = override_origin()
                        && let Some(entry) = cache.files.get_mut(key.as_ref())
                        && stamp_file_origin(entry, &origin)
                    {
                        cache.mark_changed();
                    }
                }
                RefreshDecision::SkipOutOfWindow => {
                    if !cache.failed_reads.is_empty() {
                        cache.failed_reads.remove(key.as_ref());
                    }
                }
            }
        } else {
            if entry.is_none() {
                unread_files.push(spending_file);
            }
            if !cache.failed_reads.is_empty() {
                cache.failed_reads.remove(key.as_ref());
            }
        }
        finished_files += 1;
        (callbacks.tick)(
            cache,
            SpendProgress {
                finished_files,
                total_files,
            },
        );
    }

    let before = (!cache.files.is_empty() && !cache.fill_in_progress).then(|| {
        parsed_files
            .iter()
            .map(|file| file_day_usage(cache, file))
            .collect::<Vec<_>>()
    });
    (callbacks.on_jobs_scheduled)(stats);
    let failed_jobs: BTreeSet<usize> = refresh_spending_cache_jobs(
        &jobs,
        cache,
        prices,
        &mut finished_files,
        total_files,
        callbacks.tick,
    )
    .into_iter()
    .collect();
    let mut succeeded_files =
        Vec::with_capacity(parsed_files.len().saturating_sub(failed_jobs.len()));
    for (index, (file, job)) in parsed_files.iter().copied().zip(&jobs).enumerate() {
        if failed_jobs.contains(&index) {
            cache.failed_reads.insert(
                job.key.clone(),
                FailedRead {
                    stat: job.stat,
                    failed_at_secs: now_secs,
                },
            );
            if !cache.files.contains_key(&job.key) {
                unread_files.push(file);
            }
        } else {
            if !cache.failed_reads.is_empty() {
                cache.failed_reads.remove(&job.key);
            }
            succeeded_files.push(file);
        }
    }
    if !cache.failed_reads.is_empty() {
        let present: FastHashSet<_> = files
            .iter()
            .map(|file| file.path.to_string_lossy())
            .collect();
        cache
            .failed_reads
            .retain(|key, _| present.contains(key.as_str()));
    }

    let mut growth = BTreeSet::new();
    if let Some(before) = before {
        for ((index, file), before) in parsed_files.iter().enumerate().zip(before) {
            if failed_jobs.contains(&index) {
                continue;
            }
            for (day, (tokens, usd)) in file_day_usage(cache, file) {
                let (prior_tokens, prior_usd) = before.get(&day).copied().unwrap_or_default();
                if tokens > prior_tokens || (tokens == 0 && usd > prior_usd) {
                    growth.insert((file.login.clone(), day));
                }
            }
        }
    }
    let growth = growth.into_iter().collect::<Vec<_>>();
    (callbacks.before_compact)(cache, &succeeded_files, &unread_files, &growth);
    if compact_spending_cache(cache, files, now_secs) {
        cache.mark_changed();
    }
}

fn file_day_usage(cache: &SpendingDiskCache, file: &SpendingFile) -> BTreeMap<u64, (u64, f64)> {
    let mut totals = BTreeMap::<_, (u64, f64)>::new();
    let Some(cached) = cache.file(&file.path) else {
        return totals;
    };
    for entry in &cached.entries {
        let tokens = entry
            .input
            .saturating_add(entry.output)
            .saturating_add(entry.cache_write)
            .saturating_add(entry.cache_read);
        let (total_tokens, total_usd) = totals.entry(entry.ts_secs / 86_400).or_default();
        *total_tokens = total_tokens.saturating_add(tokens);
        *total_usd += entry.cost_usd;
    }
    totals
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RefreshDecision {
    Unchanged,
    SkipOutOfWindow,
    Parse { resume: Option<SpendCursor> },
}

pub(crate) fn refresh_decision(
    entry: Option<&FileCacheEntry>,
    stat: TranscriptStat,
    heals: bool,
    now_secs: u64,
) -> RefreshDecision {
    if let Some(entry) = entry
        && !heals
        && entry.stat == stat
    {
        return RefreshDecision::Unchanged;
    }
    if entry.is_none() && !heals && cold_parse_out_of_window(stat.newest_mtime_secs(), now_secs) {
        return RefreshDecision::SkipOutOfWindow;
    }
    RefreshDecision::Parse {
        resume: entry.and_then(|entry| {
            (!heals
                && entry.stat.companion.is_none()
                && stat.companion.is_none()
                && (entry.cursor.anchor.is_some() || stat.len > entry.stat.len))
                .then(|| entry.cursor.clone())
        }),
    }
}

pub(crate) struct RefreshCallbacks<'a> {
    pub(crate) on_jobs_scheduled: &'a mut dyn FnMut(&WalkStats),
    pub(crate) tick: &'a mut dyn FnMut(&SpendingDiskCache, SpendProgress),
    pub(super) before_compact: &'a mut BeforeCompact<'a>,
}

struct SpendingParseJob<'a> {
    adapter: &'static AgentDefinition,
    file: &'a PathBuf,
    key: String,
    stat: TranscriptStat,
    resume: Option<SpendCursor>,
    parse_origin: Option<PathBuf>,
    now_secs: u64,
}

pub(super) fn reparse_spending_files(
    files: &[SpendingFile],
    prior: &SpendingDiskCache,
    prices: &PriceBook,
    now_secs: u64,
    progress: &mut dyn FnMut(SpendProgress),
) -> SpendingDiskCache {
    let jobs = files
        .iter()
        .filter_map(|file| {
            let stat = file.adapter.transcript_stat(&file.path)?;
            let key = file.path.to_string_lossy().into_owned();
            let parse_origin = prior
                .files
                .get(&key)
                .and_then(|entry| entry.origin_path.clone());
            Some(SpendingParseJob {
                adapter: file.adapter,
                file: &file.path,
                key,
                stat,
                resume: None,
                parse_origin,
                now_secs,
            })
        })
        .collect::<Vec<_>>();
    let mut cache = SpendingDiskCache::default();
    let total_files = jobs.len();
    progress(SpendProgress {
        finished_files: 0,
        total_files,
    });
    let _ = refresh_spending_cache_jobs(
        &jobs,
        &mut cache,
        prices,
        &mut 0,
        total_files,
        &mut |_, tick| progress(tick),
    );
    cache
}

fn refresh_spending_cache_jobs(
    jobs: &[SpendingParseJob<'_>],
    cache: &mut SpendingDiskCache,
    prices: &PriceBook,
    finished_files: &mut usize,
    total_files: usize,
    tick: &mut dyn FnMut(&SpendingDiskCache, SpendProgress),
) -> Vec<usize> {
    let mut unread = Vec::new();
    if jobs.is_empty() {
        return unread;
    }

    let workers = spending_parse_workers(jobs.len());
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::sync_channel(workers);
    #[cfg(test)]
    let pinned_clock = crate::utils::time::pinned_clock();
    #[cfg(test)]
    let managed_pricing = crate::agents::pricing::managed_pricing_isolation::snapshot();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let tx = tx.clone();
            let next = &next;
            let shared_jobs = jobs;
            let shared_prices = prices;
            #[cfg(test)]
            let worker_managed_pricing = managed_pricing.clone();
            scope.spawn(move || {
                #[cfg(test)]
                let _clock_guard = pinned_clock.map(crate::utils::time::pin_clock);
                #[cfg(test)]
                let _managed_pricing_guard =
                    crate::agents::pricing::managed_pricing_isolation::install(
                        worker_managed_pricing,
                    );
                loop {
                    let job_index = next.fetch_add(1, Ordering::Relaxed);
                    if job_index >= shared_jobs.len() {
                        break;
                    }
                    let job = &shared_jobs[job_index];
                    let mut parsed =
                        job.adapter
                            .parse_spend(job.file, job.resume.as_ref(), shared_prices);
                    dedup_chunk(&mut parsed.entries);
                    if tx.send((job_index, parsed)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (job_index, parsed) in rx {
            let job = &jobs[job_index];
            if parsed.read_error.is_some() {
                unread.push(job_index);
            } else {
                fold_spending_parse_job(cache, job, parsed);
                cache.mark_changed();
            }
            *finished_files += 1;
            tick(
                cache,
                SpendProgress {
                    finished_files: *finished_files,
                    total_files,
                },
            );
        }
    });
    unread
}

fn spending_parse_workers(job_count: usize) -> usize {
    std::thread::available_parallelism()
        .map(|workers| workers.get())
        .unwrap_or(4)
        .min(job_count)
        .min(MAX_SPENDING_PARSE_WORKERS)
}

fn suppresses_failed_read(failed: FailedRead, stat: TranscriptStat, now_secs: u64) -> bool {
    failed.stat == stat
        && now_secs >= failed.failed_at_secs
        && now_secs - failed.failed_at_secs < FAILED_READ_RETRY_SECS
}

fn fold_spending_parse_job(
    cache: &mut SpendingDiskCache,
    job: &SpendingParseJob<'_>,
    mut parsed: SpendParse,
) {
    let file_origin = job.parse_origin.clone().or(parsed.origin);
    if job.resume.is_some() && parsed.update != SpendUpdate::Replace {
        // Resumed jobs are created only from an existing cache entry.
        let entry = cache
            .files
            .get_mut(&job.key)
            .expect("resumed spending parse job must have a cache entry");
        if parsed.update == SpendUpdate::Rewritten {
            let kept_keys: BTreeSet<_> = entry
                .entries
                .iter()
                .filter(|entry| !entry.rolled)
                .map(|entry| (entry.message_id.as_deref(), entry.request_id.as_deref()))
                .collect();
            parsed.entries.retain(|fresh| {
                within_raw_retain_age(fresh.ts_secs, job.now_secs)
                    && ((fresh.message_id.is_none() && fresh.request_id.is_none())
                        || !kept_keys
                            .contains(&(fresh.message_id.as_deref(), fresh.request_id.as_deref())))
            });
            for (model, ts) in &parsed.unknown_models {
                record_unknown_model(&mut entry.unknown_models, model, *ts);
            }
        } else {
            entry.unknown_models.extend(parsed.unknown_models);
        }
        entry.entries.extend(parsed.entries);
        entry.cursor = parsed.cursor;
        entry.stat = job.stat;
        if let Some(origin) = file_origin.as_deref() {
            stamp_file_origin(entry, origin);
        }
        return;
    }

    parsed.entries.shrink_to_fit();
    cache.files.insert(
        job.key.clone(),
        FileCacheEntry {
            stat: job.stat,
            cursor: parsed.cursor,
            origin_path: file_origin,
            entries: parsed.entries,
            unknown_models: parsed.unknown_models,
        },
    );
}

pub(crate) fn is_priceable_model_name(model: &str) -> bool {
    let model = model.trim();
    !model.is_empty() && !model.starts_with('<')
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SplitPrice {
    Priced(f64),
    Unpriced,
    NotPriceable,
}

pub(in crate::agents) fn lookup_split_price(
    prices: &PriceBook,
    model: &str,
    split: TokenSplit,
) -> SplitPrice {
    if !is_priceable_model_name(model) {
        return SplitPrice::NotPriceable;
    }
    prices.price(model).map_or(SplitPrice::Unpriced, |price| {
        SplitPrice::Priced(price.cost_of(split))
    })
}

pub(crate) fn record_unknown_model(
    unknowns: &mut BTreeMap<String, u64>,
    model: &str,
    ts_secs: u64,
) {
    let model = model.trim();
    if !is_priceable_model_name(model) {
        return;
    }
    unknowns
        .entry(model.to_owned())
        .and_modify(|seen| *seen = (*seen).max(ts_secs))
        .or_insert(ts_secs);
}

pub(in crate::agents) fn price_split(
    prices: &PriceBook,
    model: &str,
    split: TokenSplit,
    ts_secs: u64,
    unknowns: &mut BTreeMap<String, u64>,
) -> Option<f64> {
    match lookup_split_price(prices, model, split) {
        SplitPrice::Priced(cost) => Some(cost),
        SplitPrice::Unpriced => {
            record_unknown_model(unknowns, model, ts_secs);
            Some(0.0)
        }
        SplitPrice::NotPriceable => None,
    }
}

pub fn recorded_unknown_models(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    now_secs: u64,
) -> BTreeSet<String> {
    let mut unknowns = BTreeSet::new();
    for SpendingFile { path: file, .. } in files {
        if let Some(entry) = cache.file(file) {
            unknowns.extend(
                entry
                    .unknown_models
                    .iter()
                    .filter(|(_, ts_secs)| within_widest_window_age(**ts_secs, now_secs))
                    .map(|(model, _)| model.clone()),
            );
        }
    }
    unknowns
}

pub(crate) fn has_healed_unknown(
    entry: &FileCacheEntry,
    prices: &PriceBook,
    now_secs: u64,
) -> bool {
    entry.unknown_models.iter().any(|(model, ts_secs)| {
        within_widest_window_age(*ts_secs, now_secs) && prices.price(model).is_some()
    })
}

pub(crate) fn dedup_chunk(entries: &mut Vec<CachedEntry>) {
    let mut deduped = Vec::with_capacity(entries.len());
    let mut by_key = FastHashMap::<(Option<Box<str>>, Option<Box<str>>), usize>::default();
    for entry in entries.drain(..) {
        let key = match (&entry.message_id, &entry.dedup_key) {
            (Some(message_id), _) => (Some(message_id.clone()), entry.request_id.clone()),
            (None, Some(dedup_key)) => (None, Some(dedup_key.clone())),
            (None, None) => {
                deduped.push(entry);
                continue;
            }
        };
        match by_key.entry(key) {
            std::collections::hash_map::Entry::Occupied(slot) => {
                let existing = &mut deduped[*slot.get()];
                if super::aggregate::should_replace_duplicate(&entry, existing) {
                    *existing = entry;
                }
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(deduped.len());
                deduped.push(entry);
            }
        }
    }
    *entries = deduped;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::TranscriptCompanionStat;
    use crate::agents::spending::{SKIP_PARSE_MARGIN_SECS, WIDEST_SPEND_WINDOW_SECS};

    #[test]
    fn split_price_classifies_priced_unknown_and_synthetic_models() {
        let prices = PriceBook::from_litellm_json(
            r#"{
                "known-model": {
                    "input_cost_per_token": 2.0,
                    "output_cost_per_token": 1.0
                }
            }"#,
        );
        let split = TokenSplit::new(3, 0);

        assert_eq!(
            lookup_split_price(&prices, "known-model", split),
            SplitPrice::Priced(6.0)
        );
        assert_eq!(
            lookup_split_price(&prices, "future-model", split),
            SplitPrice::Unpriced
        );
        assert_eq!(
            lookup_split_price(&prices, "<synthetic>", split),
            SplitPrice::NotPriceable
        );
    }

    fn stat(mtime_secs: i64, mtime_nanos: u32, len: u64) -> TranscriptStat {
        TranscriptStat {
            mtime_secs,
            mtime_nanos,
            len,
            companion: None,
        }
    }

    fn companion(mtime_secs: i64, mtime_nanos: u32, len: u64) -> TranscriptCompanionStat {
        TranscriptCompanionStat {
            mtime_secs,
            mtime_nanos,
            len,
        }
    }

    fn cached(stat: TranscriptStat) -> FileCacheEntry {
        FileCacheEntry {
            stat,
            cursor: SpendCursor::new(10),
            origin_path: None,
            entries: Vec::new(),
            unknown_models: BTreeMap::new(),
        }
    }

    fn entry(ts_secs: u64) -> CachedEntry {
        CachedEntry {
            ts_secs,
            cost_usd: 1.0,
            input: 1,
            output: 0,
            cache_write: 0,
            cache_read: 0,
            tool_calls: Default::default(),
            message_id: Some(format!("m-{ts_secs}").into_boxed_str()),
            request_id: None,
            dedup_key: None,
            thread_id: None,
            is_sidechain: false,
            has_speed: false,
            fast: false,
            model: Some("fixture".into()),
            rolled: false,
            timing: None,
        }
    }

    #[test]
    fn authoritative_parse_replaces_a_grown_files_cached_entries() {
        let path = PathBuf::from("/tmp/rewindable.jsonl");
        let key = path.to_string_lossy().into_owned();
        let mut cache = SpendingDiskCache::default();
        cache.files.insert(
            key.clone(),
            FileCacheEntry {
                stat: TranscriptStat {
                    mtime_secs: 1,
                    len: 10,
                    ..TranscriptStat::default()
                },
                cursor: SpendCursor::new(10),
                origin_path: None,
                entries: vec![entry(1)],
                unknown_models: BTreeMap::new(),
            },
        );
        let job = SpendingParseJob {
            adapter: crate::agents::registry::BUILTINS[0],
            file: &path,
            key,
            stat: TranscriptStat {
                mtime_secs: 2,
                len: 20,
                ..TranscriptStat::default()
            },
            resume: Some(SpendCursor::new(10)),
            parse_origin: None,
            now_secs: 2,
        };
        fold_spending_parse_job(
            &mut cache,
            &job,
            SpendParse {
                entries: vec![entry(2)],
                update: SpendUpdate::Replace,
                ..SpendParse::default()
            },
        );
        assert_eq!(cache.files[&job.key].entries, vec![entry(2)]);
    }

    #[test]
    fn kimi_main_wire_with_children_resumes_on_append() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("session/agents/main/wire.jsonl");
        let child = dir.path().join("session/agents/child/wire.jsonl");
        for path in [&main, &child] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}\n").unwrap();
        }
        let adapter = crate::agents::definition_by_kind("kimi").unwrap();
        let mut entry = cached(adapter.transcript_stat(&main).unwrap());
        entry.cursor.offset = entry.stat.len;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&main)
                .unwrap(),
            "{{}}"
        )
        .unwrap();
        let stat = adapter.transcript_stat(&main).unwrap();
        assert_eq!(
            refresh_decision(Some(&entry), stat, false, 0),
            RefreshDecision::Parse {
                resume: Some(entry.cursor.clone())
            },
            "a child-bearing main wire must retain its incremental cursor"
        );
        entry.stat = stat;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&child)
                .unwrap(),
            "{{}}"
        )
        .unwrap();
        assert_eq!(
            refresh_decision(
                Some(&entry),
                adapter.transcript_stat(&main).unwrap(),
                false,
                0
            ),
            RefreshDecision::Unchanged,
            "a child has its own fleet cursor and must not invalidate the main wire"
        );
    }

    #[test]
    fn refresh_decision_tracks_logical_source_changes() {
        let primary = stat(100, 10, 10);
        let cached_primary = cached(primary);
        assert_eq!(
            refresh_decision(Some(&cached_primary), primary, false, 200),
            RefreshDecision::Unchanged
        );
        assert_eq!(
            refresh_decision(Some(&cached_primary), stat(100, 11, 10), false, 200),
            RefreshDecision::Parse { resume: None }
        );
        assert_eq!(
            refresh_decision(Some(&cached_primary), stat(101, 0, 20), false, 200),
            RefreshDecision::Parse {
                resume: Some(cached_primary.cursor.clone())
            }
        );

        let with_wal = TranscriptStat {
            companion: Some(companion(102, 1, 30)),
            ..stat(101, 0, 20)
        };
        assert_eq!(
            refresh_decision(Some(&cached_primary), with_wal, false, 200),
            RefreshDecision::Parse { resume: None },
            "companion appearance forces a cold parse"
        );
        let cached_wal = cached(with_wal);
        let changed_wal = TranscriptStat {
            companion: Some(companion(102, 2, 30)),
            ..with_wal
        };
        assert_eq!(
            refresh_decision(Some(&cached_wal), changed_wal, false, 200),
            RefreshDecision::Parse { resume: None }
        );
        assert_eq!(
            refresh_decision(
                Some(&cached_wal),
                TranscriptStat {
                    companion: None,
                    ..with_wal
                },
                false,
                200
            ),
            RefreshDecision::Parse { resume: None },
            "companion removal forces a cold parse"
        );
        assert_eq!(
            refresh_decision(Some(&cached_primary), primary, true, 200),
            RefreshDecision::Parse { resume: None },
            "price healing bypasses an exact stat hit"
        );

        let now = WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS + 100;
        let old = 1;
        assert_eq!(
            refresh_decision(None, stat(old, 0, 10), false, now),
            RefreshDecision::SkipOutOfWindow
        );
        assert_eq!(
            refresh_decision(
                None,
                TranscriptStat {
                    companion: Some(companion(i64::try_from(now - 1).unwrap(), 0, 20)),
                    ..stat(old, 0, 10)
                },
                false,
                now
            ),
            RefreshDecision::Parse { resume: None },
            "the newer companion keeps the logical source in window"
        );
    }

    #[test]
    fn dedup_chunk_keeps_first_seen_order_separates_key_spaces_and_picks_richest() {
        let make = |ts_secs: u64,
                    input: u64,
                    message_id: Option<&str>,
                    request_id: Option<&str>,
                    dedup_key: Option<&str>| CachedEntry {
            input,
            message_id: message_id.map(Into::into),
            request_id: request_id.map(Into::into),
            dedup_key: dedup_key.map(Into::into),
            ..entry(ts_secs)
        };
        let mut chunk = vec![
            make(1, 1, None, None, None),
            make(2, 10, Some("shared"), None, None),
            make(3, 20, None, None, Some("shared")),
            make(4, 30, Some("shared"), Some("req-1"), None),
            make(5, 2, None, None, None),
            make(6, 200, None, None, Some("shared")),
            make(7, 100, Some("shared"), None, None),
            make(8, 5, Some("shared"), None, None),
            make(9, 15, None, None, Some("shared")),
        ];
        dedup_chunk(&mut chunk);
        let actual: Vec<_> = chunk
            .iter()
            .map(|row| {
                (
                    row.ts_secs,
                    row.input,
                    row.message_id.as_deref(),
                    row.request_id.as_deref(),
                    row.dedup_key.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                (1, 1, None, None, None),
                (7, 100, Some("shared"), None, None),
                (6, 200, None, None, Some("shared")),
                (4, 30, Some("shared"), Some("req-1"), None),
                (5, 2, None, None, None),
            ]
        );
    }

    #[test]
    fn recorded_unknown_models_ignores_undiscovered_cached_files() {
        let now = 1_750_000_000;
        let present_path = PathBuf::from("/tmp/present.jsonl");
        let absent_path = PathBuf::from("/tmp/absent.jsonl");
        let mut cache = SpendingDiskCache::default();
        for (path, model) in [
            (&present_path, "present-unknown"),
            (&absent_path, "absent-unknown"),
        ] {
            let mut cached_entry = cached(stat(100, 0, 10));
            cached_entry.unknown_models.insert(model.to_owned(), now);
            cache
                .files
                .insert(path.to_string_lossy().into_owned(), cached_entry);
        }
        let discovered = [SpendingFile {
            adapter: crate::agents::registry::BUILTINS[0],
            login: LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
            path: present_path,
        }];
        assert_eq!(
            recorded_unknown_models(&discovered, &cache, now),
            BTreeSet::from(["present-unknown".to_owned()]),
            "deleted or moved transcripts must not keep unknown models chasing"
        );
    }
}
