//! JSONL-based spending aggregation over agent transcript history.
//!
//! Per-provider typed parsers live in each adapter's `spend.rs`; this module
//! discovers transcript stores, folds per-slot lifetime effort directly from
//! session transcripts, refreshes the shared cursor cache through the
//! elected [`service`] owner of one warm [`SpendingWalker`], aggregates
//! account-global and workspace-scoped windows, and publishes stamped
//! provider/workspace caches. Discovery and parsing
//! dispatch through the adapter (`SpendingCapability::spending_sources` /
//! `SpendingCapability::parse_spend`): a dollar-logging provider (Claude's legacy
//! `costUSD`, Pi) reads its figures verbatim, a token-only provider (Codex,
//! current Claude) multiplies counts through the
//! [`PriceBook`](super::pricing) — either way every file yields
//! [`CachedEntry`] values with one per-file origin and buckets under its
//! adapter's kind.

mod aggregate;
mod cache;
mod closed_days;
mod discovery;
mod effort;
mod engine;
mod history;
mod publish;
pub mod quota;
mod rebuild;
mod refresh;
pub mod service;
pub mod session_effort;
pub mod session_roles;
mod time;
pub mod user_input;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "testkit"))]
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::pricing::PriceBook;
use super::{AgentCost, AgentDefinition};
use crate::ids::LoginKey;
use aggregate::DedupPayload;
#[cfg(not(test))]
use aggregate::SidechainDedup;
#[cfg(test)]
pub(in crate::agents) use aggregate::SidechainDedup;

type FastHashMap<K, V> = HashMap<K, V, foldhash::fast::RandomState>;
type FastHashSet<K> = HashSet<K, foldhash::fast::RandomState>;

/// How long a published fleet-spending walk remains fresh.
const SPENDING_TTL: Duration = Duration::from_secs(15);

/// Maximum age served while another producer owns the global walk.
const SPENDING_STALE_GRACE: Duration = Duration::from_secs(90);

#[cfg(test)]
pub(crate) use aggregate::CountedPayload;
pub(in crate::agents) use aggregate::should_replace_usage_duplicate;
use aggregate::{
    CountedLocation, HeadlineContext, HistoryContext, aggregate_counted_rollups,
    aggregate_scoped_locations, contested_session_locations, dedup_cached_entries,
    dedup_cached_entry_locations, indexed_counted_entries, spending_files_signature,
};
pub use aggregate::{
    DaySpend, HeadlineSpec, SpendScope, SpendTally, SpendWindow, SpendWindowMode, Spending,
    WindowStarts, local_day_index, local_day_start_secs, utc_month_start_secs,
};
pub(crate) use aggregate::{NO_BURST_CUTOFF, SESSION_GAP_SECS, live_session_keys, origin_path};
#[cfg(test)]
pub(crate) use aggregate::{RAW_RETAIN_SECS, cold_parse_out_of_window};
#[cfg(test)]
pub(crate) use aggregate::{SKIP_PARSE_MARGIN_SECS, WIDEST_SPEND_WINDOW_SECS};
pub(in crate::agents) use cache::response_timing;
use cache::{CacheStamp, SPENDING_CACHE_VERSION, cache_stamp};
pub use cache::{
    CachedEntry, FileCacheEntry, ResponseTiming, SharedName, SpendCursor, SpendParse, SpendUpdate,
    SpendingDiskCache, ToolCounts, read_spending_cache, write_spending_cache,
};
#[cfg(test)]
pub(crate) use cache::{compact_spending_cache, peek_cache_version};
pub use discovery::{SpendingSource, SpendingSourceGroup, SpendingSourceTree};
pub use effort::{
    EffortParseMemo, EffortSessionRef, EffortTokens, SlotEffort, slot_effort,
    slot_effort_with_memo, sum_optional_cost,
};
pub(in crate::agents) use effort::{SlotEffortBreakdown, slot_effort_breakdown};
#[cfg(test)]
pub(in crate::agents) fn subagent_child_id(path: &Path) -> Option<String> {
    aggregate::subagent_child_id(path)
}

#[cfg(test)]
pub(in crate::agents) use effort::slot_effort_breakdown_with_env;
pub use engine::current_provider_spending_cache;
pub use engine::rebuild_spending_history;
#[doc(hidden)]
pub use engine::refresh_global_spending_direct;
use publish::WORKSPACE_SPENDING_VERSION;
pub(crate) use publish::{PROVIDER_SPENDING_VERSION, cached_provider_spending};
pub use publish::{
    ProviderSpendingCache, WorkspaceSpendingCache, read_provider_spending_cache,
    read_workspace_spending_cache, write_provider_spending_cache, write_workspace_spending_cache,
};
pub use rebuild::{KeptDay, RebuildErr, RebuildReport, RebuildScope, RebuiltDay};
#[cfg(test)]
pub(in crate::agents) use refresh::dedup_chunk;
use refresh::{RefreshCallbacks, recorded_unknown_models, refresh_spending_cache};
pub(in crate::agents) use refresh::{
    SplitPrice, is_priceable_model_name, lookup_split_price, price_split, record_unknown_model,
};
pub(in crate::agents) use time::{iso_to_unix_ms, iso_to_unix_secs};
pub use time::{unix_secs_now, utc_date};

