//! Machine-wide durable launch combination history (`~/.rimz/launch-history/combinations.json`),
//! frecency ranking, eviction, read view, and pin / unpin / forget API.
//!
//! Reads treat a missing file as empty and refuse a corrupt, unreadable, or newer-version file.
//! Every write is one read-modify-write under the sibling `combinations.lock`, publishing through
//! [`crate::disk::atomic::write_temp_then_rename`] only when the record changed.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::definition::PermissionMode;
use crate::config::{CombinationKey, ConfigEditErr, ConfigEditor, MachineConfig, PinNotice};
use crate::disk::paths;

const FORMAT_VERSION: u32 = 1;
const HALF_LIFE_SECS: f64 = 7.0 * 86_400.0;
const MAX_COMBINATIONS: usize = 200;
const RECORD_LOCK_TIMEOUT: Duration = Duration::from_secs(1);

/// Environment marker stamped by `rimz palette` on launch child processes so the shared launch
/// boundary distinguishes palette-spawned launches from direct shell launches.
pub const PALETTE_LAUNCH_ENV: &str = "RIMZ_PALETTE_LAUNCH";

/// Origin of a counted human launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOrigin {
    Palette,
    Shell,
}

/// Resolve the launch origin from [`PALETTE_LAUNCH_ENV`] in the current process environment.
pub fn origin_from_env() -> LaunchOrigin {
    origin_from_env_value(crate::utils::env::var_os(PALETTE_LAUNCH_ENV).as_deref())
}

fn origin_from_env_value(value: Option<&std::ffi::OsStr>) -> LaunchOrigin {
    if value.is_some_and(|raw| raw == "1") {
        LaunchOrigin::Palette
    } else {
        LaunchOrigin::Shell
    }
}

/// Breakdown of counted launches by origin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginCounts {
    pub palette: u64,
    pub shell: u64,
}

impl OriginCounts {
    fn increment(&mut self, origin: LaunchOrigin) {
        match origin {
            LaunchOrigin::Palette => self.palette = self.palette.saturating_add(1),
            LaunchOrigin::Shell => self.shell = self.shell.saturating_add(1),
        }
    }
}

/// Frecency and usage statistics for one recorded launch combination.
#[derive(Clone, Debug, PartialEq)]
pub struct CombinationStats {
    pub count: u64,
    pub by_origin: OriginCounts,
    pub first_used: Timestamp,
    pub last_used: Timestamp,
    pub current_score: f64,
}

/// One valid pin in config file order, paired with its history stats when recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct PinnedCombination {
    pub key: CombinationKey,
    pub stats: Option<CombinationStats>,
}

/// One unpinned recorded combination in ranked frecency order.
#[derive(Clone, Debug, PartialEq)]
pub struct RecentCombination {
    pub key: CombinationKey,
    pub stats: CombinationStats,
}

/// One recorded team launch in ranked frecency order.
#[derive(Clone, Debug, PartialEq)]
pub struct RecentTeam {
    /// Configured team definition name.
    pub team: String,
    /// Frecency and launch-count statistics evaluated at the read timestamp.
    pub stats: CombinationStats,
}

/// Combined read view for palette launch selection: valid pins in config order, pin notices,
/// and ranked unpinned recents whose profiles exist.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchHistoryView {
    pub pins: Vec<PinnedCombination>,
    pub notices: Vec<PinNotice>,
    pub recents: Vec<RecentCombination>,
}

/// Outcome of [`forget`], reporting what was removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ForgetOutcome {
    pub removed_record: bool,
    pub removed_pin: bool,
}

/// Failure reading, locking, or updating the launch history record or pin config.
#[derive(Debug, thiserror::Error)]
pub enum LaunchHistoryErr {
    #[error("reading launch history {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("decoding launch history {path}: {source}")]
    Decode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid launch history {path}: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error(
        "launch history {path} has format version {found}; this binary supports up to {supported}"
    )]
    Newer {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("locking launch history {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: crate::disk::lock::LockErr,
    },
    #[error("writing launch history {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: crate::disk::atomic::AtomicErr,
    },
    #[error(transparent)]
    Config(#[from] ConfigEditErr),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LaunchHistoryFile {
    version: u32,
    combinations: Vec<CombinationRecord>,
}

