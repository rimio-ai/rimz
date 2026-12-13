//! Window aggregation, scoped tallies, and cross-file deduplication for spending walks.

use std::borrow::Borrow;
use std::collections::{BTreeMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agents::AgentDefinition;
use crate::agents::definition::ThreadKey;

use super::cache::{CachedEntry, FileCacheEntry, SpendingDiskCache, is_zero};
use super::user_input::UserInputRecord;
use super::{
    CachedScopedSpending, ChartSpend, FastHashMap, FastHashSet, ModelTally, RoleTallies,
    ScopedSpending, SpendingFile, SpendingWalkResult,
};
use crate::ids::LoginKey;

pub(super) fn with_borrowed_entry<K, Q, V>(
    map: &mut BTreeMap<K, V>,
    key: &Q,
    own: impl FnOnce(&Q) -> K,
    update: impl FnOnce(&mut V),
) where
    K: Borrow<Q> + Ord,
    Q: Ord + ?Sized,
    V: Default,
{
    if let Some(value) = map.get_mut(key) {
        update(value);
        return;
    }
    let mut value = V::default();
    update(&mut value);
    map.insert(own(key), value);
}

fn add_chart_cost(
    buckets: &mut BTreeMap<i64, BTreeMap<String, f64>>,
    bucket: i64,
    model: &str,
    cost_usd: f64,
) {
    with_borrowed_entry(
        buckets.entry(bucket).or_default(),
        model,
        str::to_owned,
        |total| *total += cost_usd,
    );
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpendWindow {
    pub usd: f64,
    /// The `◇` total: `input` (cache-write folded in) + `output`. A maintained
    /// field (not derived on read) so the many `.tokens` read sites need no
    /// change.
    pub tokens: u64,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timed_ms: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub timed_output: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub cache_read: u64,
    /// Total named tool calls observed in this window.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tool_calls: u64,
    /// Named tool call counts in this window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
    /// Distinct sessions (threads) with activity in this window.
    #[serde(default)]
    pub sessions: u32,
}

pub(super) fn tokens_per_sec(timed_ms: u64, timed_output: u64) -> Option<u64> {
    if timed_ms == 0 {
        return None;
    }
    let ms = u128::from(timed_ms);
    let rate = (u128::from(timed_output) * 1_000 + ms / 2) / ms;
    Some(rate.min(u128::from(u64::MAX)) as u64)
}

impl SpendWindow {
    /// Rounded output tokens per second across the window's timed responses.
    pub fn tokens_per_sec(&self) -> Option<u64> {
        tokens_per_sec(self.timed_ms, self.timed_output)
    }

    /// Fold one priced entry's spend and token split into the window. `input`
    /// includes cache-write at the window level, so `tokens` stays
    /// `input + output` for the `◇` total; cache-read rides its own field.
    fn add(&mut self, usd: f64, entry: &CachedEntry) {
        self.usd += usd;
        self.tokens += entry.input + entry.cache_write + entry.output;
        self.input += entry.input + entry.cache_write;
        self.output += entry.output;
        self.cache_write += entry.cache_write;
        self.cache_read += entry.cache_read;
        if let Some(timing) = entry.timing {
            self.timed_ms += timing.ms;
            self.timed_output += timing.output;
        }
        for (name, count) in entry.tool_calls.iter() {
            let count = u64::from(count);
            self.tool_calls = self.tool_calls.saturating_add(count);
            with_borrowed_entry(&mut self.tools, name, str::to_owned, |total| {
                *total = total.saturating_add(count);
            });
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.usd += other.usd;
        self.tokens += other.tokens;
        self.input += other.input;
        self.output += other.output;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.timed_ms += other.timed_ms;
        self.timed_output += other.timed_output;
        self.tool_calls = self.tool_calls.saturating_add(other.tool_calls);
        for (name, count) in &other.tools {
            with_borrowed_entry(&mut self.tools, name.as_str(), str::to_owned, |total| {
                *total = total.saturating_add(*count);
            });
        }
        self.sessions += other.sessions;
    }

    /// The token total `rimz stats` prints: `tokens` (the sidebar's `◇`, input
    /// with cache-write plus output) plus cache-read (`◌`). The two surfaces print
    /// different totals for one window, so a doc quoting one names its surface.
    pub fn display_tokens(&self) -> u64 {
        self.tokens.saturating_add(self.cache_read)
    }

    pub fn cache_hit_percent(&self) -> Option<u8> {
        crate::agents::context::cache_hit_percent(self.cache_read, self.input)
    }
}

/// Retention and parsing bound, independent of the 364-local-day year window.
/// Entries at or beyond this age never contribute to totals, sessions, or pricing.
pub(crate) const WIDEST_SPEND_WINDOW_SECS: u64 = 365 * 86_400;

/// Margin for the mtime-based cold-parse skip, covering filesystem timestamp
/// skew and transcript rows written just before the widest window.
pub(crate) const SKIP_PARSE_MARGIN_SECS: u64 = 2 * 86_400;

/// Raw rows newer than this stay verbatim; older rows fold into
/// day/model/thread rollups so the shared cache stays bounded by recent
/// activity instead of lifetime history. Eight days keeps the seven-local-day
/// window raw with a margin.
pub(crate) const RAW_RETAIN_SECS: u64 = 8 * 86_400;

/// The headline spend window shown in the cockpit and provider dashboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpendWindowMode {
    /// Trailing 24 hours, matching RimZ's original "today" row behaviour.
    #[serde(rename = "24h")]
    Trailing24h,
    /// The local calendar day, using the global `timezone` when set.
    Today,
    /// The current activity burst since the last five-hour idle gap. For
    /// account-global tallies, a user prompt to any agent kind opens one shared
    /// burst for every provider; a workspace tally applies the same all-kind
    /// rule within its scope. Priced automation keeps an open burst alive.
    #[default]
    Session,
}

/// Resolved headline spend-window settings threaded into aggregation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadlineSpec {
    pub mode: SpendWindowMode,
    pub timezone: Option<String>,
}

/// Inclusive local-midnight starts for the nested spend and effort windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowStarts {
    pub day: u64,
    pub week: u64,
    pub month: u64,
    pub year: u64,
}

impl WindowStarts {
    /// Start today and its last 7, 30, and 364 local days in the history zone.
    /// Unrepresentable calendar starts fall back to trailing elapsed-day cutoffs.
    pub fn new(now_secs: u64, timezone: &str) -> Self {
        let now = i64::try_from(now_secs)
            .ok()
            .and_then(|second| Timestamp::from_second(second).ok())
            .map(|now| now.to_zoned_datetime(crate::config::resolve_time_zone(Some(timezone))));
        let start = |days: u32| {
            now.as_ref()
                .and_then(|now| {
                    now.checked_sub(jiff::Span::new().days(i64::from(days) - 1))
                        .ok()
                })
                .and_then(|day| day.start_of_day().ok())
                .and_then(|day| u64::try_from(day.timestamp().as_second()).ok())
                .unwrap_or_else(|| trailing_window_cutoff(now_secs, u64::from(days) * 86_400))
        };
        Self {
            day: start(1),
            week: start(7),
            month: start(30),
            year: start(364),
        }
    }
}