#[cfg(any(test, feature = "testkit"))]
pub(crate) fn serve_request(
    walker: &mut SpendingWalker,
    runtime: &crate::RuntimePaths,
    request: &service::SpendingServiceRequest,
    progress: &mut dyn FnMut(SpendProgress),
) -> SpendingCaches {
    engine::serve_request(walker, runtime, request, progress)
}

/// Cadence for cursor checkpoints and partial aggregates of changed spending history.
const WALK_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(1);

const SPENDING_PERSIST_MIN_INTERVAL: u64 = 5 * 60;
const SPENDING_PERSIST_PARSE_BYTES: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendProgress {
    pub finished_files: usize,
    pub total_files: usize,
}

/// Periodic side effects during a long cold walk.
pub trait WalkObserver {
    fn on_file(&mut self, _progress: SpendProgress) {}
    fn on_interval(&mut self, _cache: &SpendingDiskCache) {}
}

pub struct SilentWalk;

impl WalkObserver for SilentWalk {}

/// Spending data published for one sidebar enrichment fold: account-global
/// provider totals plus the room-local cockpit tally.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SpendingCaches {
    pub provider: std::sync::Arc<ProviderSpendingCache>,
    pub workspace: WorkspaceSpendingCache,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpendingWalkResult {
    pub spending: Spending,
    pub session_start_secs: Option<u64>,
    pub workspace: ScopedSpending,
    pub provider_day: BTreeMap<String, SpendWindow>,
    pub login_day: BTreeMap<LoginKey, SpendWindow>,
    pub day_cutoff_secs: u64,
    pub login_month: BTreeMap<LoginKey, SpendWindow>,
    pub month_cutoff_secs: u64,
    pub days: BTreeMap<i64, DaySpend>,
    pub chart: ChartSpend,
    pub timezone: String,
    pub models: BTreeMap<String, ModelTally>,
    pub roles: RoleTallies,
    pub stats: WalkStats,
}

/// Stored model dollars for the dashboard's hourly, daily, and weekly spend charts.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ChartSpend {
    /// Walk's local epoch day in the published history zone, anchoring chart
    /// blocks and publication freshness.
    pub today: i64,
    /// Walk's local wall-clock hour (0–23), at the same instant as `today`.
    #[serde(default)]
    pub hour: i8,
    /// Local epoch days for the last 30 days, including today.
    pub days: BTreeMap<i64, BTreeMap<String, f64>>,
    /// Last local epoch day of each of the 52 seven-day blocks ending today.
    pub weeks: BTreeMap<i64, BTreeMap<String, f64>>,
    /// Local epoch day × 24 plus wall-clock hour, for today and seven preceding
    /// local days. Only raw rows contribute; repeated DST hours share a key.
    #[serde(default)]
    pub hours: BTreeMap<i64, BTreeMap<String, f64>>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RoleTallies {
    #[serde(default)]
    pub agents: BTreeMap<String, RoleTally>,
    #[serde(default)]
    pub teams: BTreeMap<String, BTreeMap<String, RoleTally>>,
    #[serde(default)]
    pub subagents: BTreeMap<String, RoleTally>,
    #[serde(default)]
    pub ownerless_subagents: SpendTally,
    pub recorded_since_secs: Option<u64>,
    pub effort_since_secs: Option<u64>,
}

impl RoleTallies {
    fn with_entry(
        &mut self,
        placement: session_roles::Placement<'_>,
        update: impl FnOnce(&mut RoleTally),
    ) {
        use session_roles::Placement;

        match placement {
            Placement::Solo { profile } => {
                aggregate::with_borrowed_entry(&mut self.agents, profile, str::to_owned, update);
            }
            Placement::Team { team, role } => {
                aggregate::with_borrowed_entry(&mut self.teams, team, str::to_owned, |roles| {
                    aggregate::with_borrowed_entry(roles, role, str::to_owned, update)
                });
            }
            Placement::Subagent { profile } => {
                aggregate::with_borrowed_entry(&mut self.subagents, profile, str::to_owned, update);
            }
        }
    }
}

