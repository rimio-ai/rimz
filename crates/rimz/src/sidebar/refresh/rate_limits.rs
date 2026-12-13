use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};

use crate::RuntimePaths;
#[cfg(test)]
use crate::agents::ProviderAccountScope;
use crate::agents::account::{
    AccountUsageKey, PendingRefill, RateLimitCacheEntry, RateLimitsCache, read_accounts_cache,
    read_rate_limits_cache,
};
use crate::agents::context::RateLimitWindowKey;
use crate::agents::{AccountUsageIdentity, AgentRateLimits, RateLimitWindow, RoomLoginSet};
use crate::ids::LoginKey;
use crate::store::snapshot::{SidebarProviderPanel, SidebarSnapshot};
use crate::utils::time::unix_now_ms;

#[cfg(test)]
mod tests;

/// How long a best-effort free-reset candidate must persist before the bar
/// follows it down. Shorter, a single garbled sample could dip the bar; longer
/// is needless lag on a real refill. Tuned against captured reset traces
/// (see [`trace_rate_limits`]).
const REFILL_CONFIRM_SECS: i64 = 120;
/// Coarse backstop: a live candidate whose content was observed longer ago
/// than this is ignored, including unchanged best-effort statusline replays.
/// Content-staleness is already caught upstream — the snapshot view drops a
/// reading whose shortest applicable window has reset — so this only guards a
/// wildly old reading slipping through.
const LIVE_HORIZON_SECS: i64 = 6 * 3600;
/// A later reset instant must beat the prior by more than this to count as a new
/// window epoch; sub-second parse jitter between sessions never does.
const RESET_ADVANCE_SECS: i64 = 60;
/// The used-percentage at or below which a best-effort drop reads as a free
/// reset. A refill restores the budget toward full (~0% used), so only a low
/// reading carries the reset signature and earns the confirm-before-drop path.
/// A mid-range best-effort drop above this floor (say 80% → 70%) is jitter or a
/// misread, never a reset — the bar holds its most-drained prior unless an
/// authoritative source says otherwise.
const REFILL_FLOOR_PCT: u8 = 25;

/// Publish the rate-limit window cache for every tab to read, atomically so a
/// reader never observes a half-written file. A write failure logs, is
/// returned, and leaves the prior cache in place.
fn write_rate_limits_cache(
    path: &Path,
    cache: &RateLimitsCache,
) -> Result<(), crate::disk::atomic::AtomicErr> {
    let written = crate::disk::atomic::write_temp_then_rename_cache(path, cache);
    if written.is_ok() {
        #[cfg(any(test, feature = "testkit"))]
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::RateLimitPublish);
    }
    if let Err(err) = &written {
        tracing::warn!(
            path = %path.display(),
            tags.operation = "cache.rate_limits_write",
            error = err as &dyn std::error::Error,
            "sidebar rate-limits cache write failed",
        );
    }
    written
}

struct WindowIndex {
    prior: BTreeMap<RateLimitWindowKey, RateLimitWindow>,
    pending: BTreeMap<RateLimitWindowKey, PendingRefill>,
    live: BTreeMap<RateLimitWindowKey, RateLimitWindow>,
}

impl WindowIndex {
    fn new(prior: Option<&RateLimitCacheEntry>, live: Vec<RateLimitWindow>) -> Self {
        let windows = prior.map_or(&[][..], |entry| entry.limits.windows.as_slice());
        let refills = prior.map_or(&[][..], |entry| entry.pending.as_slice());
        Self {
            prior: BTreeMap::from_iter(windows.iter().map(|window| (window.key(), window.clone()))),
            pending: BTreeMap::from_iter(
                refills.iter().map(|refill| (refill.key(), refill.clone())),
            ),
            live: BTreeMap::from_iter(live.into_iter().map(|window| (window.key(), window))),
        }
    }

    fn projection_keys(&self) -> BTreeSet<RateLimitWindowKey> {
        self.live.keys().chain(self.prior.keys()).cloned().collect()
    }

