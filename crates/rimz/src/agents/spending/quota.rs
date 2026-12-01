//! Durable, account-shared quota snapshot and redeem ledger.
//!
//! Records live under `accounts/.history/quota/<YYYY-MM-DD>.jsonl`, keyed by
//! cross-home credential identity (`provider`, credential `home`, optional
//! sub-provider `scope`) with no home-local login name. Appends are single
//! data-synced JSONL lines without a lock; maintenance removes whole daily
//! segments older than 366 days under the shared maintenance lock.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};

use crate::agents::context::RateLimitWindowKey;
use crate::agents::{PlanCapacitySource, ProviderAccountScope, ProviderLogin, RateLimitWindow};
use crate::config::AccountCapacityOverrides;
use crate::disk::atomic::{self, AtomicErr};
use crate::disk::paths::SpendingHistoryPaths;
use crate::ids::AgentKind;
use crate::utils::path::normalize_path_lexical;

#[cfg(test)]
mod tests;

/// Schema version stamped on every quota ledger line.
const VERSION: u32 = 1;

/// Minimum elapsed time after the latest snapshot before an unchanged reading
/// writes an hourly anchor.
const ANCHOR_INTERVAL: SignedDuration = SignedDuration::from_hours(1);

/// Tolerance for started-window reset drift; jitter within this bound does not
/// trigger a new snapshot.
const RESET_TOLERANCE: SignedDuration = SignedDuration::from_secs(60);

/// Cross-home identity of one metered credential in the quota ledger.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QuotaIdentity {
    pub provider: AgentKind,
    pub home: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Resolve a login's credential home, matching `rimz accounts --json`'s `home`.
pub fn credential_home(
    login: &ProviderLogin,
    ambient: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    login
        .home()
        .map(Path::to_path_buf)
        .or_else(|| login.home_dir(ambient))
}

/// Map a login and usage scope to its cross-home ledger identity.
///
/// The credential home is canonicalized with a lexical fallback when the
/// directory is absent, then written relative to the canonical `accounts/`
/// root when under it, else absolute.
pub fn identity_for_login(
    login: &ProviderLogin,
    scope: &ProviderAccountScope,
    ambient: &BTreeMap<String, String>,
    paths: &SpendingHistoryPaths,
) -> Option<QuotaIdentity> {
    let raw_home = credential_home(login, ambient)?;
    let home = normalize_identity_home(&raw_home, paths);
    let scope = match scope {
        ProviderAccountScope::KindWide => None,
        ProviderAccountScope::SubProvider { provider, variant } => {
            Some(format!("{provider}/{variant}"))
        }
    };
    Some(QuotaIdentity {
        provider: login.kind().clone(),
        home,
        scope,
    })
}

fn normalize_identity_home(raw_home: &Path, paths: &SpendingHistoryPaths) -> PathBuf {
    let resolved = canonicalize_or_lexical(raw_home);
    let accounts_root = paths.history_root.parent().map(canonicalize_or_lexical);
    accounts_root
        .as_deref()
        .and_then(|root| resolved.strip_prefix(root).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or(resolved)
}

fn canonicalize_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let normalized = normalize_path_lexical(path);
    let mut suffix = Vec::new();
    let mut cursor = normalized.as_path();
    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canonical) = std::fs::canonicalize(parent) {
            let mut resolved = canonical;
            for part in suffix.into_iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        cursor = parent;
    }
    normalized
}

/// Effective weekly capacity stamped on a snapshot record (no expiry date).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaSnapshotCapacity {
    pub units: u32,
    pub unit: String,
    pub source: PlanCapacitySource,
}

/// One authoritative provider reading stored in the quota ledger.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub at: Timestamp,
    #[serde(flatten)]
    pub identity: QuotaIdentity,
    pub account_id: Option<String>,
    pub plan: Option<String>,
    pub plan_key: Option<String>,
    pub capacity: Option<QuotaSnapshotCapacity>,
    pub windows: Vec<RateLimitWindow>,
}

/// Whether a redemption attempt was manual or automatic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedeemTrigger {
    Manual,
    Auto,
}

/// One post-reset unscoped window entry on a redeem record, matching the
/// `AssistWindowReset` wire spelling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWindowReset {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Timestamp>,
}