/// Spend and recorded effort for one solo profile, team role, or subagent profile.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RoleTally {
    #[serde(flatten)]
    pub tally: SpendTally,
    pub effort: EffortTally,
}

/// Recorded effort over the same 1, 7, 30, and 364 local calendar days as spend.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EffortTally {
    pub day: EffortWindow,
    pub week: EffortWindow,
    pub month: EffortWindow,
    pub year: EffortWindow,
}

/// Released active-time milliseconds and attribution-style message counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EffortWindow {
    pub active_ms: u64,
    pub from_user: u64,
    pub from_teammates: u64,
    pub to_teammates: u64,
}

impl EffortWindow {
    pub fn merge(&mut self, other: Self) {
        self.active_ms = self.active_ms.saturating_add(other.active_ms);
        self.from_user = self.from_user.saturating_add(other.from_user);
        self.from_teammates = self.from_teammates.saturating_add(other.from_teammates);
        self.to_teammates = self.to_teammates.saturating_add(other.to_teammates);
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModelTally {
    pub tally: SpendTally,
    pub kind: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WalkStats {
    pub dedup_passes: u32,
    pub cache_parsed: bool,
    pub cache_written: bool,
    /// The pending cursor was persisted and a new complete reconciliation requested a helper.
    pub rebuild_requested: bool,
    /// Transcript parse jobs scheduled by this walk. An unchanged file or a
    /// memo-only recompute contributes zero; a grown file contributes one
    /// suffix job.
    pub parse_jobs: u32,
    /// Transcript bytes scheduled for parsing by this walk. For grown files
    /// this is the appended suffix, not the full file length.
    pub parse_bytes: u64,
}

/// One discovered spend store and the account whose home it was found under.
#[derive(Clone, Debug)]
pub struct SpendingFile {
    pub adapter: &'static AgentDefinition,
    pub login: LoginKey,
    pub path: PathBuf,
}

#[cfg(any(test, feature = "testkit"))]
type DiscoveredSpendingFiles = Vec<SpendingFile>;

#[cfg(any(test, feature = "testkit"))]
static DISCOVER_SPENDING_FILES_OVERRIDE: Mutex<Option<DiscoveredSpendingFiles>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static PANIC_AFTER_REFRESH_FOR_TEST: Cell<bool> = const { Cell::new(false) };
}

#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub struct DiscoverSpendingFilesOverride {
    prior: Option<DiscoveredSpendingFiles>,
}

#[cfg(any(test, feature = "testkit"))]
impl Drop for DiscoverSpendingFilesOverride {
    fn drop(&mut self) {
        let prior = self.prior.take();
        *DISCOVER_SPENDING_FILES_OVERRIDE
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = prior;
    }
}

#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub fn override_discovered_spending_files_for_test(
    files: DiscoveredSpendingFiles,
) -> DiscoverSpendingFilesOverride {
    let prior = DISCOVER_SPENDING_FILES_OVERRIDE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .replace(files);
    DiscoverSpendingFilesOverride { prior }
}

#[cfg(test)]
fn panic_after_refresh_for_test() {
    if PANIC_AFTER_REFRESH_FOR_TEST.with(|slot| slot.replace(false)) {
        panic!("spending walk aggregate test panic");
    }
}

#[cfg(test)]
fn panic_after_next_refresh_for_test() {
    PANIC_AFTER_REFRESH_FOR_TEST.with(|slot| slot.set(true));
}

pub struct SpendingWalker {
    cache: SpendingDiskCache,
    cache_stamp: Option<CacheStamp>,
    last_persisted_now_secs: Option<u64>,
    rebuild_days_dirty: bool,
    rebuild_checked_at: Option<Instant>,
    memo: Option<SpendingMemo>,
    discovery: discovery::SpendingDiscoveryIndex,
    published_discovery: Option<PublishedDiscovery>,
    closed_days: closed_days::ClosedDays,
    user_inputs: Option<user_input::UserInputLedger>,
}

struct PublishedDiscovery {
    refreshed_at_ms: u64,
    files: std::sync::Arc<[SpendingFile]>,
}

#[derive(Clone, Debug)]
struct SpendingMemo {
    key: SpendingMemoKey,
    counted: Box<[CountedLocation]>,
    contested_sessions: Box<[CountedLocation]>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpendingMemoKey {
    generation: u64,
    files_signature: u64,
}

/// What a walk may do with shared state: stay in memory, produce, or produce and
/// rebuild saved days.
enum FleetWalk<'a> {
    Local,
    Publish,
    Rebuild(&'a mut rebuild::RebuildRun),
}

pub struct WalkRequest<'a> {
    pub history: &'a crate::disk::paths::SpendingHistoryPaths,
    pub files: &'a [SpendingFile],
    pub prices: &'a PriceBook,
    pub now_secs: u64,
    pub origin_overrides: &'a HashMap<PathBuf, PathBuf>,
    pub user_inputs: &'a [user_input::UserInputRecord],
    pub scope: Option<&'a SpendScope>,
    pub spec: &'a HeadlineSpec,
}