    fn fuse(
        &self,
        keys: impl IntoIterator<Item = RateLimitWindowKey>,
        now: Timestamp,
        allow_confirm: bool,
    ) -> (
        BTreeMap<RateLimitWindowKey, RateLimitWindow>,
        Vec<PendingRefill>,
    ) {
        let mut truth = BTreeMap::new();
        let mut pending = Vec::new();
        for key in keys {
            let (window, refill) = fuse_window(
                self.prior.get(&key),
                self.live.get(&key),
                self.pending.get(&key),
                now,
                allow_confirm,
            );
            if let Some(window) = window {
                truth.insert(key, window);
            }
            pending.extend(refill);
        }
        (truth, pending)
    }
}

/// Each login's identity floor: the instant of its record's last account
/// switch or logout. A window observed before it describes the previous
/// account, so it is neither prior truth nor a live reading.
pub(super) fn identity_floors(runtime: &RuntimePaths) -> BTreeMap<LoginKey, Timestamp> {
    read_accounts_cache(&runtime.shared_accounts_path())
        .logins
        .into_iter()
        .filter_map(|(login, record)| {
            let floor = i64::try_from(record.stamps.floor_at_ms?).ok()?;
            Some((login, Timestamp::from_millisecond(floor).ok()?))
        })
        .collect()
}

/// Whether a window may stand for the account behind `floor`. An unstamped
/// window cannot be placed before it and stays.
fn observed_since(window: &RateLimitWindow, floor: Option<Timestamp>) -> bool {
    floor.is_none_or(|floor| window.observed_at.is_none_or(|observed| observed >= floor))
}

fn retain_since(limits: &mut AgentRateLimits, floor: Option<Timestamp>) {
    limits
        .windows
        .retain(|window| observed_since(window, floor));
}

/// A cached entry without the windows and refills from before `floor`.
fn entry_since(entry: &RateLimitCacheEntry, floor: Option<Timestamp>) -> RateLimitCacheEntry {
    let mut entry = entry.clone();
    let Some(floor) = floor else {
        return entry;
    };
    retain_since(&mut entry.limits, Some(floor));
    if let Some(bound) = &mut entry.bound_limits {
        retain_since(bound, Some(floor));
    }
    entry.pending.retain(|refill| refill.first_seen_at >= floor);
    entry
}

fn authoritative_windows(prior: Option<&RateLimitCacheEntry>) -> &[RateLimitWindow] {
    prior.map_or(&[], |entry| {
        entry
            .bound_limits
            .as_ref()
            .unwrap_or(&entry.limits)
            .windows
            .as_slice()
    })
}

fn reset_spotted(
    prior: Option<&RateLimitCacheEntry>,
    incoming: &AgentRateLimits,
    now: Timestamp,
) -> bool {
    let tolerance = SignedDuration::from_secs(RESET_ADVANCE_SECS);
    authoritative_windows(prior).iter().any(|previous| {
        let (Some(duration), Some(reset), Some(observed)) = (
            previous.duration_mins,
            previous.resets_at,
            previous.observed_at,
        ) else {
            return false;
        };
        if !previous.source.is_authoritative()
            || previous.scope.is_some()
            || previous.lifted
            || previous.not_started(observed)
            || reset.duration_since(now) <= tolerance
        {
            return false;
        }
        let Some(window) = incoming
            .windows
            .iter()
            .find(|window| window.scope.is_none() && window.duration_mins == Some(duration))
        else {
            return true;
        };
        let usage_dropped = matches!(
            (previous.used_percentage, window.used_percentage),
            (Some(previous), Some(current)) if current < previous
        );
        usage_dropped
            || window.resets_at.is_none_or(|current| {
                let difference = current.duration_since(reset);
                difference > tolerance || difference < -tolerance
            })
    })
}