/// One reset-credit redemption attempt stored in the quota ledger.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaRedeem {
    pub at: Timestamp,
    pub provider: AgentKind,
    pub home: PathBuf,
    pub request_id: String,
    pub trigger: RedeemTrigger,
    pub reason: String,
    pub credits: u32,
    pub outcome: Option<String>,
    pub windows_reset: bool,
    #[serde(default)]
    pub window_resets: Vec<QuotaWindowReset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soonest_expiry: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub natural_reset: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub before: Option<Vec<RateLimitWindow>>,
    pub after: Option<Vec<RateLimitWindow>>,
}

impl QuotaRedeem {
    /// Cross-home identity of the redeemed login (redeems are always kind-wide).
    fn identity(&self) -> QuotaIdentity {
        QuotaIdentity {
            provider: self.provider.clone(),
            home: self.home.clone(),
            scope: None,
        }
    }

    /// Whether this redemption attempt reset one or more windows.
    fn reset_windows(&self) -> bool {
        self.outcome.as_deref() == Some("reset") || (self.outcome.is_none() && self.windows_reset)
    }
}

/// One line in `accounts/.history/quota/<YYYY-MM-DD>.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaRecord {
    pub v: u32,
    #[serde(flatten)]
    pub body: QuotaRecordBody,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuotaRecordBody {
    Snapshot(QuotaSnapshot),
    Redeem(QuotaRedeem),
}

impl QuotaRecord {
    pub fn at(&self) -> Timestamp {
        match &self.body {
            QuotaRecordBody::Snapshot(snapshot) => snapshot.at,
            QuotaRecordBody::Redeem(redeem) => redeem.at,
        }
    }

    pub fn identity(&self) -> QuotaIdentity {
        match &self.body {
            QuotaRecordBody::Snapshot(snapshot) => snapshot.identity.clone(),
            QuotaRecordBody::Redeem(redeem) => redeem.identity(),
        }
    }
}

/// Kind of transition derived from consecutive quota ledger readings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaEventKind {
    Reset,
    Refill,
}

/// Attributed cause of a derived quota event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaEventCause {
    Redeem,
    Natural,
    External,
}

/// One reset or refill derived from quota ledger snapshots and redeems.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaEvent {
    pub kind: QuotaEventKind,
    pub at: Timestamp,
    pub after: Timestamp,
    pub identity: QuotaIdentity,
    pub duration_mins: u32,
    pub cause: QuotaEventCause,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub early: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percentage: Option<u8>,
}

/// Read all valid v1 quota ledger records whose `at` falls within `[since, until]`
/// inclusive, ordered oldest first.
pub fn read_records(
    paths: &SpendingHistoryPaths,
    since: Timestamp,
    until: Timestamp,
) -> Result<Vec<QuotaRecord>, AtomicErr> {
    if since > until {
        return Ok(Vec::new());
    }
    let start_date = since.to_zoned_datetime(TimeZone::UTC).date();
    let end_date = until.to_zoned_datetime(TimeZone::UTC).date();
    let mut records = Vec::new();
    for path in super::history::segments(&paths.quota_dir())? {
        let Some(date) = super::history::segment_date(&path) else {
            continue;
        };
        if date < start_date || date > end_date {
            continue;
        }
        for record in read_segment_checked(&path)? {
            let at = record.at();
            if at >= since && at <= until {
                records.push(record);
            }
        }
    }
    records.sort_by_key(QuotaRecord::at);
    Ok(records)
}

struct KnownReading {
    at: Timestamp,
    used: u8,
    resets_at: Option<Timestamp>,
    started: bool,
}