impl SpendingWalker {
    pub fn new() -> Self {
        Self {
            cache: SpendingDiskCache {
                version: SPENDING_CACHE_VERSION,
                ..Default::default()
            },
            cache_stamp: None,
            last_persisted_now_secs: None,
            rebuild_days_dirty: false,
            rebuild_checked_at: None,
            memo: None,
            discovery: discovery::SpendingDiscoveryIndex::default(),
            published_discovery: None,
            closed_days: closed_days::ClosedDays::default(),
            user_inputs: None,
        }
    }

    fn remember_published_discovery(
        &mut self,
        refreshed_at_ms: u64,
        files: std::sync::Arc<[SpendingFile]>,
    ) {
        self.published_discovery = Some(PublishedDiscovery {
            refreshed_at_ms,
            files,
        });
    }

    fn clear_published_discovery(&mut self) {
        self.published_discovery = None;
    }

    fn published_discovery_for(
        &mut self,
        cache_path: &Path,
        refreshed_at_ms: u64,
    ) -> Option<std::sync::Arc<[SpendingFile]>> {
        if refreshed_at_ms == 0 {
            return None;
        }
        let mut stats = WalkStats::default();
        self.sync_from_disk(cache_path, &mut stats);
        self.published_discovery
            .as_ref()
            .filter(|published| published.refreshed_at_ms == refreshed_at_ms)
            .map(|published| std::sync::Arc::clone(&published.files))
    }

    fn user_inputs(&mut self) -> std::sync::Arc<Vec<user_input::UserInputRecord>> {
        self.user_inputs
            .get_or_insert_with(
                || user_input::UserInputLedger::new(&crate::disk::paths::logs_dir()),
            )
            .refresh()
    }