/// Seed one credential's windows into the cache out-of-band, so a
/// logged-in-but-idle provider's budget bars paint from the first frame instead
/// of staying blank until a live session reports. Read-modify-write over the
/// existing cache; other logins are preserved untouched.
///
/// Detached authoritative writers wait for the producer's short critical
/// section so an accepted OAuth observation is published before its ten-minute
/// attempt throttle advances. Used by the detached `rimz agents refresh-usage`
/// helper, never on the per-tick path. Returns the accepted incoming reading
/// (stamped, identity floor applied, without synthesized `lifted` markers) once
/// the merge is saved; a lock failure, a failed write, or a read whose every
/// window predates the login's identity floor returns `None`.
pub(super) fn merge_account_rate_limits(
    runtime: &RuntimePaths,
    key: &LoginKey,
    identity: AccountUsageIdentity,
    windows: AgentRateLimits,
) -> Option<AgentRateLimits> {
    let path = RateLimitsCache::shared_path(runtime);
    let _guard = acquire_rate_limits_cache_lock(
        &RateLimitsCache::shared_lock(runtime),
        "cache.rate_limits_merge_lock",
    )?;
    let mut cache = read_rate_limits_cache(&path);
    cache.refreshed_at_ms = unix_now_ms();
    // Keep each probe's request stamp. The merge clock supplies missing stamps
    // and the current time for reset detection and window fusion.
    let now = Timestamp::now();
    #[cfg(test)]
    let now = crate::utils::time::pinned_clock().unwrap_or(now);
    let mut windows = windows.stamped_at(now);
    let floor = identity_floors(runtime).get(key).copied();
    let read = !windows.windows.is_empty();
    retain_since(&mut windows, floor);
    if read && windows.windows.is_empty() {
        return None;
    }
    let accepted = windows.clone();
    let key = AccountUsageKey::new(key.clone(), identity.scope.clone());
    let prior_entry = cache
        .entries
        .get(&key)
        .map(|entry| entry_since(entry, floor));
    let prior_entry = prior_entry.as_ref();
    let reset_spotted_at_ms = if reset_spotted(prior_entry, &windows, now) {
        Some(cache.refreshed_at_ms)
    } else {
        prior_entry.and_then(|entry| entry.reset_spotted_at_ms)
    };
    let prior_entry = prior_entry
        .filter(|entry| entry.scope == identity.scope && entry.account_key == identity.account_key);
    // Carry the open unknown episode rather than closing it here. This write
    // proves an authoritative attempt landed, not that it carried usable windows;
    // the producer clears the marker once a real value paints, so a provider that
    // answers with nothing forces one fetch instead of one per frame.
    let unknown_since_ms = prior_entry.and_then(|entry| entry.unknown_since_ms);
    complete_omitted_duration_windows(authoritative_windows(prior_entry), &mut windows);
    let bound_limits = identity.account_key.is_some().then(|| windows.clone());
    let index = WindowIndex::new(prior_entry, windows.windows);
    // Authoritative reads are complete snapshots: live-only keys prune omitted windows.
    let (truth, pending) = index.fuse(index.live.keys().cloned(), now, true);
    cache.entries.insert(
        key,
        RateLimitCacheEntry {
            reset_spotted_at_ms,
            scope: identity.scope,
            account_key: identity.account_key,
            limits: AgentRateLimits {
                windows: truth.into_values().collect(),
            },
            bound_limits,
            pending,
            unknown_since_ms,
        },
    );
    write_rate_limits_cache(&path, &cache)
        .is_ok()
        .then_some(accepted)
}

/// Drop one credential's windows after the local OAuth account key
/// changes. The detached writer waits for normal producer contention; a real
/// lock acquisition failure or absent entry is a no-op.
pub(super) fn drop_account_rate_limits(runtime: &RuntimePaths, key: &AccountUsageKey) {
    let path = RateLimitsCache::shared_path(runtime);
    let Some(_guard) = acquire_rate_limits_cache_lock(
        &RateLimitsCache::shared_lock(runtime),
        "cache.rate_limits_drop_lock",
    ) else {
        return;
    };
    let mut cache = read_rate_limits_cache(&path);
    if cache.entries.remove(key).is_none() {
        return;
    }
    cache.refreshed_at_ms = unix_now_ms();
    // Best-effort: the writer logs a failure, and nothing reads this outcome.
    let _ = write_rate_limits_cache(&path, &cache);
}