pub(crate) const SESSION_GAP_SECS: u64 = 5 * 3_600;

/// Stable sentinel for a session headline with no user-opened burst.
pub(crate) const NO_BURST_CUTOFF: u64 = u64::MAX;

/// Spend and token tally over the configured headline window and the last
/// 1, 7, 30, and 364 local calendar days, including today. The store
/// windows nest, with `year` the widest, while the headline is independent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpendTally {
    /// Configured headline window (`[sidebar] spend_window`): the current
    /// session by default, trailing 24 hours, or the local calendar day.
    #[serde(rename = "today")]
    pub headline: SpendWindow,
    /// Local calendar day in the published history timezone.
    #[serde(default)]
    pub day: SpendWindow,
    /// Today and the six preceding local calendar days in the history zone.
    pub week: SpendWindow,
    /// Today and the 29 preceding local calendar days in the history zone.
    pub month: SpendWindow,
    /// Today and the 363 preceding local days, matching 52 seven-day chart blocks.
    /// `#[serde(default)]` keeps an older `provider-spending.json` (which carried
    /// an `all_time` field and no `year`) readable: the stale field is ignored and
    /// `year` defaults to zero until the producer rewrites the cache next tick.
    #[serde(default)]
    pub year: SpendWindow,
}

impl SpendTally {
    /// True when nothing has been recorded in the last 364 local calendar days.
    /// `year` subsumes the other store windows, independently of the headline.
    pub fn is_zero(&self) -> bool {
        self.year.usd == 0.0
            && self.year.tokens == 0
            && self.year.tool_calls == 0
            && self.year.tools.is_empty()
    }
}

/// The result of a spending pass: the fleet-wide total plus a per-provider
/// breakdown keyed by agent kind (`"claude"`, `"codex"`, `"pi"`). The fleet
/// store reads [`Spending::total`]; each provider dashboard panel reads its own
/// entry from [`Spending::by_provider`]. The cockpit uses a separate
/// workspace-scoped tally.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spending {
    pub total: SpendTally,
    pub by_provider: BTreeMap<String, SpendTally>,
    #[serde(default)]
    pub by_login: BTreeMap<LoginKey, SpendTally>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DaySpend {
    pub usd: f64,
    /// `input` (cache-write folded in) + `output` + `cache_read`, matching
    /// `rimz stats`'s cache-inclusive `◇` token total.
    pub tokens: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct HeadlineContext<'a> {
    pub(crate) user_inputs: &'a [UserInputRecord],
    pub(crate) now_secs: u64,
    pub(crate) spec: &'a HeadlineSpec,
}

#[derive(Default)]
pub(super) struct HistoryContext<'a> {
    pub(super) roles: Option<&'a super::session_roles::RoleIndex>,
    pub(super) spend: Option<&'a super::closed_days::SpendIndex>,
}

// These collections only establish session uniqueness. Hashing avoids
// repeatedly ordering transcript paths while the final public maps retain
// their deterministic `BTreeMap` representation.
struct KeyedWindows<'a, K>(BTreeMap<K, (SpendWindow, FastHashSet<SessionKey<'a>>)>);

impl<'a, K: Ord> KeyedWindows<'a, K> {
    fn add(&mut self, key: K, entry: &CachedEntry, session: SessionKey<'a>) {
        let (window, sessions) = self.0.entry(key).or_default();
        window.add(entry.cost_usd, entry);
        sessions.insert(session);
    }

    fn finish<O: Ord>(self, mut own: impl FnMut(K) -> O) -> BTreeMap<O, SpendWindow> {
        self.0
            .into_iter()
            .map(|(key, (mut window, sessions))| {
                window.sessions = sessions.len().try_into().unwrap_or(u32::MAX);
                (own(key), window)
            })
            .collect()
    }
}