    /// Discover the historical spend stores through this walker's warm,
    /// process-local directory frontier.
    fn discover_spending_files(&mut self, now_secs: u64) -> Vec<SpendingFile> {
        #[cfg(feature = "testkit")]
        crate::testkit::WORK_COUNTERS
            .spending_discoveries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(any(test, feature = "testkit"))]
        if let Some(files) = DISCOVER_SPENDING_FILES_OVERRIDE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            if files.is_empty() {
                self.discovery.mark_non_authoritative_for_test();
            }
            return files;
        }

        self.discovery.discover(
            discovery::runtime_logins(&crate::agents::ambient_env()).into_iter(),
            now_secs,
        )
    }

    fn spending_discovery_is_authoritative(&self) -> bool {
        self.discovery.last_scan_authoritative()
    }

    /// Exercise the production discovery index with an explicit source set.
    /// Performance fixtures use this without mutating provider-home globals.
    #[cfg(feature = "testkit")]
    #[doc(hidden)]
    pub fn discover_declared_spending_files(
        &mut self,
        adapter: &'static AgentDefinition,
        sources: Vec<SpendingSource>,
        now_secs: u64,
    ) -> Vec<SpendingFile> {
        self.discovery
            .discover_sources_for_testkit(sources, now_secs)
            .into_iter()
            .map(|path| SpendingFile {
                adapter,
                login: LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                    adapter.spec().kind,
                )),
                path,
            })
            .collect()
    }

    /// Exercise account-aware discovery without reading the machine's login config.
    #[cfg(any(test, feature = "testkit"))]
    #[doc(hidden)]
    pub fn discover_login_spending_files(
        &mut self,
        adapter: &'static AgentDefinition,
        env: &BTreeMap<String, String>,
        now_secs: u64,
    ) -> Vec<SpendingFile> {
        self.discovery.discover(
            std::iter::once((
                crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked(
                    adapter.spec().kind,
                )),
                adapter,
                env.clone(),
            )),
            now_secs,
        )
    }

    fn recorded_unknown_models(
        &mut self,
        cache_path: &Path,
        files: &[SpendingFile],
        now_secs: u64,
    ) -> BTreeSet<String> {
        let mut stats = WalkStats::default();
        self.sync_from_disk(cache_path, &mut stats);
        recorded_unknown_models(files, &self.cache, now_secs)
    }

    pub fn walk(
        &mut self,
        cache_path: &Path,
        req: &WalkRequest<'_>,
        observer: &mut dyn WalkObserver,
    ) -> SpendingWalkResult {
        self.walk_inner(cache_path, req, FleetWalk::Publish, observer)
    }

    pub fn walk_local(
        &mut self,
        cache_path: &Path,
        req: &WalkRequest<'_>,
        observer: &mut dyn WalkObserver,
    ) -> SpendingWalkResult {
        self.walk_inner(cache_path, req, FleetWalk::Local, observer)
    }

    /// Post-dedup entries counted by the most recent walk, paired with each source file path.
    #[cfg(test)]
    pub(in crate::agents) fn counted_entries_with_paths<'a>(
        &'a self,
        files: &'a [SpendingFile],
    ) -> Vec<(&'a Path, &'a CachedEntry)> {
        let Some(memo) = self.memo.as_ref() else {
            return Vec::new();
        };
        memo.counted
            .iter()
            .filter_map(|location| {
                let file = files.get(location.file_index)?;
                let cached = self.cache.files.get(file.path.to_string_lossy().as_ref())?;
                let entry = cached.entries.get(location.entry_index)?;
                Some((file.path.as_path(), entry))
            })
            .collect()
    }

    fn walk_inner(
        &mut self,
        cache_path: &Path,
        req: &WalkRequest<'_>,
        mode: FleetWalk<'_>,
        observer: &mut dyn WalkObserver,
    ) -> SpendingWalkResult {
        let persist = !matches!(mode, FleetWalk::Local);
        let rebuilding = matches!(mode, FleetWalk::Rebuild(_));
        self.published_discovery = None;
        let mut stats = WalkStats::default();
        self.sync_from_disk(cache_path, &mut stats);
        let prior_generation = self.cache.generation;
        let pending_before = self.cache.rebuild_days.len();
        self.cache
            .rebuild_days
            .retain(|day| closed_days::rebuildable_day(*day, req.now_secs));
        let pending_expired = pending_before != self.cache.rebuild_days.len();
        if pending_expired {
            self.cache.mark_changed();
        }
        let pending_dirty = Cell::new(self.rebuild_days_dirty || pending_expired);
        let persist_worthy = Cell::new(
            persist
                && (pending_dirty.get()
                    || self.last_persisted_now_secs.is_none_or(|last| {
                        req.now_secs.saturating_sub(last) >= SPENDING_PERSIST_MIN_INTERVAL
                    })),
        );
        let detecting_growth = !self.cache.files.is_empty() && !self.cache.fill_in_progress;
        if self.cache.files.is_empty() && !req.files.is_empty() && !self.cache.fill_in_progress {
            self.cache.fill_in_progress = true;
            self.cache.mark_changed();
        }
        if persist && self.cache.fill_in_progress {
            persist_worthy.set(true);
        }
        let checkpoint_ready = Cell::new(true);
        let mut checkpoint_generation = None;
        let mut incomplete = BTreeSet::new();
        {
            let authoritative = self.spending_discovery_is_authoritative();
            let accounts = &self.discovery.history_accounts;
            if rebuilding && !authoritative {
                incomplete.extend(accounts.iter().map(|account| account.login.clone()));
            }
            let closed_days = &mut self.closed_days;
            let mut before_compact =
                |cache: &mut SpendingDiskCache,
                 parsed: &[&SpendingFile],
                 unread: &[&SpendingFile],
                 growth: &[(LoginKey, u64)]| {
                    if rebuilding {
                        incomplete.extend(unread.iter().map(|file| file.login.clone()));
                    }
                    if !growth.is_empty() {
                        let saved = closed_days.load(req.history, accounts);
                        let pending = growth
                            .iter()
                            .filter(|(login, day)| {
                                saved
                                    .as_ref()
                                    .map_or(true, |saved| saved.replaces(login, day * 86_400))
                            })
                            .filter_map(|(_, day)| closed_days::utc_day(day * 86_400))
                            .filter(|day| closed_days::rebuildable_day(*day, req.now_secs))
                            .collect::<Vec<_>>();
                        let mut changed = false;
                        for day in pending {
                            changed |= cache.rebuild_days.insert(day);
                        }
                        if changed {
                            cache.mark_changed();
                            pending_dirty.set(true);
                            persist_worthy.set(true);
                        }
                    }
                    closed_days.invalidate_for_parsed(cache, parsed, req.now_secs);
                    if persist
                        && let Some(hold) = history::maintain(req.history, req.now_secs)
                        && authoritative
                        && let Err(error) = closed_days.record(
                            &hold,
                            cache,
                            req.files,
                            unread,
                            accounts,
                            req.now_secs,
                        )
                    {
                        tracing::warn!(%error, "failed to record closed-day spending history");
                    }
                };
            let mut last_checkpoint_generation = prior_generation;
            let mut last_checkpoint = Instant::now()
                .checked_sub(WALK_CHECKPOINT_INTERVAL)
                .unwrap_or_else(Instant::now);
            let mut on_jobs_scheduled = |stats: &WalkStats| {
                // Parsed usage and its growth evidence must reach disk in the same cursor write.
                checkpoint_ready.set(!detecting_growth || stats.parse_jobs == 0);
                if stats.parse_bytes >= SPENDING_PERSIST_PARSE_BYTES {
                    persist_worthy.set(true);
                }
            };
            let mut tick = |cache: &SpendingDiskCache, progress: SpendProgress| {
                observer.on_file(progress);
                if last_checkpoint.elapsed() >= WALK_CHECKPOINT_INTERVAL {
                    if persist
                        && checkpoint_ready.get()
                        && persist_worthy.get()
                        && cache.dirty
                        && write_spending_cache(cache_path, cache)
                    {
                        checkpoint_generation = Some(cache.generation);
                        pending_dirty.set(false);
                    }
                    if cache.generation != last_checkpoint_generation {
                        observer.on_interval(cache);
                        last_checkpoint_generation = cache.generation;
                    }
                    last_checkpoint = Instant::now();
                }
            };
            refresh_spending_cache(
                req.files,
                &mut self.cache,
                req.prices,
                req.now_secs,
                req.origin_overrides,
                &mut stats,
                &mut RefreshCallbacks {
                    on_jobs_scheduled: &mut on_jobs_scheduled,
                    tick: &mut tick,
                    before_compact: &mut before_compact,
                },
            );
        }
        self.rebuild_days_dirty = pending_dirty.get();
        if let FleetWalk::Rebuild(rebuild) = mode {
            rebuild.report = self.closed_days.rebuild(
                &self.cache,
                req,
                &self.discovery.history_accounts,
                rebuild.scope,
                &incomplete,
                &mut |progress| observer.on_file(progress),
            );
            if let Ok(report) = &rebuild.report {
                let pending_before = self.cache.rebuild_days.clone();
                self.cache
                    .rebuild_days
                    .retain(|day| !report.days.contains(day));
                self.cache
                    .rebuild_days
                    .extend(report.deferred_days.iter().map(|deferred| deferred.day));
                if pending_before != self.cache.rebuild_days {
                    self.cache.mark_changed();
                    self.rebuild_days_dirty = true;
                    persist_worthy.set(true);
                }
            }
        }
        self.discovery.reconcile(&self.cache, req.now_secs);
        if let Some(generation) = checkpoint_generation {
            stats.cache_written = true;
            self.note_persisted(cache_path, req.now_secs, generation);
        }
        let finishing_fill = persist && self.cache.fill_in_progress;
        if finishing_fill {
            self.cache.fill_in_progress = false;
            self.cache.mark_changed();
            persist_worthy.set(true);
        }
        let reconciliation = self.discovery.last_complete().filter(|stamp| {
            persist
                && !rebuilding
                && self.spending_discovery_is_authoritative()
                && self.rebuild_checked_at != Some(*stamp)
        });
        let pending_check = reconciliation.is_some() && !self.cache.rebuild_days.is_empty();
        let mut pending_persisted = false;
        if persist
            && (pending_check || (persist_worthy.get() && self.cache.dirty))
            && write_spending_cache(cache_path, &self.cache)
        {
            self.note_persisted(cache_path, req.now_secs, self.cache.generation);
            self.rebuild_days_dirty = false;
            stats.cache_written = true;
            // A successful downgrade skip did not persist this walk's pending set.
            pending_persisted = pending_check
                && cache::peek_cache_version(cache_path) == Some(SPENDING_CACHE_VERSION);
        } else if finishing_fill {
            self.cache.fill_in_progress = true;
        }
        if let Some(stamp) = reconciliation
            && (!pending_check || pending_persisted)
        {
            self.rebuild_checked_at = Some(stamp);
            stats.rebuild_requested = pending_check
                && !matches!(
                    history::format_mark(req.history),
                    history::FormatMark::Unusable
                );
        }
        #[cfg(test)]
        panic_after_refresh_for_test();

        let memo = Self::ensure_memo(&mut self.memo, req.files, &self.cache, &mut stats);
        let counted = indexed_counted_entries(req.files, &self.cache, &memo.counted);
        let roles = session_roles::load_history(req.history, req.now_secs);
        let recorded = self
            .closed_days
            .load(req.history, &self.discovery.history_accounts)
            .ok();
        let mut result = aggregate_counted_rollups(
            req.files,
            &self.cache,
            &counted,
            &memo.contested_sessions,
            req.scope,
            HeadlineContext {
                user_inputs: req.user_inputs,
                now_secs: req.now_secs,
                spec: req.spec,
            },
            HistoryContext {
                roles: Some(&roles),
                spend: recorded,
            },
        );
        result.stats = stats;
        result
    }

    fn sync_from_disk(&mut self, cache_path: &Path, stats: &mut WalkStats) {
        let stamp = cache_stamp(cache_path);
        if self.cache_stamp == stamp {
            return;
        }
        self.cache = SpendingDiskCache::default();
        self.closed_days.invalidate_recording();
        self.memo = None;
        self.published_discovery = None;
        self.cache = read_spending_cache(cache_path);
        self.rebuild_days_dirty = false;
        self.cache_stamp = stamp;
        stats.cache_parsed = stamp.is_some();
    }

    /// Record a successful cursor write of the cache at `generation`. A cache
    /// that changed after that write stays dirty.
    fn note_persisted(&mut self, cache_path: &Path, now_secs: u64, generation: u64) {
        self.last_persisted_now_secs = Some(now_secs);
        if generation == self.cache.generation {
            self.cache.dirty = false;
            self.cache_stamp = cache_stamp(cache_path);
        }
    }

    fn ensure_memo<'a>(
        memo: &'a mut Option<SpendingMemo>,
        files: &[SpendingFile],
        cache: &SpendingDiskCache,
        stats: &mut WalkStats,
    ) -> &'a SpendingMemo {
        let key = SpendingMemoKey {
            generation: cache.generation,
            files_signature: spending_files_signature(files),
        };
        memo.take_if(|memo| memo.key != key);
        memo.get_or_insert_with(|| {
            stats.dedup_passes = 1;
            SpendingMemo {
                key,
                counted: dedup_cached_entry_locations(files, cache).into_boxed_slice(),
                contested_sessions: contested_session_locations(files, cache).into_boxed_slice(),
            }
        })
    }

    /// Compute one scope from the synchronized cursor cache without refreshing
    /// transcripts, running a fleet fold, or persisting shared state. The producer
    /// uses this for a missing or stale room sidecar when the provider publication
    /// is fresh, retaining the same parsed cache and dedup memo for the next due
    /// global walk.
    pub(crate) fn scoped_from_cache(
        &mut self,
        cache_path: &Path,
        files: &[SpendingFile],
        user_inputs: &[user_input::UserInputRecord],
        scope: &SpendScope,
        now_secs: u64,
        spec: &HeadlineSpec,
    ) -> CachedScopedSpending {
        let mut stats = WalkStats::default();
        self.sync_from_disk(cache_path, &mut stats);
        let memo = Self::ensure_memo(&mut self.memo, files, &self.cache, &mut stats);
        aggregate_scoped_locations(
            files,
            &self.cache,
            &memo.counted,
            &memo.contested_sessions,
            scope,
            HeadlineContext {
                user_inputs,
                now_secs,
                spec,
            },
        )
    }

    /// Apply trusted live transcript origins before a scope-only derivation.
    /// A changed origin invalidates the compact location memo exactly once. The
    /// same five-minute gate as a walk bounds full cursor rewrites when newly
    /// live transcripts reveal their origins between global refreshes.
    fn apply_origin_overrides(
        &mut self,
        cache_path: &Path,
        origin_overrides: &HashMap<PathBuf, PathBuf>,
        persist: bool,
        now_secs: u64,
    ) {
        let mut stats = WalkStats::default();
        self.sync_from_disk(cache_path, &mut stats);
        let mut changed = false;
        for (transcript, origin) in origin_overrides {
            let key = transcript.to_string_lossy();
            if let Some(file) = self.cache.files.get_mut(key.as_ref()) {
                changed |= aggregate::stamp_file_origin(file, origin);
            }
        }
        if changed {
            self.cache.mark_changed();
        }
        if self.cache.dirty
            && persist
            && self
                .last_persisted_now_secs
                .is_none_or(|last| now_secs.saturating_sub(last) >= SPENDING_PERSIST_MIN_INTERVAL)
            && write_spending_cache(cache_path, &self.cache)
        {
            self.note_persisted(cache_path, now_secs, self.cache.generation);
            self.rebuild_days_dirty = false;
        }
    }
}