/// Whether the cached account reading has aged past its longest freshness
/// ceiling. A dated duration or named quota supplies its own deadline. If every
/// window is undated, the newest observation may live for at most the shortest
/// reported duration. Past that point RimZ no longer knows the account's budget
/// shape, so display switches to unknown bars until a provider reading refreshes
/// it while the cache remains ground truth for persistence.
fn longest_cached_window_expired(
    prev: &BTreeMap<RateLimitWindowKey, RateLimitWindow>,
    now: Timestamp,
) -> bool {
    let duration_reset = prev
        .values()
        .filter_map(|window| Some((window.duration_mins?, window.resets_at?)))
        .max_by_key(|(mins, _)| *mins)
        .map(|(_, resets_at)| resets_at);
    duration_reset
        .or_else(|| {
            prev.values()
                .filter(|window| window.scope.is_some())
                .filter_map(|window| window.resets_at)
                .max()
        })
        .or_else(|| {
            let observed_at = prev
                .values()
                .filter_map(|window| window.observed_at)
                .max()?;
            let duration_mins = prev
                .values()
                .filter_map(|window| window.duration_mins)
                .min()?;
            observed_at
                .checked_add(SignedDuration::from_mins(i64::from(duration_mins)))
                .ok()
        })
        .is_some_and(|resets_at| resets_at <= now)
}

/// Preserve the cached window's identity while clearing the value, so the
/// renderer can draw an honest unknown bar (`5h`, `7d`, …) without claiming a
/// refreshed or exhausted budget.
fn unknown_idle_window(cached: RateLimitWindow) -> RateLimitWindow {
    RateLimitWindow {
        used_percentage: None,
        amount: None,
        resets_at: None,
        ..cached
    }
}

/// Project persisted account windows onto consumer panels without changing the
/// shared cache, tracing fusion, confirming a refill, or forcing OAuth reads.
pub(in crate::sidebar) fn apply_cached_rate_limits(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
) {
    apply_cached_rate_limits_panels(&mut snapshot.providers, snapshot.now, runtime, logins);
}

fn apply_cached_rate_limits_panels(
    providers: &mut [SidebarProviderPanel],
    now: Timestamp,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
) {
    if providers.is_empty() {
        return;
    }
    let cached = read_rate_limits_cache(&RateLimitsCache::shared_path(runtime));
    let floors = identity_floors(runtime);
    let _ = project_rate_limits_panels(providers, now, &cached, &floors, logins, false, None);
}

#[cfg(test)]
pub(super) fn refresh_rate_limits(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
) {
    refresh_rate_limits_panels(&mut snapshot.providers, snapshot.now, runtime, logins);
}

/// Fuse live account windows into the shared cache and project producer panels.
/// An in-use login without a panel drops out; other logins and scopes survive.
pub(super) fn refresh_rate_limits_panels(
    providers: &mut [SidebarProviderPanel],
    now: Timestamp,
    runtime: &RuntimePaths,
    logins: &RoomLoginSet,
) {
    let path = RateLimitsCache::shared_path(runtime);
    let reset_kinds = {
        let Some(_guard) =
            crate::disk::lock::WorkspaceLock::try_acquire(&RateLimitsCache::shared_lock(runtime))
                .ok()
                .flatten()
        else {
            apply_cached_rate_limits_panels(providers, now, runtime, logins);
            return;
        };
        let cached = read_rate_limits_cache(&path);
        let floors = identity_floors(runtime);
        let trace = rate_limits_trace_path(runtime);
        let (next, reset_kinds) = project_rate_limits_panels(
            providers,
            now,
            &cached,
            &floors,
            logins,
            true,
            trace.as_deref(),
        );
        if let Some(next) = next {
            // Best-effort: the writer logs a failure, and the next pass fuses again.
            let _ = write_rate_limits_cache(&path, &next);
        }
        reset_kinds
    };
    for kind in reset_kinds {
        super::credits::invalidate_oauth_read(runtime, &kind);
    }
}

fn acquire_rate_limits_cache_lock(
    path: &Path,
    operation: &'static str,
) -> Option<crate::disk::lock::WorkspaceLock> {
    match crate::disk::lock::WorkspaceLock::acquire(path) {
        Ok(guard) => Some(guard),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                tags.operation = operation,
                error = &err as &dyn std::error::Error,
                "sidebar rate-limits cache lock failed",
            );
            None
        }
    }
}