pub(crate) fn aggregate_counted_rollups(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    counted: &[impl CountedPayload],
    contested: &[CountedLocation],
    workspace: Option<&SpendScope>,
    headline: HeadlineContext<'_>,
    history: HistoryContext<'_>,
) -> SpendingWalkResult {
    #[cfg(feature = "testkit")]
    crate::testkit::WORK_COUNTERS
        .spending_fleet_folds
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let HeadlineContext {
        user_inputs,
        now_secs,
        spec,
    } = headline;
    let HistoryContext {
        roles: history_roles,
        spend: recorded,
    } = history;
    let workspace = workspace.filter(|scope| !scope.is_empty());
    let cutoffs = CountedCutoffs::from_events(counted, user_inputs, now_secs, spec);
    let mut spending = Spending::default();
    let day_cutoff_secs = local_day_start_secs(now_secs, spec.timezone.as_deref())
        .unwrap_or_else(|| trailing_window_cutoff(now_secs, 86_400));
    let mut provider_day = KeyedWindows::<&'static str>(BTreeMap::new());
    let mut login_day = KeyedWindows::<&LoginKey>(BTreeMap::new());
    let month_cutoff_secs = utc_month_start_secs(now_secs).unwrap_or_default();
    let mut login_month = KeyedWindows::<&LoginKey>(BTreeMap::new());
    let mut days = BTreeMap::<i64, DaySpend>::new();
    let mut chart = ChartSpend::default();
    let mut models = BTreeMap::<&str, (SpendTally, BTreeMap<&str, SpendWindow>)>::new();
    let mut roles = RoleTallies {
        recorded_since_secs: history_roles.and_then(|index| index.recorded_since_secs),
        ..Default::default()
    };
    let mut role_sessions = FastHashMap::default();
    let joined_roles = history_roles
        .map(|index| &index.roles)
        .filter(|roles| !roles.is_empty());
    let (zone, timezone) = history_zone(crate::config::resolve_time_zone(spec.timezone.as_deref()));
    let today = local_day_index(now_secs, Some(&timezone)).unwrap_or((now_secs / 86_400) as i64);
    chart.today = today;
    chart.hour = i64::try_from(now_secs)
        .ok()
        .and_then(|second| Timestamp::from_second(second).ok())
        .map_or((now_secs / 3_600 % 24) as i8, |now| {
            zone.to_datetime(now).hour()
        });
    let window_starts = WindowStarts::new(now_secs, &timezone);
    let fleet_rows = counted
        .iter()
        .filter(|row| {
            recorded.is_none_or(|index| !index.replaces(row.login(), row.entry().ts_secs))
        })
        .map(borrowed_counted)
        .chain(
            recorded
                .into_iter()
                .flat_map(|index| &index.rows)
                .filter(|row| within_widest_window(row.entry().ts_secs, now_secs))
                .map(borrowed_counted),
        );
    let day_boundaries = if history_roles.is_some() {
        fleet_rows
            .clone()
            .map(|row| row.entry.ts_secs)
            .fold(None, |bounds: Option<(u64, u64)>, ts| {
                Some(match bounds {
                    Some((first, last)) => (first.min(ts), last.max(ts)),
                    None => (ts, ts),
                })
            })
            .map(|(first, last)| local_day_boundaries(first, last, zone.clone()))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    for counted in fleet_rows {
        let provider = counted.kind;
        let entry = counted.entry;
        accum(
            &mut spending.total,
            entry,
            now_secs,
            cutoffs.total,
            window_starts,
        );
        with_borrowed_entry(
            &mut spending.by_login,
            counted.login,
            LoginKey::clone,
            |tally| accum(tally, entry, now_secs, cutoffs.total, window_starts),
        );
        with_borrowed_entry(
            &mut spending.by_provider,
            provider,
            str::to_owned,
            |tally| accum(tally, entry, now_secs, cutoffs.total, window_starts),
        );
        if entry.ts_secs >= day_cutoff_secs && within_widest_window(entry.ts_secs, now_secs) {
            login_day.add(counted.login, entry, counted.session_key);
            provider_day.add(provider, entry, counted.session_key);
        }
        if entry.ts_secs >= month_cutoff_secs && within_widest_window(entry.ts_secs, now_secs) {
            login_month.add(counted.login, entry, counted.session_key);
        }
        if history_roles.is_some() {
            let index =
                day_boundaries.partition_point(|(start, _)| *start <= i128::from(entry.ts_secs));
            let day = index
                .checked_sub(1)
                .map(|index| day_boundaries[index].1)
                .unwrap_or((entry.ts_secs / 86_400) as i64);
            let cell = days.entry(day).or_default();
            cell.usd += entry.cost_usd;
            cell.tokens += entry.input + entry.cache_write + entry.output + entry.cache_read;

            let model = entry.model.as_deref().unwrap_or_default();
            let age = today - day;
            if entry.cost_usd != 0.0 {
                if (0..8).contains(&age)
                    && !entry.rolled
                    && let Ok(second) = i64::try_from(entry.ts_secs)
                    && let Ok(timestamp) = Timestamp::from_second(second)
                {
                    let hour = day * 24 + i64::from(zone.to_datetime(timestamp).hour());
                    add_chart_cost(&mut chart.hours, hour, model, entry.cost_usd);
                }
                if (0..30).contains(&age) {
                    add_chart_cost(&mut chart.days, day, model, entry.cost_usd);
                }
                if (0..364).contains(&age) {
                    let end = today - (age / 7) * 7;
                    add_chart_cost(&mut chart.weeks, end, model, entry.cost_usd);
                }
            }
            let (tally, producers) = models.entry(model).or_default();
            accum(tally, entry, now_secs, u64::MAX, window_starts);
            let producer = producers.entry(provider).or_default();
            if within_widest_window(entry.ts_secs, now_secs) {
                producer.add(entry.cost_usd, entry);
            }
            if let Some(index) = joined_roles {
                let session = counted.session_key;
                let SessionKey::Native { thread_id, .. } = session else {
                    continue;
                };
                let Some(role) = index
                    .get(provider)
                    .and_then(|sessions| sessions.get(thread_id))
                else {
                    continue;
                };
                let placement = role.placement(provider);
                role_sessions
                    .entry((placement, session))
                    .and_modify(|youngest: &mut u64| *youngest = (*youngest).max(entry.ts_secs))
                    .or_insert(entry.ts_secs);
                roles.with_entry(placement, |role_tally| {
                    accum(
                        &mut role_tally.tally,
                        entry,
                        now_secs,
                        cutoffs.total,
                        window_starts,
                    );
                });
                match role.owner_placement() {
                    Some(owner) => roles.with_entry(owner, |owner_tally| {
                        accum(
                            &mut owner_tally.tally,
                            entry,
                            now_secs,
                            cutoffs.total,
                            window_starts,
                        );
                    }),
                    None if matches!(
                        placement,
                        super::session_roles::Placement::Subagent { .. }
                    ) =>
                    {
                        accum(
                            &mut roles.ownerless_subagents,
                            entry,
                            now_secs,
                            cutoffs.total,
                            window_starts,
                        );
                    }
                    None => {}
                }
            }
        }
    }

    add_spending_sessions(
        &mut spending,
        files,
        cache,
        now_secs,
        cutoffs.total,
        window_starts,
        recorded,
    );
    for ((placement, _), youngest) in role_sessions {
        roles.with_entry(placement, |role_tally| {
            bump_sessions(
                &mut role_tally.tally,
                youngest,
                now_secs,
                cutoffs.total,
                window_starts,
            );
        });
    }
    if let Some(index) = history_roles {
        super::session_effort::fold(index, &mut roles, now_secs, window_starts);
    }

    let workspace = workspace.map_or_else(
        || ScopedSpending {
            day_cutoff_secs,
            ..Default::default()
        },
        |scope| {
            let selected = counted
                .iter()
                .filter(|row| row.origin().is_some_and(|origin| scope.contains(origin)))
                .map(borrowed_counted);
            let table = indexed_files(files, cache);
            let scoped_files = table
                .iter()
                .flatten()
                .filter(|file| {
                    file.cache
                        .origin_path
                        .as_deref()
                        .is_some_and(|origin| scope.contains(origin))
                })
                .map(IndexedFile::scoped);
            let originless_files = table
                .iter()
                .flatten()
                .filter(|file| file.cache.origin_path.is_none())
                .map(IndexedFile::scoped);
            aggregate_scoped_rollups(
                selected,
                scoped_files,
                originless_files,
                &contested_session_keys(&table, contested),
                scope,
                headline,
            )
        },
    );

    SpendingWalkResult {
        session_start_secs: cutoffs.session_start_secs,
        spending,
        workspace,
        provider_day: provider_day.finish(str::to_owned),
        login_day: login_day.finish(LoginKey::clone),
        day_cutoff_secs,
        login_month: login_month.finish(LoginKey::clone),
        month_cutoff_secs,
        days,
        chart,
        timezone,
        models: models
            .into_iter()
            .map(|(model, (tally, producers))| {
                // Every model entry records at least one producer above.
                let (kind, _) = producers
                    .into_iter()
                    .max_by(|(a_kind, a), (b_kind, b)| {
                        a.usd
                            .total_cmp(&b.usd)
                            .then_with(|| a.tokens.cmp(&b.tokens))
                            .then_with(|| b_kind.cmp(a_kind))
                    })
                    .expect("each model has a producing kind");
                (
                    model.to_owned(),
                    ModelTally {
                        tally,
                        kind: kind.to_owned(),
                    },
                )
            })
            .collect(),
        stats: Default::default(),
        roles,
    }
}

#[derive(Clone, Copy)]
struct ScopedFile<'a> {
    kind: &'static str,
    session_key: SessionKey<'a>,
    cache: &'a FileCacheEntry,
}