impl Default for SpendingWalker {
    fn default() -> Self {
        Self::new()
    }
}

// ── Spending computation ──────────────────────────────────────────────────────

/// Compute one live session's cumulative USD cost from the transcript/store the
/// adapter already parses for historical spending. Native thread ids select the
/// requested session in multi-session stores; id-free entries are included only
/// when the parsed file has no thread ids at all, which is the one-file-per-session
/// shape used by JSONL transcript providers. The selected rows are counted under
/// the shared dedup policy before they are summed. This fallback intentionally
/// reads only the supplied primary file; Claude's statusline self-report remains
/// the source that includes subagent companions for live session-scoped cost.
pub fn session_cost_usd(
    adapter: &AgentDefinition,
    session_id: &str,
    transcript_path: &Path,
    prices: &PriceBook,
) -> Option<AgentCost> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return None;
    }
    let parsed = adapter.parse_spend(transcript_path, None, prices);
    session_cost_from_entries(&parsed.entries, session_id)
}

/// Compute one live session's cumulative cost from an already parsed provider
/// projection without reopening its backing store.
pub fn session_cost_from_entries(entries: &[CachedEntry], session_id: &str) -> Option<AgentCost> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return None;
    }
    let total = session_entries(entries, session_id)
        .into_iter()
        .map(|entry| entry.cost_usd)
        .filter(|cost| cost.is_finite() && *cost > 0.0)
        .sum::<f64>();
    (total > 0.0).then_some(AgentCost {
        total_cost_usd: Some(total),
        ..AgentCost::default()
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SessionTokenTotals {
    pub input: u64,
    pub output: u64,
}

/// Total one live session's cumulative fresh input and output tokens from the
/// rows the adapter already parsed for historical spending. Cache reads and
/// writes stay outside these headline totals, matching the token figures
/// rendered by `rimz agents history`.
pub fn session_token_totals(
    entries: &[CachedEntry],
    session_id: &str,
) -> Option<SessionTokenTotals> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return None;
    }
    let totals = session_entries(entries, session_id).into_iter().fold(
        SessionTokenTotals::default(),
        |mut totals, entry| {
            totals.input = totals.input.saturating_add(entry.input);
            totals.output = totals.output.saturating_add(entry.output);
            totals
        },
    );
    (totals.input > 0 || totals.output > 0).then_some(totals)
}