/// Complete duration windows omitted by a stamped authoritative temporal
/// reading. Expected durations come only from same-scope persisted
/// authoritative truth; named quotas and best-effort readings cannot claim
/// that an absent limit is lifted.
fn complete_omitted_duration_windows(prior: &[RateLimitWindow], current: &mut AgentRateLimits) {
    let Some(observed_at) = current
        .windows
        .iter()
        .filter(|window| {
            window.scope.is_none()
                && window.duration_mins.is_some()
                && window.source.is_authoritative()
        })
        .filter_map(|window| window.observed_at)
        .max()
    else {
        return;
    };
    let reported: BTreeSet<u32> = current
        .windows
        .iter()
        .filter(|window| window.scope.is_none())
        .filter_map(|window| window.duration_mins)
        .collect();
    let expected: BTreeSet<u32> = prior
        .iter()
        .filter(|window| window.scope.is_none() && window.source.is_authoritative())
        .filter_map(|window| window.duration_mins)
        .collect();
    current.windows.extend(
        expected
            .into_iter()
            .filter(|duration| !reported.contains(duration))
            .map(|duration_mins| RateLimitWindow {
                duration_mins: Some(duration_mins),
                observed_at: Some(observed_at),
                source: crate::agents::context::WindowSource::Authoritative,
                lifted: true,
                ..Default::default()
            }),
    );
}

#[cfg(test)]
fn project_rate_limits(
    snapshot: &mut SidebarSnapshot,
    cached: &RateLimitsCache,
    floors: &BTreeMap<LoginKey, Timestamp>,
    logins: &RoomLoginSet,
    producer: bool,
    trace: Option<&Path>,
) -> (Option<RateLimitsCache>, Vec<AccountUsageKey>) {
    project_rate_limits_panels(
        &mut snapshot.providers,
        snapshot.now,
        cached,
        floors,
        logins,
        producer,
        trace,
    )
}