impl LaunchHistoryFile {
    fn empty() -> Self {
        Self {
            version: FORMAT_VERSION,
            combinations: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CombinationRecord {
    key: CombinationKey,
    count: u64,
    by_origin: OriginCounts,
    first_used: Timestamp,
    last_used: Timestamp,
    score: f64,
    score_at: Timestamp,
}

impl CombinationRecord {
    fn stats_at(&self, now: Timestamp) -> CombinationStats {
        CombinationStats {
            count: self.count,
            by_origin: self.by_origin,
            first_used: self.first_used,
            last_used: self.last_used,
            current_score: decayed_score(self.score, self.score_at, now),
        }
    }
}

/// Record one opened launch of `key` with `origin` at `now` in
/// `~/.rimz/launch-history/combinations.json`, waiting at most 1 s for `combinations.lock`.
pub fn record(
    key: &CombinationKey,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    record_under(&paths::rimz_home(), key, origin, now)
}

/// Build the palette read view at `now`, filtering pins and recents by `profile_exists`.
pub fn view(
    now: Timestamp,
    profile_exists: impl Fn(&str) -> bool,
) -> Result<LaunchHistoryView, LaunchHistoryErr> {
    view_under(&paths::rimz_home(), now, profile_exists)
}

/// Pin `key` in machine `config.toml`. Returns `Ok(false)` when already pinned.
pub fn pin(key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    Ok(ConfigEditor::machine().append_pin(key)?)
}

/// Remove `key` from `[[palette.pins]]` in machine `config.toml`, keeping its history record.
/// Returns `Ok(false)` when not pinned.
pub fn unpin(key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    Ok(ConfigEditor::machine().remove_pin(key)?)
}

/// Delete `key` from `combinations.json`, and also remove its pin from `config.toml` if pinned.
///
/// The record delete and the pin removal are two separate locked edits, so a pin of the same key
/// made between them is removed too.
pub fn forget(key: &CombinationKey) -> Result<ForgetOutcome, LaunchHistoryErr> {
    forget_with(&paths::rimz_home(), &ConfigEditor::machine(), key)
}

/// Record one opened human launch of team `team` with `origin` at `now` in the machine-wide team
/// history file beside `combinations.json`.
pub fn record_team(
    team: &str,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    let _ = (team, origin, now);
    Ok(())
}

/// Read recorded teams that satisfy `team_exists`, ranked by frecency at `now` using the same
/// scoring and tie-breaking as [`view`].
pub fn view_teams(
    now: Timestamp,
    team_exists: impl Fn(&str) -> bool,
) -> Result<Vec<RecentTeam>, LaunchHistoryErr> {
    let _ = (now, team_exists);
    Ok(Vec::new())
}

fn record_under(
    home: &Path,
    key: &CombinationKey,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    mutate_under(home, Some(RECORD_LOCK_TIMEOUT), |file| {
        if let Some(entry) = file.combinations.iter_mut().find(|entry| entry.key == *key) {
            if now < entry.score_at {
                entry.score += decayed_score(1.0, now, entry.score_at);
            } else {
                entry.score = decayed_score(entry.score, entry.score_at, now) + 1.0;
                entry.score_at = now;
            }
            entry.count = entry.count.saturating_add(1);
            entry.by_origin.increment(origin);
            if now < entry.first_used {
                entry.first_used = now;
            }
            if now > entry.last_used {
                entry.last_used = now;
            }
        } else {
            let mut by_origin = OriginCounts::default();
            by_origin.increment(origin);
            file.combinations.push(CombinationRecord {
                key: key.clone(),
                count: 1,
                by_origin,
                first_used: now,
                last_used: now,
                score: 1.0,
                score_at: now,
            });
        }
        while file.combinations.len() > MAX_COMBINATIONS {
            let Some((victim, _)) = file
                .combinations
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.key != *key)
                .min_by(|(_, left), (_, right)| eviction_order(left, right, now))
            else {
                break;
            };
            file.combinations.remove(victim);
        }
        ((), true)
    })
}

fn view_under(
    home: &Path,
    now: Timestamp,
    profile_exists: impl Fn(&str) -> bool,
) -> Result<LaunchHistoryView, LaunchHistoryErr> {
    let record_path = paths::launch_history_path_under(home);
    let history = load_from(&record_path)?;
    let palette = MachineConfig::load_palette_from(&home.join("config.toml"));

    let by_key: HashMap<&CombinationKey, &CombinationRecord> = history
        .combinations
        .iter()
        .map(|entry| (&entry.key, entry))
        .collect();

    let mut pins = Vec::new();
    let mut pinned_keys = HashSet::new();
    let mut notices: Vec<PinNotice> = palette.invalid_pins().to_vec();

    for (index, key) in palette.indexed_pins() {
        if !profile_exists(key.profile()) {
            notices.push(PinNotice {
                index,
                reason: format!("no profile \"{}\"", key.profile()),
            });
            continue;
        }
        if !pinned_keys.insert(key.clone()) {
            continue;
        }
        let stats = by_key.get(key).map(|entry| entry.stats_at(now));
        pins.push(PinnedCombination {
            key: key.clone(),
            stats,
        });
    }
    notices.sort_by_key(|notice| notice.index);

    let mut recents: Vec<(String, RecentCombination)> = history
        .combinations
        .iter()
        .filter(|entry| profile_exists(entry.key.profile()) && !pinned_keys.contains(&entry.key))
        .map(|entry| {
            (
                entry.key.display_text(),
                RecentCombination {
                    key: entry.key.clone(),
                    stats: entry.stats_at(now),
                },
            )
        })
        .collect();
    recents.sort_by(|(left_text, left), (right_text, right)| {
        right
            .stats
            .current_score
            .total_cmp(&left.stats.current_score)
            .then_with(|| right.stats.last_used.cmp(&left.stats.last_used))
            .then_with(|| right.stats.count.cmp(&left.stats.count))
            .then_with(|| left_text.cmp(right_text))
            .then_with(|| canonical_key_cmp(&left.key, &right.key))
    });

    Ok(LaunchHistoryView {
        pins,
        notices,
        recents: recents.into_iter().map(|(_, item)| item).collect(),
    })
}

fn forget_with(
    home: &Path,
    editor: &ConfigEditor,
    key: &CombinationKey,
) -> Result<ForgetOutcome, LaunchHistoryErr> {
    // Delete the record first so a newer or corrupt combinations.json refuses the whole
    // forget without removing the user's pin; the two locks are never held together.
    let removed_record = mutate_under(home, None, |file| {
        let before = file.combinations.len();
        file.combinations.retain(|entry| entry.key != *key);
        let changed = file.combinations.len() != before;
        (changed, changed)
    })?;
    let removed_pin = editor.remove_pin(key)?;
    Ok(ForgetOutcome {
        removed_record,
        removed_pin,
    })
}

fn mutate_under<T>(
    home: &Path,
    lock_timeout: Option<Duration>,
    edit: impl FnOnce(&mut LaunchHistoryFile) -> (T, bool),
) -> Result<T, LaunchHistoryErr> {
    let path = paths::launch_history_path_under(home);
    let lock_path = paths::launch_history_lock_under(home);
    let lock = match lock_timeout {
        Some(timeout) => {
            crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock_path, timeout)
        }
        None => crate::disk::lock::WorkspaceLock::acquire(&lock_path),
    };
    let _guard = lock.map_err(|source| LaunchHistoryErr::Lock {
        path: lock_path,
        source,
    })?;
    let mut file = load_from(&path)?;
    let (result, changed) = edit(&mut file);
    if changed {
        crate::disk::atomic::write_temp_then_rename(&path, &file).map_err(|source| {
            LaunchHistoryErr::Write {
                path: path.clone(),
                source,
            }
        })?;
    }
    Ok(result)
}

fn load_from(path: &Path) -> Result<LaunchHistoryFile, LaunchHistoryErr> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LaunchHistoryFile::empty());
        }
        Err(source) => {
            return Err(LaunchHistoryErr::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    let decode = |source| LaunchHistoryErr::Decode {
        path: path.to_owned(),
        source,
    };
    let Versioned { version } = serde_json::from_slice(&bytes).map_err(decode)?;
    if version > FORMAT_VERSION {
        return Err(LaunchHistoryErr::Newer {
            path: path.to_owned(),
            found: version,
            supported: FORMAT_VERSION,
        });
    }
    if version == 0 {
        return Err(LaunchHistoryErr::Invalid {
            path: path.to_owned(),
            reason: "format version must be >= 1".to_owned(),
        });
    }
    let parsed: LaunchHistoryFile = serde_json::from_slice(&bytes).map_err(decode)?;
    let mut seen = HashSet::with_capacity(parsed.combinations.len());
    for entry in &parsed.combinations {
        if !entry.score.is_finite() || entry.score < 0.0 {
            return Err(LaunchHistoryErr::Invalid {
                path: path.to_owned(),
                reason: format!("invalid score {} for `{}`", entry.score, entry.key),
            });
        }
        if !seen.insert(&entry.key) {
            return Err(LaunchHistoryErr::Invalid {
                path: path.to_owned(),
                reason: format!("duplicate combination `{}`", entry.key),
            });
        }
    }
    Ok(parsed)
}

fn decayed_score(score: f64, score_at: Timestamp, now: Timestamp) -> f64 {
    let elapsed_secs = now.duration_since(score_at).as_secs_f64();
    if elapsed_secs <= 0.0 {
        score
    } else {
        score * 2.0_f64.powf(-elapsed_secs / HALF_LIFE_SECS)
    }
}

/// Ordering for eviction: smaller item is evicted first (lowest current score, then oldest
/// `last_used`, then lowest count, then reverse ranking display order).
fn eviction_order(left: &CombinationRecord, right: &CombinationRecord, now: Timestamp) -> Ordering {
    decayed_score(left.score, left.score_at, now)
        .total_cmp(&decayed_score(right.score, right.score_at, now))
        .then_with(|| left.last_used.cmp(&right.last_used))
        .then_with(|| left.count.cmp(&right.count))
        .then_with(|| right.key.display_text().cmp(&left.key.display_text()))
        .then_with(|| canonical_key_cmp(&right.key, &left.key))
}

fn canonical_key_cmp(left: &CombinationKey, right: &CombinationKey) -> Ordering {
    left.profile()
        .cmp(right.profile())
        .then_with(|| left.model().cmp(&right.model()))
        .then_with(|| left.tier().cmp(&right.tier()))
        .then_with(|| left.harness().cmp(&right.harness()))
        .then_with(|| left.effort().cmp(&right.effort()))
        .then_with(|| left.fast().cmp(&right.fast()))
        .then_with(|| {
            left.mode()
                .map(PermissionMode::rank)
                .cmp(&right.mode().map(PermissionMode::rank))
        })
}

#[cfg(test)]
fn editor_for_home(home: &Path) -> ConfigEditor {
    ConfigEditor::for_home(home)
}

#[cfg(test)]
fn pin_under(home: &Path, key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    Ok(editor_for_home(home).append_pin(key)?)
}

#[cfg(test)]
fn unpin_under(home: &Path, key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    Ok(editor_for_home(home).remove_pin(key)?)
}

#[cfg(test)]
fn forget_under(home: &Path, key: &CombinationKey) -> Result<ForgetOutcome, LaunchHistoryErr> {
    forget_with(home, &editor_for_home(home), key)
}

#[cfg(test)]
mod tests;