/// Select one provider session's counted rows. A file with no native thread ids
/// is already session-scoped, so every row belongs to the requested session.
/// The shared dedup policy then counts a response, retry rewrite, or sidechain
/// replay once while preserving transcript order.
pub fn session_entries<'a>(entries: &'a [CachedEntry], session_id: &str) -> Vec<&'a CachedEntry> {
    let session_id = session_id.trim();
    let has_thread_ids = entries.iter().any(|entry| {
        entry
            .thread_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|thread_id| !thread_id.is_empty())
    });
    let mut deduped = SidechainDedup::default();
    for (index, entry) in entries.iter().enumerate().filter(|entry| {
        entry
            .1
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|thread_id| !thread_id.is_empty())
            .map_or(!has_thread_ids, |thread_id| thread_id == session_id)
    }) {
        deduped.insert(IndexedSessionEntry { index, entry });
    }
    let mut counted = deduped.into_counted();
    counted.sort_by_key(|entry| entry.index);
    counted.into_iter().map(|entry| entry.entry).collect()
}

struct IndexedSessionEntry<'a> {
    index: usize,
    entry: &'a CachedEntry,
}

impl DedupPayload for IndexedSessionEntry<'_> {
    fn entry(&self) -> &CachedEntry {
        self.entry
    }
}