/// A file without an origin is in no scope, so its rows stay out of the
/// scope's figures, yet a live card in scope may run on its session (an
/// Antigravity transcript names no folder). Its spend from before the day
/// cutoff becomes that session's live baseline, and its spend from before the
/// headline cutoff its headline baseline, so the card adds only each window's.
fn aggregate_scoped_rollups<'a>(
    counted: impl Iterator<Item = Counted<'a>> + Clone,
    files: impl Iterator<Item = ScopedFile<'a>>,
    originless: impl Iterator<Item = ScopedFile<'a>>,
    contested: &FastHashSet<SessionKey<'a>>,
    scope: &SpendScope,
    headline: HeadlineContext<'_>,
) -> ScopedSpending {
    let HeadlineContext {
        user_inputs,
        now_secs,
        spec,
    } = headline;
    let day_cutoff_secs = local_day_start_secs(now_secs, spec.timezone.as_deref())
        .unwrap_or_else(|| trailing_window_cutoff(now_secs, 86_400));
    if scope.is_empty() {
        return ScopedSpending {
            day_cutoff_secs,
            ..Default::default()
        };
    }
    let cutoff = uniform_headline_cutoff(spec, now_secs).unwrap_or_else(|| {
        let prompts = user_inputs.iter().filter_map(|record| {
            record
                .origin
                .as_deref()
                .filter(|origin| scope.contains(origin))?;
            u64::try_from(record.at.as_second()).ok()
        });
        burst_cutoff(
            prompts,
            counted.clone().map(|row| row.entry.ts_secs),
            now_secs,
        )
    });
    let (_, timezone) = history_zone(crate::config::resolve_time_zone(spec.timezone.as_deref()));
    let window_starts = WindowStarts::new(now_secs, &timezone);
    let mut tally = SpendTally::default();
    let mut day = SpendWindow::default();
    let mut day_sessions = FastHashSet::default();
    let mut session_totals = FastHashMap::<SessionKey<'_>, (u64, f64)>::default();
    for row in counted {
        let entry = row.entry;
        accum(&mut tally, entry, now_secs, cutoff, window_starts);
        if entry.ts_secs >= day_cutoff_secs && within_widest_window(entry.ts_secs, now_secs) {
            day.add(entry.cost_usd, entry);
            day_sessions.insert(row.session_key);
        }
        if within_widest_window(entry.ts_secs, now_secs) && !contested.contains(&row.session_key) {
            session_totals
                .entry(row.session_key)
                .and_modify(|(youngest, usd)| {
                    *youngest = (*youngest).max(entry.ts_secs);
                    *usd += entry.cost_usd;
                })
                .or_insert((entry.ts_secs, entry.cost_usd));
        }
    }
    add_scoped_sessions(
        &mut tally,
        files,
        contested,
        &mut session_totals,
        now_secs,
        cutoff,
        window_starts,
    );
    let mut live_baselines: BTreeMap<String, f64> = session_totals
        .into_iter()
        .filter(|(_, (youngest, _))| within_raw_retain_window(*youngest, now_secs))
        .map(|(session, (_, usd))| (session.materialize(), usd))
        .collect();
    let mut headline_live_baselines = BTreeMap::new();
    for (session, before) in originless_session_spend(originless, day_cutoff_secs, cutoff, now_secs)
    {
        if live_baselines.contains_key(&session) {
            continue;
        }
        if before.headline != before.day {
            headline_live_baselines.insert(session.clone(), before.headline);
        }
        if before.day > 0.0 {
            live_baselines.insert(session, before.day);
        }
    }
    day.sessions = day_sessions.len().try_into().unwrap_or(u32::MAX);
    ScopedSpending {
        tally,
        headline_cutoff_secs: cutoff,
        live_baselines,
        headline_live_baselines,
        day,
        day_cutoff_secs,
    }
}

struct CountedCutoffs {
    total: u64,
    session_start_secs: Option<u64>,
}

impl CountedCutoffs {
    fn from_events(
        counted: &[impl CountedPayload],
        user_inputs: &[UserInputRecord],
        now_secs: u64,
        spec: &HeadlineSpec,
    ) -> Self {
        let prompts = user_inputs
            .iter()
            .filter_map(|record| u64::try_from(record.at.as_second()).ok());

        let session_start = burst_cutoff(
            prompts,
            counted.iter().map(|row| row.entry().ts_secs),
            now_secs,
        );
        let uniform = uniform_headline_cutoff(spec, now_secs);
        Self {
            total: uniform.unwrap_or(session_start),
            session_start_secs: (session_start != NO_BURST_CUTOFF).then_some(session_start),
        }
    }
}

/// Session counts prefer a row's trimmed, non-empty native thread id, then the
/// adapter's path-derived native session id, then transcript file grouping.
/// Claude subagent files name their parent's native session.
/// Each thread is single-provider; we track its youngest entry and bump every
/// window that youngest reading still falls within. Counted from the raw
/// cached entries (not the deduped set) since a thread that ran is a thread,
/// regardless of which file a duplicated turn was kept in.
fn add_spending_sessions<'a>(
    spending: &mut Spending,
    files: &'a [SpendingFile],
    cache: &'a SpendingDiskCache,
    now_secs: u64,
    headline_cutoff: u64,
    window_starts: WindowStarts,
    recorded: Option<&'a super::closed_days::SpendIndex>,
) {
    let mut threads = FastHashMap::<SessionKey<'a>, (&'static str, u64)>::with_capacity_and_hasher(
        files.len(),
        foldhash::fast::RandomState::default(),
    );
    let mut login_threads =
        FastHashMap::<(&'a LoginKey, SessionKey<'a>), u64>::with_capacity_and_hasher(
            files.len(),
            foldhash::fast::RandomState::default(),
        );
    for SpendingFile {
        adapter,
        login,
        path: file,
        ..
    } in files
    {
        let Some(cached_file) = cache.files.get(file.to_string_lossy().as_ref()) else {
            continue;
        };
        let file_key = file_session_key(adapter, file);
        for entry in &cached_file.entries {
            if recorded.is_some_and(|index| index.replaces(login, entry.ts_secs)) {
                continue;
            }
            let session = session_key(adapter.spec().kind, file_key, entry);
            login_threads
                .entry((login, session))
                .and_modify(|ts| *ts = (*ts).max(entry.ts_secs))
                .or_insert(entry.ts_secs);
            threads
                .entry(session)
                .and_modify(|(_, ts)| *ts = (*ts).max(entry.ts_secs))
                .or_insert((adapter.spec().kind, entry.ts_secs));
        }
    }
    for row in recorded
        .into_iter()
        .flat_map(|index| index.rows.iter().chain(&index.sessions))
    {
        let ts = row.entry().ts_secs;
        if !within_widest_window(ts, now_secs) {
            continue;
        }
        let session = row.session_key();
        login_threads
            .entry((row.login(), session))
            .and_modify(|youngest| *youngest = (*youngest).max(ts))
            .or_insert(ts);
        threads
            .entry(session)
            .and_modify(|(_, youngest)| *youngest = (*youngest).max(ts))
            .or_insert((row.kind(), ts));
    }
    for (provider, youngest) in threads.values() {
        bump_sessions(
            &mut spending.total,
            *youngest,
            now_secs,
            headline_cutoff,
            window_starts,
        );
        with_borrowed_entry(
            &mut spending.by_provider,
            *provider,
            str::to_owned,
            |tally| bump_sessions(tally, *youngest, now_secs, headline_cutoff, window_starts),
        );
    }
    for ((login, _), youngest) in login_threads {
        with_borrowed_entry(&mut spending.by_login, login, LoginKey::clone, |tally| {
            bump_sessions(tally, youngest, now_secs, headline_cutoff, window_starts);
        });
    }
}

/// An originless session's spend from before each cutoff a live card's cost
/// is counted above.
#[derive(Default)]
struct OriginlessBaseline {
    youngest_secs: u64,
    day: f64,
    headline: f64,
}