fn project_rate_limits_panels(
    providers: &mut [SidebarProviderPanel],
    now: Timestamp,
    cached: &RateLimitsCache,
    floors: &BTreeMap<LoginKey, Timestamp>,
    logins: &RoomLoginSet,
    producer: bool,
    trace: Option<&Path>,
) -> (Option<RateLimitsCache>, Vec<AccountUsageKey>) {
    let mut entries = producer.then(|| {
        let mut entries = cached.entries.clone();
        let in_use = logins.keys_in_use();
        entries.retain(|key, _| {
            !in_use.contains(&key.login)
                || providers.iter().any(|panel| panel.login_key() == key.login)
        });
        entries
    });
    let mut refresh_logins = BTreeSet::new();

    for panel in providers.iter_mut() {
        let metered_keys: BTreeSet<_> = std::iter::once(&*panel)
            .chain(&panel.alternates)
            .filter(|panel| panel.metered)
            .map(|panel| AccountUsageKey::new(panel.login_key(), panel.account_scope.clone()))
            .collect();
        panel.for_each_credential_mut(|panel| {
            let login_key = logins
                .in_use(&panel.kind)
                .into_iter()
                .map(|login| login.key())
                .find(|key| *key == panel.login_key());
            let usage_key =
                login_key.map(|key| AccountUsageKey::new(key, panel.account_scope.clone()));
            if !panel.metered {
                panel.windows.clear();
                if let Some(entries) = &mut entries
                    && let Some(key) = &usage_key
                    && !metered_keys.contains(key)
                {
                    entries.remove(key);
                }
                return;
            }
            // Complete authoritative omissions against matching persisted truth
            // before indexing the live reading, then fuse each stable duration or
            // named-quota identity independently.
            let floor = floors.get(&panel.login_key()).copied();
            let cached_entry = usage_key.as_ref().and_then(|key| cached.entries.get(key));
            let floored_entry = cached_entry.map(|entry| entry_since(entry, floor));
            let prior_entry = floored_entry
                .as_ref()
                .filter(|entry| entry.scope == panel.account_scope);
            let foreign_account = matches!(
                (
                    prior_entry.and_then(|entry| entry.account_key.as_deref()),
                    panel.account_key.as_deref(),
                ),
                (Some(bound), Some(live)) if bound != live
            );
            let mut live_limits = AgentRateLimits {
                windows: std::mem::take(&mut panel.windows),
            };
            if foreign_account {
                live_limits.windows.clear();
            }
            retain_since(&mut live_limits, floor);
            complete_omitted_duration_windows(authoritative_windows(prior_entry), &mut live_limits);
            let index = WindowIndex::new(prior_entry, live_limits.windows);

            // Fuse each duration to its ground truth and carry or advance its
            // debounce marker. A live reading drives the fusion; absent one, the
            // prior truth is carried unchanged for the idle projection below.
            let (truth, pending) = index.fuse(index.projection_keys(), now, producer);
            if let Some(path) = trace {
                for (key, window) in &truth {
                    trace_rate_limits(path, &panel.kind, index.live.get(key), window, now);
                }
            }
            let cache_unknown = index.live.is_empty() && longest_cached_window_expired(&truth, now);

            // Display: roll every fused window's reset-to-max projection forward to
            // `now` — a no-op while its reset is future, a refill once it has passed,
            // so a live reading carrying an expired longer window never freezes at
            // `0h00m`. Once the account freshness ceiling has aged out with no live
            // reading, the cache shows unknown bars. Sorted for stable paint order.
            let mut display: Vec<RateLimitWindow> = truth
                .values()
                .cloned()
                .map(|window| {
                    let expired_scoped_window = window.scope.is_some()
                        && window.resets_at.is_some_and(|reset| reset <= now);
                    if cache_unknown || expired_scoped_window {
                        unknown_idle_window(window)
                    } else {
                        window.projected_at(now)
                    }
                })
                .collect();
            crate::store::snapshot::sort_windows(&mut display);
            panel.windows = display;

            let (Some(entries), Some(usage_key)) = (&mut entries, usage_key) else {
                return;
            };
            // Verify a newly suspected refill without forcing another read
            // on every frame while the same window remains parked.
            if pending
                .iter()
                .any(|refill| !index.pending.contains_key(&refill.key()))
            {
                refresh_logins.insert(usage_key.clone());
            }
            if !cache_unknown
                && truth.iter().any(|(key, window)| {
                    index
                        .prior
                        .get(key)
                        .is_some_and(|prev| reset_advanced(prev.resets_at, window.resets_at))
                })
            {
                refresh_logins.insert(usage_key.clone());
            }

            // A dashboard with no usable value is a refresh trigger, not only a paint
            // state: RimZ no longer knows this account's budget, so it clears the
            // read's freshness and lets the authoritative probe run as soon as the
            // per-account floor allows instead of waiting out a longer settled or
            // backoff cadence. It covers every route to a blank panel — an aged-out
            // cache, expired named quotas, and a cold start whose cache was never
            // written. The marker carries the open episode so the trigger fires on
            // the transition alone; the durable claim keeps the fetch itself
            // single-flight, and completion restamps the read on success and failure
            // alike, so a provider that stays unreachable falls back to the ordinary
            // cadence and rejection backoff.
            let display_unknown = panel
                .windows
                .iter()
                .all(|window| window.used_percentage.is_none());
            let unknown_since_ms = match prior_entry.and_then(|entry| entry.unknown_since_ms) {
                _ if !display_unknown => None,
                Some(since) => Some(since),
                None => {
                    refresh_logins.insert(usage_key.clone());
                    Some(unix_now_ms())
                }
            };

            // Persist fused truth, including authoritative lifted rows, any in-flight
            // refill, and the open unknown episode's marker. Display-only reset
            // projections and unknown windows are recomputed each frame.
            let entry = RateLimitCacheEntry {
                reset_spotted_at_ms: cached_entry.and_then(|entry| entry.reset_spotted_at_ms),
                scope: panel.account_scope.clone(),
                account_key: prior_entry.and_then(|prior| prior.account_key.clone()),
                limits: AgentRateLimits {
                    windows: truth.into_values().collect(),
                },
                // Only the authoritative writer binds credential identity.
                // Preserve its copy while publishing admitted fused truth for
                // every reader.
                bound_limits: prior_entry.and_then(|prior| {
                    prior
                        .bound_limits
                        .clone()
                        .or_else(|| prior.account_key.as_ref().map(|_| prior.limits.clone()))
                }),
                pending,
                unknown_since_ms,
            };
            entries.insert(usage_key, entry);
        });
    }

    let next = entries
        .filter(|entries| *entries != cached.entries)
        .map(|entries| RateLimitsCache {
            version: cached.version,
            refreshed_at_ms: unix_now_ms(),
            entries,
        });
    (next, refresh_logins.into_iter().collect())
}