/// Derive quota reset and refill events from snapshots and redeems, ordered
/// oldest first.
pub fn derive_events(records: &[QuotaRecord]) -> Vec<QuotaEvent> {
    let mut snapshots_by_id: BTreeMap<QuotaIdentity, Vec<&QuotaSnapshot>> = BTreeMap::new();
    let mut redeems_by_id: BTreeMap<QuotaIdentity, Vec<&QuotaRedeem>> = BTreeMap::new();
    for record in records {
        match &record.body {
            QuotaRecordBody::Snapshot(snapshot) => {
                snapshots_by_id
                    .entry(snapshot.identity.clone())
                    .or_default()
                    .push(snapshot);
            }
            QuotaRecordBody::Redeem(redeem) if redeem.reset_windows() => {
                redeems_by_id
                    .entry(redeem.identity())
                    .or_default()
                    .push(redeem);
            }
            QuotaRecordBody::Redeem(_) => {}
        }
    }

    let mut identities: BTreeSet<QuotaIdentity> = snapshots_by_id.keys().cloned().collect();
    identities.extend(redeems_by_id.keys().cloned());

    let mut events = Vec::new();
    for identity in identities {
        let mut snapshots = snapshots_by_id.remove(&identity).unwrap_or_default();
        snapshots.sort_by_key(|snapshot| snapshot.at);
        let mut redeems = redeems_by_id.remove(&identity).unwrap_or_default();
        redeems.sort_by_key(|redeem| redeem.at);
        let mut bracketed = vec![false; redeems.len()];

        let durations: BTreeSet<u32> = snapshots
            .iter()
            .flat_map(|snapshot| snapshot.windows.iter())
            .filter(|window| window.scope.is_none())
            .filter_map(|window| window.duration_mins)
            .collect();

        for duration_mins in durations {
            let mut prev: Option<KnownReading> = None;
            let mut last_known_account_id: Option<&str> = None;
            for snapshot in &snapshots {
                if let Some(curr_id) = snapshot.account_id.as_deref() {
                    if last_known_account_id.is_some_and(|prev_id| prev_id != curr_id) {
                        prev = None;
                    }
                    last_known_account_id = Some(curr_id);
                }
                let Some(window) = snapshot.windows.iter().rfind(|window| {
                    window.scope.is_none() && window.duration_mins == Some(duration_mins)
                }) else {
                    continue;
                };
                if window.lifted {
                    continue;
                }
                let Some(used) = window.used_percentage else {
                    continue;
                };
                let curr = KnownReading {
                    at: snapshot.at,
                    used,
                    resets_at: window.resets_at,
                    started: window_is_started(window, snapshot.at),
                };
                if let Some(prior) = prev.as_ref()
                    && prior.started
                    && let Some(event) = derive_transition(
                        &identity,
                        duration_mins,
                        prior,
                        &curr,
                        &redeems,
                        &mut bracketed,
                    )
                {
                    events.push(event);
                }
                prev = Some(curr);
            }
        }

        for (redeem, was_bracketed) in redeems.into_iter().zip(bracketed) {
            if was_bracketed {
                continue;
            }
            for reset in &redeem.window_resets {
                let Some(duration_mins) = reset
                    .duration_mins
                    .and_then(|mins| u32::try_from(mins).ok())
                else {
                    continue;
                };
                events.push(QuotaEvent {
                    kind: QuotaEventKind::Reset,
                    at: redeem.at,
                    after: redeem.at,
                    identity: identity.clone(),
                    duration_mins,
                    cause: QuotaEventCause::Redeem,
                    request_id: Some(redeem.request_id.clone()),
                    early: false,
                    percentage: None,
                });
            }
        }
    }

    events.sort_by(|a, b| {
        a.at.cmp(&b.at)
            .then_with(|| a.after.cmp(&b.after))
            .then_with(|| a.identity.cmp(&b.identity))
            .then_with(|| a.duration_mins.cmp(&b.duration_mins))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    events
}

fn derive_transition(
    identity: &QuotaIdentity,
    duration_mins: u32,
    prior: &KnownReading,
    curr: &KnownReading,
    redeems: &[&QuotaRedeem],
    bracketed: &mut [bool],
) -> Option<QuotaEvent> {
    let reset_advanced = match (prior.resets_at, curr.resets_at) {
        (Some(prev_reset), Some(curr_reset)) => {
            curr_reset.duration_since(prev_reset) > RESET_TOLERANCE
        }
        _ => false,
    };
    let became_ready = !curr.started;
    let (kind, early, percentage) = if reset_advanced || became_ready {
        let early = prior.resets_at.is_some_and(|reset| reset > curr.at);
        (QuotaEventKind::Reset, early, None)
    } else {
        let reset_unmoved = match (prior.resets_at, curr.resets_at) {
            (Some(prev_reset), Some(curr_reset)) => {
                curr_reset.duration_since(prev_reset).abs() <= RESET_TOLERANCE
            }
            (None, None) => true,
            _ => false,
        };
        if reset_unmoved && prior.used >= curr.used.saturating_add(2) {
            (QuotaEventKind::Refill, false, Some(prior.used - curr.used))
        } else {
            return None;
        }
    };

    let matched_redeem = redeems
        .iter()
        .enumerate()
        .find(|(_, redeem)| prior.at <= redeem.at && redeem.at <= curr.at);
    let (cause, request_id) = match matched_redeem {
        Some((idx, redeem)) => {
            bracketed[idx] = true;
            (QuotaEventCause::Redeem, Some(redeem.request_id.clone()))
        }
        None if kind == QuotaEventKind::Reset && !early => (QuotaEventCause::Natural, None),
        None => (QuotaEventCause::External, None),
    };

    Some(QuotaEvent {
        kind,
        at: curr.at,
        after: prior.at,
        identity: identity.clone(),
        duration_mins,
        cause,
        request_id,
        early,
        percentage,
    })
}

/// Inputs for recording one authoritative window reading.
pub struct SnapshotInput<'a> {
    pub identity: QuotaIdentity,
    pub account_id: Option<String>,
    pub plan: Option<String>,
    pub windows: Vec<RateLimitWindow>,
    pub overrides: &'a AccountCapacityOverrides,
    pub time_zone: &'a TimeZone,
}

/// Append one authoritative snapshot when the identity has no prior snapshot
/// in today's or yesterday's UTC segment, the latest snapshot is at least an
/// hour older, or the windows differ in any tracked field. Returns `Ok(true)`
/// when a line was written.
#[must_use = "durability barrier; check the result"]
pub fn record_snapshot(
    paths: &SpendingHistoryPaths,
    input: SnapshotInput<'_>,
) -> Result<bool, AtomicErr> {
    let Some(at) = input
        .windows
        .iter()
        .filter_map(|window| window.observed_at)
        .max()
    else {
        return Ok(false);
    };
    if let Some(latest) = latest_snapshot(paths, &input.identity, at)? {
        if at < latest.at {
            return Ok(false);
        }
        let anchor_due = at.duration_since(latest.at) >= ANCHOR_INTERVAL;
        if !anchor_due && !windows_differ(&latest.windows, latest.at, &input.windows, at) {
            return Ok(false);
        }
    }
    let resolved = input.plan.as_deref().and_then(|tier| {
        crate::agents::resolve_plan_capacity(
            input.identity.provider.as_str(),
            tier,
            input.overrides,
            at,
            input.time_zone,
        )
    });
    let plan_key = resolved.map(|resolved| resolved.key.to_owned());
    let capacity = resolved.map(|resolved| QuotaSnapshotCapacity {
        units: resolved.units,
        unit: resolved.unit.to_owned(),
        source: resolved.source,
    });
    let record = QuotaRecord {
        v: VERSION,
        body: QuotaRecordBody::Snapshot(QuotaSnapshot {
            at,
            identity: input.identity,
            account_id: input.account_id,
            plan: input.plan,
            plan_key,
            capacity,
            windows: input.windows,
        }),
    };
    append_record(paths, &record)?;
    Ok(true)
}

/// Append one reset-credit redemption attempt to the UTC day segment of `redeem.at`.
#[must_use = "durability barrier; check the result"]
pub fn record_redeem(paths: &SpendingHistoryPaths, redeem: QuotaRedeem) -> Result<(), AtomicErr> {
    let record = QuotaRecord {
        v: VERSION,
        body: QuotaRecordBody::Redeem(redeem),
    };
    append_record(paths, &record)
}

/// Whether `window`'s clock has begun at `clock` (neither lifted, unknown, nor ready).
fn window_is_started(window: &RateLimitWindow, clock: Timestamp) -> bool {
    if window.lifted || window.used_percentage.is_none() {
        return false;
    }
    let reference = window.observed_at.unwrap_or(clock);
    !window.clock_not_begun(reference)
}

fn windows_differ(
    prev: &[RateLimitWindow],
    prev_at: Timestamp,
    curr: &[RateLimitWindow],
    curr_at: Timestamp,
) -> bool {
    let prev_map: BTreeMap<RateLimitWindowKey, &RateLimitWindow> =
        prev.iter().map(|window| (window.key(), window)).collect();
    let curr_map: BTreeMap<RateLimitWindowKey, &RateLimitWindow> =
        curr.iter().map(|window| (window.key(), window)).collect();
    if prev_map.len() != curr_map.len() {
        return true;
    }
    for (key, curr_window) in curr_map {
        let Some(prev_window) = prev_map.get(&key) else {
            return true;
        };
        if prev_window.used_percentage != curr_window.used_percentage
            || prev_window.lifted != curr_window.lifted
            || prev_window.amount != curr_window.amount
        {
            return true;
        }
        let prev_started = window_is_started(prev_window, prev_at);
        let curr_started = window_is_started(curr_window, curr_at);
        if prev_started != curr_started {
            return true;
        }
        if curr_started && reset_differs(prev_window.resets_at, curr_window.resets_at) {
            return true;
        }
    }
    false
}

fn reset_differs(prev: Option<Timestamp>, curr: Option<Timestamp>) -> bool {
    match (prev, curr) {
        (Some(prev), Some(curr)) => curr.duration_since(prev).abs() > RESET_TOLERANCE,
        (None, None) => false,
        _ => true,
    }
}

fn latest_snapshot(
    paths: &SpendingHistoryPaths,
    identity: &QuotaIdentity,
    at: Timestamp,
) -> Result<Option<QuotaSnapshot>, AtomicErr> {
    let day = at.to_zoned_datetime(TimeZone::UTC).date();
    let mut days = Vec::with_capacity(2);
    if let Ok(yesterday) = day.yesterday() {
        days.push(yesterday);
    }
    days.push(day);
    let mut latest: Option<QuotaSnapshot> = None;
    for date in days {
        let path = paths.quota(date);
        for record in read_segment_checked(&path)? {
            if let QuotaRecordBody::Snapshot(snapshot) = record.body
                && snapshot.identity == *identity
                && latest.as_ref().is_none_or(|prev| snapshot.at >= prev.at)
            {
                latest = Some(snapshot);
            }
        }
    }
    Ok(latest)
}

fn read_segment_checked(path: &Path) -> Result<Vec<QuotaRecord>, AtomicErr> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(AtomicErr::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    Ok(decode_lines(&bytes))
}

fn decode_lines(bytes: &[u8]) -> Vec<QuotaRecord> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_slice::<QuotaRecord>(line).ok())
        .filter(|record| record.v == VERSION)
        .collect()
}