/// Each recent originless session's spend from before `day_cutoff_secs` and
/// before `headline_cutoff_secs`. Deduplicates per session through
/// `SidechainDedup` so a resumed parser's re-emitted copy (such as
/// Antigravity's timed follow-up) counts once, while keyless rows stay counted
/// once each. A session whose youngest row is past the raw retain window is
/// left out, as the scoped baselines leave theirs.
fn originless_session_spend<'a>(
    files: impl Iterator<Item = ScopedFile<'a>>,
    day_cutoff_secs: u64,
    headline_cutoff_secs: u64,
    now_secs: u64,
) -> impl Iterator<Item = (String, OriginlessBaseline)> {
    let mut sessions = FastHashMap::<SessionKey<'a>, SidechainDedup<&'a CachedEntry>>::default();
    for file in files {
        for entry in file
            .cache
            .entries
            .iter()
            .filter(|entry| within_widest_window(entry.ts_secs, now_secs))
        {
            let session = session_key(file.kind, file.session_key, entry);
            sessions.entry(session).or_default().insert(entry);
        }
    }
    sessions.into_iter().filter_map(move |(session, deduped)| {
        let mut baseline = OriginlessBaseline::default();
        for entry in deduped.into_counted() {
            baseline.youngest_secs = baseline.youngest_secs.max(entry.ts_secs);
            if entry.ts_secs < day_cutoff_secs {
                baseline.day += entry.cost_usd;
            }
            if entry.ts_secs < headline_cutoff_secs {
                baseline.headline += entry.cost_usd;
            }
        }
        within_raw_retain_window(baseline.youngest_secs, now_secs)
            .then(|| (session.materialize(), baseline))
    })
}

fn add_scoped_sessions<'a>(
    tally: &mut SpendTally,
    files: impl Iterator<Item = ScopedFile<'a>>,
    contested: &FastHashSet<SessionKey<'a>>,
    session_totals: &mut FastHashMap<SessionKey<'a>, (u64, f64)>,
    now_secs: u64,
    headline_cutoff: u64,
    window_starts: WindowStarts,
) {
    let mut threads = FastHashMap::<SessionKey<'a>, u64>::default();
    let mut deduped_sessions =
        FastHashMap::<SessionKey<'a>, SidechainDedup<&'a CachedEntry>>::default();
    for file in files {
        for entry in &file.cache.entries {
            let session = session_key(file.kind, file.session_key, entry);
            threads
                .entry(session)
                .and_modify(|ts| *ts = (*ts).max(entry.ts_secs))
                .or_insert(entry.ts_secs);
            if contested.contains(&session) {
                deduped_sessions.entry(session).or_default().insert(entry);
            }
        }
    }
    for youngest in threads.values() {
        bump_sessions(tally, *youngest, now_secs, headline_cutoff, window_starts);
    }
    for (session, deduped) in deduped_sessions {
        if let Some(total) = deduped
            .into_counted()
            .into_iter()
            .filter(|entry| within_widest_window(entry.ts_secs, now_secs))
            .map(|entry| (entry.ts_secs, entry.cost_usd))
            .reduce(|(youngest, usd), (ts, cost)| (youngest.max(ts), usd + cost))
        {
            session_totals.insert(session, total);
        }
    }
}

/// The roots that define one cockpit scope: the project root plus grouped
/// worktree roots. Roots are lexical absolute paths; unreadable or relative
/// origins do not enter the scope.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpendScope {
    roots: Vec<PathBuf>,
}

impl SpendScope {
    pub fn from_roots(project_root: Option<&Path>, worktree_roots: &[PathBuf]) -> Self {
        Self::for_workspace(project_root, worktree_roots, None)
    }

    /// The cockpit scope for a room: its project root, the live `git worktree
    /// list` checkout roots, and — the durable part — the repo's worktree-home
    /// directory (the resolved `[agents.worktree] dir` template, e.g.
    /// `…/<repo>-worktrees`). The home is a path prefix, so a session recorded
    /// under a worktree that has since been removed still scopes in, where the
    /// live worktree list alone would drop it the moment cleanup ran.
    pub fn for_workspace(
        project_root: Option<&Path>,
        worktree_roots: &[PathBuf],
        worktree_home: Option<&Path>,
    ) -> Self {
        let mut roots: Vec<PathBuf> = project_root
            .into_iter()
            .chain(worktree_roots.iter().map(PathBuf::as_path))
            .chain(worktree_home)
            .map(crate::utils::path::normalize_path_lexical)
            .filter(|root| root.is_absolute())
            .collect();
        roots.sort();
        roots.dedup();
        Self { roots }
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn hash(&self) -> String {
        let mut hasher = Sha256::new();
        for root in &self.roots {
            hasher.update(root.to_string_lossy().as_bytes());
            hasher.update([0]);
        }
        hex::encode(hasher.finalize())
    }

    pub(crate) fn contains(&self, origin: &Path) -> bool {
        if !origin.is_absolute() {
            return false;
        }
        // Parser and trusted-override origins are normalized when cached. Keep
        // a defensive slow path for a hand-edited or older cache without
        // allocating a fresh `PathBuf` for every entry in the common case.
        let normalized;
        let origin = if origin
            .components()
            .any(|component| component == std::path::Component::ParentDir)
        {
            normalized = crate::utils::path::normalize_path_lexical(origin);
            normalized.as_path()
        } else {
            origin
        };
        if !origin.is_absolute() {
            return false;
        }
        self.roots.iter().any(|root| origin.starts_with(root))
    }
}

pub(crate) fn stamp_file_origin(entry: &mut FileCacheEntry, origin: &Path) -> bool {
    let origin = crate::utils::path::normalize_path_lexical(origin);
    if entry.origin_path.as_ref() != Some(&origin) {
        entry.origin_path = Some(origin.clone());
        return true;
    }
    false
}

pub(crate) fn origin_path(raw: Option<&str>) -> Option<PathBuf> {
    normalized_absolute_path(&PathBuf::from(raw?.trim()))
}

pub(crate) fn normalized_absolute_path(path: &Path) -> Option<PathBuf> {
    let normalized = crate::utils::path::normalize_path_lexical(path);
    normalized.is_absolute().then_some(normalized)
}

pub(crate) trait DedupPayload {
    fn entry(&self) -> &CachedEntry;
}

impl DedupPayload for &CachedEntry {
    fn entry(&self) -> &CachedEntry {
        self
    }
}

pub(crate) trait CountedPayload: DedupPayload {
    fn login(&self) -> &LoginKey;
    fn kind(&self) -> &'static str;
    fn origin(&self) -> Option<&Path>;
    fn session_key(&self) -> SessionKey<'_>;
}

pub(crate) struct SidechainDedup<P> {
    by_exact_key: FastHashMap<(Box<str>, Option<Box<str>>), P>,
    by_provider_key: FastHashMap<Box<str>, P>,
    msg_has_non_sidechain: FastHashMap<Box<str>, bool>,
    free: Vec<P>,
}

impl<P> Default for SidechainDedup<P> {
    fn default() -> Self {
        Self {
            by_exact_key: FastHashMap::default(),
            by_provider_key: FastHashMap::default(),
            msg_has_non_sidechain: FastHashMap::default(),
            free: Vec::new(),
        }
    }
}

impl<P: DedupPayload> SidechainDedup<P> {
    pub(crate) fn insert(&mut self, payload: P) {
        let Some(msg_id) = payload.entry().message_id.clone() else {
            if let Some(key) = payload.entry().dedup_key.clone() {
                self.by_provider_key.entry(key).or_insert(payload);
                return;
            }
            self.free.push(payload);
            return;
        };
        let request_id = payload.entry().request_id.clone();
        let is_sidechain = payload.entry().is_sidechain;
        let has_non_sidechain = self
            .msg_has_non_sidechain
            .entry(msg_id.clone())
            .or_insert(false);
        if !is_sidechain {
            *has_non_sidechain = true;
        }
        let exact_key = (msg_id, request_id);
        match self.by_exact_key.entry(exact_key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if should_replace_duplicate(payload.entry(), entry.get().entry()) {
                    entry.insert(payload);
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(payload);
            }
        }
    }