/// Fuse one stable window identity's prior truth with this frame's live reading
/// into the new ground truth, carrying or advancing a best-effort refill marker.
///
/// A current authoritative reading supersedes the prior in either direction.
/// A best-effort reading may overlay authoritative truth only when observed
/// strictly later; unchanged statusline replays keep their first content stamp,
/// and unstamped readings cannot prove freshness at this boundary.
/// Among admitted best-effort readings:
/// - a climb or steady value is adopted immediately;
/// - a later reset instant (a new window epoch) lowers the bar immediately;
/// - a drop toward full (at or below [`REFILL_FLOOR_PCT`], the free-reset signature) must stand for
///   [`REFILL_CONFIRM_SECS`];
/// - a mid-range drop is jitter and holds the most-drained prior.
///
/// `allow_confirm` is the producer flag — a consumer never confirms a
/// best-effort refill on its own, but mirrors the producer's persisted truth.
fn fuse_window(
    prior: Option<&RateLimitWindow>,
    live: Option<&RateLimitWindow>,
    pending: Option<&PendingRefill>,
    now: Timestamp,
    allow_confirm: bool,
) -> (Option<RateLimitWindow>, Option<PendingRefill>) {
    let Some(live) = live else {
        // No live reading this frame: carry the prior truth and its marker.
        return (prior.cloned(), pending.cloned());
    };
    let Some(prior) = prior else {
        // First reading for this identity: adopt it, nothing pending. With no
        // prior to carry, the observation horizon cannot improve the result.
        return (Some(live.clone()), None);
    };
    // Coarse backstop: ignore a wildly old live reading (content-staleness is
    // already filtered upstream by the snapshot view's reading-level check).
    if let Some(observed_at) = live.observed_at
        && now.duration_since(observed_at).as_secs() > LIVE_HORIZON_SECS
    {
        return (Some(prior.clone()), pending.cloned());
    }
    // Trust precedes direction: a pull anchors the window, and only a newer
    // best-effort reading can overlay it. Authoritative truth wins stamp ties.
    // Climb-first fusion was stable against parallel sessions reporting the
    // same budget at different instants. The anchor now holds even an
    // out-of-order authoritative climb until the next current read.
    if live.source.is_authoritative() {
        return if observed_no_earlier(live, prior) {
            (Some(live.clone()), None)
        } else {
            (Some(prior.clone()), pending.cloned())
        };
    }
    if prior.source.is_authoritative() && !observed_strictly_after(live, prior) {
        return (Some(prior.clone()), pending.cloned());
    }

    let prior_used = prior.used_percentage.unwrap_or(0);
    let live_used = live.used_percentage.unwrap_or(0);

    // Climb or steady: adopt at once and drop any parked refill.
    if live_used >= prior_used {
        return (Some(live.clone()), None);
    }

    // A best-effort reading whose reset instant advanced is a free reset with
    // a moved timer — a new window epoch, trusted at once.
    if reset_advanced(prior.resets_at, live.resets_at) {
        return (Some(live.clone()), None);
    }

    // A mid-range best-effort drop is jitter, not a refill candidate.
    if live_used > REFILL_FLOOR_PCT {
        return (Some(prior.clone()), pending.cloned());
    }

    // Uncorroborated refill candidate.
    if !allow_confirm {
        // A consumer holds the producer's persisted (higher) truth.
        return (Some(prior.clone()), pending.cloned());
    }
    // Producer debounce: hold the prior until the drop has persisted, then adopt
    // the current low reading. A drop that vanishes (a climb back to/above prior)
    // takes the branch above and clears the marker, so one stray sample can't
    // dip the bar.
    let first_seen_at = pending.map_or(now, |parked| parked.first_seen_at);
    if now.duration_since(first_seen_at).as_secs() >= REFILL_CONFIRM_SECS {
        (Some(live.clone()), None)
    } else {
        (
            Some(prior.clone()),
            Some(PendingRefill {
                scope_id: live.scope.as_ref().map(|scope| scope.id.clone()),
                duration_mins: live.duration_mins,
                used_percentage: live_used,
                first_seen_at,
            }),
        )
    }
}