fn append_record(paths: &SpendingHistoryPaths, record: &QuotaRecord) -> Result<(), AtomicErr> {
    let date = record.at().to_zoned_datetime(TimeZone::UTC).date();
    let path = paths.quota(date);
    let mut bytes = Vec::new();
    if unfinished_tail(&path) {
        bytes.push(b'\n');
    }
    serde_json::to_writer(&mut bytes, record)?;
    bytes.push(b'\n');
    super::history::append(paths, &path, &bytes)
}

fn unfinished_tail(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return false;
    };
    if len == 0 || file.seek(SeekFrom::End(-1)).is_err() {
        return false;
    }
    let mut last = [0u8; 1];
    file.read_exact(&mut last).is_ok() && last[0] != b'\n'
}

/// Remove whole daily quota segments older than 366 days under the shared
/// maintenance lock and a compatible format mark.
pub(super) fn maintain(hold: &super::history::Maintenance, now_secs: u64) -> Result<(), AtomicErr> {
    let directory = hold.paths.quota_dir();
    let Some(now) = i64::try_from(now_secs)
        .ok()
        .and_then(|second| Timestamp::from_second(second).ok())
    else {
        return Ok(());
    };
    let today = now.to_zoned_datetime(TimeZone::UTC).date();
    let cutoff = now_secs.saturating_sub(super::session_effort::RETAIN_SECS);
    let mut removed = false;
    for path in super::history::segments(&directory)? {
        let Some(date) = super::history::segment_date(&path) else {
            continue;
        };
        if date > today {
            continue;
        }
        let Ok(start) = date.at(0, 0, 0, 0).to_zoned_datetime(TimeZone::UTC) else {
            continue;
        };
        let Ok(end) = u64::try_from(start.timestamp().as_second() + 86_400) else {
            continue;
        };
        if end <= cutoff {
            match std::fs::remove_file(&path) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(AtomicErr::Io { path, source });
                }
            }
        }
    }
    if removed {
        atomic::sync_dir(&directory)?;
    }
    Ok(())
}