    pub(crate) fn into_counted(self) -> Vec<P> {
        let mut counted = Vec::new();
        let mut keyed = self.by_exact_key.into_iter().collect::<Vec<_>>();
        keyed.sort_by(|(left, _), (right, _)| left.cmp(right));
        for ((msg_id, _), payload) in keyed {
            let is_sidechain_replay = payload.entry().is_sidechain
                && self
                    .msg_has_non_sidechain
                    .get(msg_id.as_ref())
                    .copied()
                    .unwrap_or(false);
            if !is_sidechain_replay {
                counted.push(payload);
            }
        }
        let mut provider_keyed = self.by_provider_key.into_iter().collect::<Vec<_>>();
        provider_keyed.sort_by(|(left, _), (right, _)| left.cmp(right));
        counted.extend(provider_keyed.into_iter().map(|(_, payload)| payload));
        counted.extend(self.free);
        counted
    }
}

pub(crate) fn should_replace_duplicate(candidate: &CachedEntry, existing: &CachedEntry) -> bool {
    if candidate.is_sidechain != existing.is_sidechain {
        return existing.is_sidechain;
    }

    let candidate_tokens = entry_token_total(candidate);
    let existing_tokens = entry_token_total(existing);
    if candidate_tokens == existing_tokens && candidate.has_speed == existing.has_speed {
        return candidate.timing.map(|timing| timing.ms) > existing.timing.map(|timing| timing.ms);
    }
    should_replace_usage_duplicate(
        candidate_tokens,
        candidate.has_speed,
        existing_tokens,
        existing.has_speed,
    )
}

/// Prefer the more complete form of one provider request. Kept independent of
/// [`CachedEntry`] so incremental consumers can apply the same replacement
/// policy without materializing a historical spending row.
pub(crate) fn should_replace_usage_duplicate(
    candidate_tokens: u64,
    candidate_has_speed: bool,
    existing_tokens: u64,
    existing_has_speed: bool,
) -> bool {
    if candidate_tokens != existing_tokens {
        return candidate_tokens > existing_tokens;
    }

    candidate_has_speed && !existing_has_speed
}

fn entry_token_total(entry: &CachedEntry) -> u64 {
    entry
        .input
        .saturating_add(entry.output)
        .saturating_add(entry.cache_write)
        .saturating_add(entry.cache_read)
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum SessionKey<'a> {
    Native {
        kind: &'static str,
        thread_id: &'a str,
    },
    File(&'a Path),
}

impl SessionKey<'_> {
    fn materialize(self) -> String {
        match self {
            Self::Native { kind, thread_id } => {
                let mut key = String::with_capacity(kind.len() + 1 + thread_id.len());
                key.push_str(kind);
                key.push(':');
                key.push_str(thread_id);
                key
            }
            Self::File(path) => path.to_string_lossy().into_owned(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Counted<'a> {
    login: &'a LoginKey,
    kind: &'static str,
    origin: Option<&'a Path>,
    session_key: SessionKey<'a>,
    entry: &'a CachedEntry,
}

fn borrowed_counted(row: &impl CountedPayload) -> Counted<'_> {
    Counted {
        login: row.login(),
        kind: row.kind(),
        origin: row.origin(),
        session_key: row.session_key(),
        entry: row.entry(),
    }
}

impl DedupPayload for Counted<'_> {
    fn entry(&self) -> &CachedEntry {
        self.entry
    }
}

impl CountedPayload for Counted<'_> {
    fn login(&self) -> &LoginKey {
        self.login
    }
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn origin(&self) -> Option<&Path> {
        self.origin
    }

    fn session_key(&self) -> SessionKey<'_> {
        self.session_key
    }
}

/// Exact position of a cached row in the file table keyed by the walker's
/// cache generation and spending-file signature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CountedLocation {
    pub(crate) file_index: usize,
    pub(crate) entry_index: usize,
}

struct LocatedCounted<'a> {
    location: CountedLocation,
    entry: &'a CachedEntry,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum DedupComponent<'a> {
    Message(&'a str),
    Provider(&'a str),
}

pub(super) fn contested_session_locations(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
) -> Vec<CountedLocation> {
    let mut owners =
        FastHashMap::<DedupComponent<'_>, (SessionKey<'_>, CountedLocation)>::default();
    let mut contested = FastHashMap::default();
    for (file_index, file) in files.iter().enumerate() {
        let Some(cached) = cache.files.get(file.path.to_string_lossy().as_ref()) else {
            continue;
        };
        let file_key = file_session_key(file.adapter, &file.path);
        for (entry_index, entry) in cached.entries.iter().enumerate() {
            let Some(component) = entry
                .message_id
                .as_deref()
                .map(DedupComponent::Message)
                .or_else(|| entry.dedup_key.as_deref().map(DedupComponent::Provider))
            else {
                continue;
            };
            let session = session_key(file.adapter.spec().kind, file_key, entry);
            let location = CountedLocation {
                file_index,
                entry_index,
            };
            let (owner_session, owner_location) =
                owners.entry(component).or_insert((session, location));
            if owner_location.file_index != file_index || *owner_session != session {
                contested.entry(*owner_session).or_insert(*owner_location);
                contested.entry(session).or_insert(location);
            }
        }
    }
    contested.into_values().collect()
}

fn contested_session_keys<'a>(
    table: &[Option<IndexedFile<'a>>],
    locations: &[CountedLocation],
) -> FastHashSet<SessionKey<'a>> {
    if locations.is_empty() {
        return FastHashSet::default();
    }
    locations
        .iter()
        .map(|location| {
            let (file, entry) = resolve_location(table, *location);
            session_key(file.file.adapter.spec().kind, file.session_key, entry)
        })
        .collect()
}

impl DedupPayload for LocatedCounted<'_> {
    fn entry(&self) -> &CachedEntry {
        self.entry
    }
}

pub(crate) fn dedup_cached_entries<'a>(
    files: &'a [SpendingFile],
    cache: &'a SpendingDiskCache,
) -> SidechainDedup<Counted<'a>> {
    let mut deduped = SidechainDedup::default();
    for SpendingFile {
        adapter,
        path: file,
        login,
    } in files
    {
        let kind = adapter.spec().kind;
        let Some(cached_file) = cache.files.get(file.to_string_lossy().as_ref()) else {
            continue;
        };
        let file_key = file_session_key(adapter, file);
        for entry in &cached_file.entries {
            deduped.insert(Counted {
                login,
                kind,
                origin: cached_file.origin_path.as_deref(),
                session_key: session_key(kind, file_key, entry),
                entry,
            });
        }
    }
    deduped
}