/// Whether `live`'s reset is a new window epoch beyond `prior` — strictly later
/// by more than the jitter guard. A missing reset on either side is not an
/// advance.
fn reset_advanced(prior: Option<Timestamp>, live: Option<Timestamp>) -> bool {
    match (prior, live) {
        (Some(prior), Some(live)) => live.duration_since(prior).as_secs() > RESET_ADVANCE_SECS,
        _ => false,
    }
}

/// Whether `live` was observed no earlier than `prior`. An unstamped prior
/// yields to any stamped reading; an unstamped live reading cannot prove it is
/// current.
fn observed_no_earlier(live: &RateLimitWindow, prior: &RateLimitWindow) -> bool {
    match (live.observed_at, prior.observed_at) {
        (Some(live_at), Some(prior_at)) => live_at >= prior_at,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Strict counterpart to [`observed_no_earlier`], with the same unstamped rules.
fn observed_strictly_after(live: &RateLimitWindow, prior: &RateLimitWindow) -> bool {
    match (live.observed_at, prior.observed_at) {
        (Some(live_at), Some(prior_at)) => live_at > prior_at,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// The trace file when `RIMZ_RATE_LIMIT_TRACE` is set — its value as a path, or
/// a default beside the cache for a bare/`1`/`true` toggle. `None` disables the
/// trace (the default), keeping it off the per-tick path.
fn rate_limits_trace_path(runtime: &RuntimePaths) -> Option<PathBuf> {
    #[cfg(test)]
    if crate::utils::time::pinned_clock().is_some() {
        return None;
    }
    let raw = crate::utils::env::var_os("RIMZ_RATE_LIMIT_TRACE")?;
    let raw = raw.to_string_lossy();
    let raw = raw.trim();
    if raw.is_empty() || raw == "1" || raw == "true" {
        Some(runtime.shared_root.join("rate_limits_trace.jsonl"))
    } else {
        Some(PathBuf::from(raw))
    }
}

/// Append one fused window to the rate-limit trace: the live candidate this
/// frame and the truth it produced. Replaying the trace across a real reset is
/// how [`REFILL_CONFIRM_SECS`] and [`LIVE_HORIZON_SECS`] are tuned. Best-effort
/// and producer-only — a trace is debug instrumentation, never a precondition,
/// so errors are swallowed.
fn trace_rate_limits(
    path: &Path,
    kind: &str,
    live: Option<&RateLimitWindow>,
    truth: &RateLimitWindow,
    now: Timestamp,
) {
    let stamp = |ts: Option<Timestamp>| ts.map(|ts| ts.to_string());
    let record = serde_json::json!({
        "ts": now.to_string(),
        "kind": kind,
        "scope_id": truth.scope.as_ref().map(|scope| scope.id.as_str()),
        "duration_mins": truth.duration_mins,
        "live": live.map(|window| serde_json::json!({
            "used_percentage": window.used_percentage,
            "resets_at": stamp(window.resets_at),
            "observed_at": stamp(window.observed_at),
            "source": if window.source.is_authoritative() { "authoritative" } else { "best_effort" },
        })),
        "truth_used_percentage": truth.used_percentage,
        "truth_resets_at": stamp(truth.resets_at),
    });
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{record}");
    }
}