fn aggregate_walk_publish(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    user_inputs: &[user_input::UserInputRecord],
    now_secs: u64,
    scope: Option<&SpendScope>,
    spec: &HeadlineSpec,
    history: HistoryContext<'_>,
) -> SpendingWalkResult {
    let counted = dedup_cached_entries(files, cache).into_counted();
    aggregate_counted_rollups(
        files,
        cache,
        &counted,
        &contested_session_locations(files, cache),
        scope,
        HeadlineContext {
            user_inputs,
            now_secs,
            spec,
        },
        history,
    )
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScopedSpending {
    pub tally: SpendTally,
    pub headline_cutoff_secs: u64,
    pub live_baselines: BTreeMap<String, f64>,
    pub headline_live_baselines: BTreeMap<String, f64>,
    pub day: SpendWindow,
    pub day_cutoff_secs: u64,
}

pub(crate) struct CachedScopedSpending {
    pub(crate) has_discovered_file: bool,
    pub(crate) scoped: ScopedSpending,
}

/// Compute the cockpit's workspace-scoped tally plus the headline epoch cutoff
/// that resets presentation ratchets at window boundaries.
#[cfg(test)]
fn compute_scoped_spending(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    user_inputs: &[user_input::UserInputRecord],
    scope: &SpendScope,
    now_secs: u64,
    spec: &HeadlineSpec,
) -> ScopedSpending {
    if scope.is_empty() {
        return ScopedSpending::default();
    }
    let locations = dedup_cached_entry_locations(files, cache);
    aggregate_scoped_locations(
        files,
        cache,
        &locations,
        &contested_session_locations(files, cache),
        scope,
        HeadlineContext {
            user_inputs,
            now_secs,
            spec,
        },
    )
    .scoped
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