pub(crate) fn dedup_cached_entry_locations(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
) -> Vec<CountedLocation> {
    let mut deduped = SidechainDedup::default();
    for (file_index, SpendingFile { path: file, .. }) in files.iter().enumerate() {
        let Some(cached_file) = cache.files.get(file.to_string_lossy().as_ref()) else {
            continue;
        };
        for (entry_index, entry) in cached_file.entries.iter().enumerate() {
            deduped.insert(LocatedCounted {
                location: CountedLocation {
                    file_index,
                    entry_index,
                },
                entry,
            });
        }
    }
    deduped
        .into_counted()
        .into_iter()
        .map(|counted| counted.location)
        .collect()
}

pub(crate) fn indexed_counted_entries<'a>(
    files: &'a [SpendingFile],
    cache: &'a SpendingDiskCache,
    locations: &[CountedLocation],
) -> Vec<Counted<'a>> {
    let table = indexed_files(files, cache);
    let mut counted = Vec::with_capacity(locations.len());
    counted.extend(
        locations
            .iter()
            .filter_map(|location| resolve_counted(&table, *location)),
    );
    counted
}

pub(super) fn aggregate_scoped_locations(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    locations: &[CountedLocation],
    contested: &[CountedLocation],
    scope: &SpendScope,
    headline: HeadlineContext<'_>,
) -> CachedScopedSpending {
    let mut table = indexed_files(files, cache);
    let has_discovered_file = table.iter().any(Option::is_some);
    for file in table.iter_mut().flatten() {
        file.selected = file
            .cache
            .origin_path
            .as_deref()
            .is_some_and(|origin| scope.contains(origin));
    }
    let contested = contested_session_keys(&table, contested);
    let counted = locations
        .iter()
        .filter_map(|location| resolve_counted(&table, *location));
    let scoped_files = table
        .iter()
        .flatten()
        .filter(|file| file.selected)
        .map(IndexedFile::scoped);
    let originless_files = table
        .iter()
        .flatten()
        .filter(|file| file.cache.origin_path.is_none())
        .map(IndexedFile::scoped);
    CachedScopedSpending {
        has_discovered_file,
        scoped: aggregate_scoped_rollups(
            counted,
            scoped_files,
            originless_files,
            &contested,
            scope,
            headline,
        ),
    }
}

struct IndexedFile<'a> {
    file: &'a SpendingFile,
    session_key: SessionKey<'a>,
    cache: &'a FileCacheEntry,
    selected: bool,
}

impl<'a> IndexedFile<'a> {
    fn scoped(&self) -> ScopedFile<'a> {
        ScopedFile {
            kind: self.file.adapter.spec().kind,
            session_key: self.session_key,
            cache: self.cache,
        }
    }
}

fn indexed_files<'a>(
    files: &'a [SpendingFile],
    cache: &'a SpendingDiskCache,
) -> Vec<Option<IndexedFile<'a>>> {
    files
        .iter()
        .map(|file| {
            cache
                .files
                .get(file.path.to_string_lossy().as_ref())
                .map(|cached| IndexedFile {
                    file,
                    session_key: file_session_key(file.adapter, &file.path),
                    cache: cached,
                    selected: true,
                })
        })
        .collect()
}

fn resolve_file<'a, 't>(
    table: &'t [Option<IndexedFile<'a>>],
    file_index: usize,
) -> &'t IndexedFile<'a> {
    // Memo locations are keyed by the exact file signature and cache generation.
    table
        .get(file_index)
        .and_then(Option::as_ref)
        .expect("counted location must resolve under its memo key")
}

fn resolve_entry<'a>(file: &IndexedFile<'a>, entry_index: usize) -> &'a CachedEntry {
    // Memo locations are keyed by the exact file signature and cache generation.
    file.cache
        .entries
        .get(entry_index)
        .expect("counted entry must resolve under its memo key")
}

fn resolve_location<'a, 't>(
    table: &'t [Option<IndexedFile<'a>>],
    location: CountedLocation,
) -> (&'t IndexedFile<'a>, &'a CachedEntry) {
    let file = resolve_file(table, location.file_index);
    (file, resolve_entry(file, location.entry_index))
}

fn resolve_counted<'a>(
    table: &[Option<IndexedFile<'a>>],
    location: CountedLocation,
) -> Option<Counted<'a>> {
    let file = resolve_file(table, location.file_index);
    if !file.selected {
        return None;
    }
    let entry = resolve_entry(file, location.entry_index);
    Some(Counted {
        login: &file.file.login,
        kind: file.file.adapter.spec().kind,
        origin: file.cache.origin_path.as_deref(),
        session_key: session_key(file.file.adapter.spec().kind, file.session_key, entry),
        entry,
    })
}

fn uniform_headline_cutoff(spec: &HeadlineSpec, now_secs: u64) -> Option<u64> {
    match spec.mode {
        SpendWindowMode::Trailing24h => Some(trailing_window_cutoff(now_secs, 86_400)),
        SpendWindowMode::Today => Some(
            local_day_start_secs(now_secs, spec.timezone.as_deref())
                .unwrap_or_else(|| trailing_window_cutoff(now_secs, 86_400)),
        ),
        SpendWindowMode::Session => None,
    }
}

fn trailing_window_cutoff(now_secs: u64, span_secs: u64) -> u64 {
    now_secs
        .checked_sub(span_secs)
        .map_or(0, |cutoff| cutoff.saturating_add(1))
}

/// Epoch second of local midnight in the configured or system timezone.
pub fn local_day_start_secs(now_secs: u64, tz: Option<&str>) -> Option<u64> {
    let now = Timestamp::from_second(i64::try_from(now_secs).ok()?).ok()?;
    let zone = crate::config::resolve_time_zone(tz);
    let start = now.to_zoned_datetime(zone).start_of_day().ok()?.timestamp();
    u64::try_from(start.as_second()).ok()
}

/// Epoch second of 00:00 UTC on the current month's first day.
pub fn utc_month_start_secs(now_secs: u64) -> Option<u64> {
    let now = Timestamp::from_second(i64::try_from(now_secs).ok()?).ok()?;
    let utc = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let start = jiff::civil::Date::new(utc.year(), utc.month(), 1)
        .ok()?
        .at(0, 0, 0, 0)
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .ok()?;
    u64::try_from(start.timestamp().as_second()).ok()
}

/// Local civil date expressed as days since 1970-01-01, for published history.
pub fn local_day_index(now_secs: u64, tz: Option<&str>) -> Option<i64> {
    let now = Timestamp::from_second(i64::try_from(now_secs).ok()?).ok()?;
    let local = now.to_zoned_datetime(crate::config::resolve_time_zone(tz));
    Some((now.as_second() + i64::from(local.offset().seconds())).div_euclid(86_400))
}

pub(super) fn history_zone(zone: jiff::tz::TimeZone) -> (jiff::tz::TimeZone, String) {
    if let Some(name) = zone.iana_name() {
        let name = name.to_owned();
        return (zone, name);
    }
    static WARN_UNNAMED_ZONE: std::sync::Once = std::sync::Once::new();
    WARN_UNNAMED_ZONE.call_once(|| {
        tracing::warn!("spending history uses UTC because the system timezone has no IANA name; set timezone in config to a named zone");
    });
    (jiff::tz::TimeZone::UTC, "UTC".to_owned())
}

fn local_day_boundaries(first: u64, last: u64, zone: jiff::tz::TimeZone) -> Vec<(i128, i64)> {
    let Some(mut day) = i64::try_from(first)
        .ok()
        .and_then(|second| Timestamp::from_second(second).ok())
        .and_then(|first| first.to_zoned_datetime(zone).start_of_day().ok())
    else {
        return Vec::new();
    };
    let mut boundaries = Vec::new();
    while i128::from(day.timestamp().as_second()) <= i128::from(last) {
        let start = day.timestamp().as_second();
        let date = (start + i64::from(day.offset().seconds())).div_euclid(86_400);
        boundaries.push((i128::from(start), date));
        let Ok(next) = day
            .checked_add(jiff::Span::new().days(1))
            .and_then(|day| day.start_of_day())
        else {
            break;
        };
        day = next;
    }
    boundaries
}

fn burst_cutoff(
    prompts: impl Iterator<Item = u64>,
    activity: impl Iterator<Item = u64>,
    now_secs: u64,
) -> u64 {
    let mut events = prompts.map(|ts| (ts, true)).collect::<Vec<_>>();
    if events.is_empty() {
        return NO_BURST_CUTOFF;
    }
    events.extend(activity.map(|ts| (ts, false)));
    events.sort_unstable();

    let mut newer = now_secs;
    let mut oldest_prompt = None;
    for (ts_secs, is_prompt) in events.into_iter().rev() {
        if newer.saturating_sub(ts_secs) >= SESSION_GAP_SECS {
            break;
        }
        if is_prompt {
            oldest_prompt = Some(ts_secs);
        }
        newer = ts_secs;
    }
    oldest_prompt.unwrap_or(NO_BURST_CUTOFF)
}

fn accum(
    tally: &mut SpendTally,
    entry: &CachedEntry,
    now_secs: u64,
    headline_cutoff: u64,
    window_starts: WindowStarts,
) {
    let usd = entry.cost_usd;
    // Store-window bucketing compares inclusive history-zone local-day starts.
    // The configured headline window is independent and may be calendar-day or session scoped.
    if !within_widest_window(entry.ts_secs, now_secs) {
        return;
    }
    if entry.ts_secs >= window_starts.year {
        tally.year.add(usd, entry);
    }
    if entry.ts_secs >= window_starts.month {
        tally.month.add(usd, entry);
    }
    if entry.ts_secs >= window_starts.week {
        tally.week.add(usd, entry);
    }
    if entry.ts_secs >= window_starts.day {
        tally.day.add(usd, entry);
    }
    if entry.ts_secs >= headline_cutoff {
        tally.headline.add(usd, entry);
    }
}

/// Count one session (thread) toward each store window its youngest
/// entry still falls within, plus the configured headline window.
fn bump_sessions(
    tally: &mut SpendTally,
    youngest_ts: u64,
    now_secs: u64,
    headline_cutoff: u64,
    window_starts: WindowStarts,
) {
    if !within_widest_window(youngest_ts, now_secs) {
        return;
    }
    if youngest_ts >= window_starts.year {
        tally.year.sessions += 1;
    }
    if youngest_ts >= window_starts.month {
        tally.month.sessions += 1;
    }
    if youngest_ts >= window_starts.week {
        tally.week.sessions += 1;
    }
    if youngest_ts >= window_starts.day {
        tally.day.sessions += 1;
    }
    if youngest_ts >= headline_cutoff {
        tally.headline.sessions += 1;
    }
}

pub(crate) fn within_widest_window(ts_secs: u64, now_secs: u64) -> bool {
    now_secs.saturating_sub(ts_secs) < WIDEST_SPEND_WINDOW_SECS
}

/// A file last modified before the widest spend window (plus a clock-skew
/// margin) holds no in-window entries, so cold-parsing or retaining it is pure
/// waste.
pub(crate) fn cold_parse_out_of_window(mtime_secs: u64, now_secs: u64) -> bool {
    mtime_secs.saturating_add(WIDEST_SPEND_WINDOW_SECS + SKIP_PARSE_MARGIN_SECS) < now_secs
}

pub(crate) fn within_raw_retain_window(ts_secs: u64, now_secs: u64) -> bool {
    now_secs.saturating_sub(ts_secs) < RAW_RETAIN_SECS
}

/// The session a priced entry belongs to: its trimmed, non-empty thread id,
/// else the per-file key, which prefers the adapter's path-derived native id
/// over its declared [`ThreadKey`] grouping.
pub(super) fn session_key<'a>(
    kind: &'static str,
    file_key: SessionKey<'a>,
    entry: &'a CachedEntry,
) -> SessionKey<'a> {
    if let Some(thread_id) = entry.thread_id.as_deref().map(str::trim)
        && !thread_id.is_empty()
    {
        return SessionKey::Native { kind, thread_id };
    }

    file_key
}

pub(super) fn file_session_key<'a>(adapter: &AgentDefinition, path: &'a Path) -> SessionKey<'a> {
    match adapter.spending_session_id(path) {
        Some(thread_id) => SessionKey::Native {
            kind: adapter.spec().kind,
            thread_id,
        },
        None => SessionKey::File(file_grouping_session_path(adapter, path)),
    }
}

pub(crate) fn live_session_keys(
    adapter: &AgentDefinition,
    session_id: &str,
    transcript_path: &Path,
) -> Vec<String> {
    let mut keys = Vec::new();
    let session_id = session_id.trim();
    if !session_id.is_empty() {
        keys.push(
            SessionKey::Native {
                kind: adapter.spec().kind,
                thread_id: session_id,
            }
            .materialize(),
        );
    }
    keys.push(file_session_key(adapter, transcript_path).materialize());
    keys.sort();
    keys.dedup();
    keys
}

fn file_grouping_session_path<'a>(adapter: &AgentDefinition, path: &'a Path) -> &'a Path {
    match adapter.spec().thread_key {
        ThreadKey::SessionDir => path.parent().unwrap_or(path),
        ThreadKey::PerFile => path,
    }
}

pub(super) fn subagent_child_id(path: &Path) -> Option<String> {
    let parent = path.parent()?;
    (parent.file_name().and_then(|name| name.to_str()) == Some("subagents")).then_some(())?;
    let stem = path.file_stem()?.to_str()?;
    Some(stem.strip_prefix("agent-").unwrap_or(stem).to_owned())
}

pub(crate) fn spending_files_signature(files: &[SpendingFile]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for SpendingFile {
        adapter,
        path: file,
        login,
    } in files
    {
        login.hash(&mut hasher);
        adapter.spec().kind.hash(&mut hasher);
        file.hash(&mut hasher);
    }
    hasher.finish()
}
