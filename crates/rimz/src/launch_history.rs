use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::definition::PermissionMode;
use crate::config::{CombinationKey, ConfigEditErr, ConfigEditor, MachineConfig, PinNotice};
use crate::disk::atomic::AtomicErr;
use crate::disk::paths;

const FORMAT_VERSION: u32 = 1;
const HALF_LIFE_SECS: f64 = 7.0 * 86_400.0;
const MAX_COMBINATIONS: usize = 200;
const DIR_MODE: u32 = 0o700;
const RECORD_LOCK_TIMEOUT: Option<Duration> = Some(Duration::from_secs(1));

pub const PALETTE_LAUNCH_ENV: &str = "RIMZ_PALETTE_LAUNCH";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOrigin {
    Palette,
    Shell,
}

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

#[derive(Clone, Debug, PartialEq)]
pub struct CombinationStats {
    pub count: u64,
    pub by_origin: OriginCounts,
    pub first_used: Timestamp,
    pub last_used: Timestamp,
    pub current_score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PinnedCombination {
    pub key: CombinationKey,
    pub stats: Option<CombinationStats>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecentCombination {
    pub key: CombinationKey,
    pub stats: CombinationStats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecentTeam {
    pub team: String,
    pub stats: CombinationStats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LaunchHistoryView {
    pub pins: Vec<PinnedCombination>,
    pub notices: Vec<PinNotice>,
    pub recents: Vec<RecentCombination>,
}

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

#[derive(Clone, Debug, Serialize, Deserialize)]
struct UsageFields {
    count: u64,
    by_origin: OriginCounts,
    first_used: Timestamp,
    last_used: Timestamp,
    score: f64,
    score_at: Timestamp,
}

impl UsageFields {
    fn first_hit(origin: LaunchOrigin, now: Timestamp) -> Self {
        let mut by_origin = OriginCounts::default();
        by_origin.increment(origin);
        Self {
            count: 1,
            by_origin,
            first_used: now,
            last_used: now,
            score: 1.0,
            score_at: now,
        }
    }

    fn stats_at(&self, now: Timestamp) -> CombinationStats {
        CombinationStats {
            count: self.count,
            by_origin: self.by_origin,
            first_used: self.first_used,
            last_used: self.last_used,
            current_score: decayed_score(self.score, self.score_at, now),
        }
    }

    fn record_hit(&mut self, origin: LaunchOrigin, now: Timestamp) {
        advance_score(&mut self.score, &mut self.score_at, now);
        self.count = self.count.saturating_add(1);
        self.by_origin.increment(origin);
        if now < self.first_used {
            self.first_used = now;
        }
        if now > self.last_used {
            self.last_used = now;
        }
    }

    fn eviction_cmp(&self, other: &Self, now: Timestamp) -> Ordering {
        decayed_score(self.score, self.score_at, now)
            .total_cmp(&decayed_score(other.score, other.score_at, now))
            .then_with(|| self.last_used.cmp(&other.last_used))
            .then_with(|| self.count.cmp(&other.count))
    }

    fn has_valid_score(&self) -> bool {
        self.score.is_finite() && self.score >= 0.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CombinationRecord {
    key: CombinationKey,
    #[serde(flatten)]
    usage: UsageFields,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TeamHistoryFile {
    version: u32,
    teams: Vec<TeamRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TeamRecord {
    team: String,
    #[serde(flatten)]
    usage: UsageFields,
}

pub fn record(
    key: &CombinationKey,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    record_under(&paths::rimz_home(), key, origin, now)
}

pub fn view(
    now: Timestamp,
    profile_exists: impl Fn(&str) -> bool,
) -> Result<LaunchHistoryView, LaunchHistoryErr> {
    view_under(&paths::rimz_home(), now, profile_exists)
}

pub fn pin(key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    Ok(ConfigEditor::machine().append_pin(key)?)
}

pub fn unpin(key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    Ok(ConfigEditor::machine().remove_pin(key)?)
}

pub fn forget(key: &CombinationKey) -> Result<bool, LaunchHistoryErr> {
    forget_with(&paths::rimz_home(), &ConfigEditor::machine(), key)
}

pub fn record_team(
    team: &str,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    record_team_under(&paths::rimz_home(), team, origin, now)
}

pub fn view_teams(
    now: Timestamp,
    team_exists: impl Fn(&str) -> bool,
) -> Result<Vec<RecentTeam>, LaunchHistoryErr> {
    view_teams_under(&paths::rimz_home(), now, team_exists)
}

fn record_team_under(
    home: &Path,
    team: &str,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    let path = paths::team_launch_history_path_under(home);
    if !is_valid_team_name(team) {
        return Err(LaunchHistoryErr::Invalid {
            path,
            reason: format!("invalid team name `{team}`"),
        });
    }
    mutate_file_under(home, &path, RECORD_LOCK_TIMEOUT, load_teams_from, |file| {
        if let Some(entry) = file.teams.iter_mut().find(|entry| entry.team == team) {
            entry.usage.record_hit(origin, now);
        } else {
            file.teams.push(TeamRecord {
                team: team.to_owned(),
                usage: UsageFields::first_hit(origin, now),
            });
        }
        while file.teams.len() > MAX_COMBINATIONS {
            let Some((victim, _)) = file
                .teams
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.team != team)
                .min_by(|(_, left), (_, right)| {
                    left.usage
                        .eviction_cmp(&right.usage, now)
                        .then_with(|| right.team.cmp(&left.team))
                })
            else {
                break;
            };
            file.teams.remove(victim);
        }
        true
    })
}

fn view_teams_under(
    home: &Path,
    now: Timestamp,
    team_exists: impl Fn(&str) -> bool,
) -> Result<Vec<RecentTeam>, LaunchHistoryErr> {
    let record_path = paths::team_launch_history_path_under(home);
    let history = load_teams_from(&record_path)?;
    let mut recents: Vec<RecentTeam> = history
        .teams
        .iter()
        .filter(|entry| team_exists(&entry.team))
        .map(|entry| RecentTeam {
            team: entry.team.clone(),
            stats: entry.usage.stats_at(now),
        })
        .collect();
    recents.sort_by(|left, right| {
        ranking_stats_cmp(&left.stats, &right.stats).then_with(|| left.team.cmp(&right.team))
    });
    Ok(recents)
}

fn record_under(
    home: &Path,
    key: &CombinationKey,
    origin: LaunchOrigin,
    now: Timestamp,
) -> Result<(), LaunchHistoryErr> {
    let path = paths::launch_history_path_under(home);
    mutate_file_under(home, &path, RECORD_LOCK_TIMEOUT, load_from, |file| {
        if let Some(entry) = file.combinations.iter_mut().find(|entry| entry.key == *key) {
            entry.usage.record_hit(origin, now);
        } else {
            file.combinations.push(CombinationRecord {
                key: key.clone(),
                usage: UsageFields::first_hit(origin, now),
            });
        }
        while file.combinations.len() > MAX_COMBINATIONS {
            let Some((victim, _)) = file
                .combinations
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.key != *key)
                .min_by(|(_, left), (_, right)| {
                    left.usage
                        .eviction_cmp(&right.usage, now)
                        .then_with(|| right.key.display_text().cmp(&left.key.display_text()))
                        .then_with(|| canonical_key_cmp(&right.key, &left.key))
                })
            else {
                break;
            };
            file.combinations.remove(victim);
        }
        true
    })
}

fn view_under(
    home: &Path,
    now: Timestamp,
    profile_exists: impl Fn(&str) -> bool,
) -> Result<LaunchHistoryView, LaunchHistoryErr> {
    let record_path = paths::launch_history_path_under(home);
    let history = load_from(&record_path)?;
    let palette =
        MachineConfig::load_palette_from(&home.join("config.toml")).map_err(|source| {
            LaunchHistoryErr::Config(ConfigEditErr::Load {
                source: Box::new(source),
            })
        })?;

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
        let stats = by_key.get(key).map(|entry| entry.usage.stats_at(now));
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
                    stats: entry.usage.stats_at(now),
                },
            )
        })
        .collect();
    recents.sort_by(|(left_text, left), (right_text, right)| {
        ranking_stats_cmp(&left.stats, &right.stats)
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
) -> Result<bool, LaunchHistoryErr> {
    let path = paths::launch_history_path_under(home);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            mutate_file_under(home, &path, None, load_from, |file| {
                let before = file.combinations.len();
                file.combinations.retain(|entry| entry.key != *key);
                file.combinations.len() != before
            })?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(LaunchHistoryErr::Read { path, source }),
    }
    Ok(editor.remove_pin(key)?)
}

fn mutate_file_under<F>(
    home: &Path,
    path: &Path,
    lock_timeout: Option<Duration>,
    load: impl FnOnce(&Path) -> Result<F, LaunchHistoryErr>,
    edit: impl FnOnce(&mut F) -> bool,
) -> Result<(), LaunchHistoryErr>
where
    F: Serialize,
{
    ensure_history_dir(path)?;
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
    let mut file = load(path)?;
    if edit(&mut file) {
        crate::disk::atomic::write_temp_then_rename(path, &file).map_err(|source| {
            LaunchHistoryErr::Write {
                path: path.to_owned(),
                source,
            }
        })?;
    }
    Ok(())
}

fn ensure_history_dir(path: &Path) -> Result<(), LaunchHistoryErr> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    crate::disk::atomic::create_dir_all_mode(dir, DIR_MODE).map_err(|source| {
        LaunchHistoryErr::Write {
            path: dir.to_path_buf(),
            source,
        }
    })?;
    let mode = std::fs::metadata(dir)
        .map_err(|source| LaunchHistoryErr::Write {
            path: dir.to_path_buf(),
            source: AtomicErr::Io {
                path: dir.to_path_buf(),
                source,
            },
        })?
        .permissions()
        .mode();
    if (mode & 0o7777) != DIR_MODE {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(DIR_MODE)).map_err(
            |source| LaunchHistoryErr::Write {
                path: dir.to_path_buf(),
                source: AtomicErr::Io {
                    path: dir.to_path_buf(),
                    source,
                },
            },
        )?;
    }
    Ok(())
}

fn load_versioned<T>(path: &Path, empty: impl FnOnce() -> T) -> Result<T, LaunchHistoryErr>
where
    T: serde::de::DeserializeOwned,
{
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(empty());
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
    serde_json::from_slice(&bytes).map_err(decode)
}

fn validate_row<'a, K: Eq + std::hash::Hash + std::fmt::Display>(
    path: &Path,
    seen: &mut HashSet<&'a K>,
    key: &'a K,
    usage: &UsageFields,
    noun: &str,
) -> Result<(), LaunchHistoryErr> {
    let reason = if !usage.has_valid_score() {
        format!("invalid score {} for `{key}`", usage.score)
    } else if !seen.insert(key) {
        format!("duplicate {noun} `{key}`")
    } else {
        return Ok(());
    };
    Err(LaunchHistoryErr::Invalid {
        path: path.to_owned(),
        reason,
    })
}

fn load_from(path: &Path) -> Result<LaunchHistoryFile, LaunchHistoryErr> {
    let parsed = load_versioned(path, || LaunchHistoryFile {
        version: FORMAT_VERSION,
        combinations: Vec::new(),
    })?;
    let mut seen = HashSet::with_capacity(parsed.combinations.len());
    for entry in &parsed.combinations {
        validate_row(path, &mut seen, &entry.key, &entry.usage, "combination")?;
    }
    Ok(parsed)
}

fn load_teams_from(path: &Path) -> Result<TeamHistoryFile, LaunchHistoryErr> {
    let parsed = load_versioned(path, || TeamHistoryFile {
        version: FORMAT_VERSION,
        teams: Vec::new(),
    })?;
    let mut seen = HashSet::with_capacity(parsed.teams.len());
    for entry in &parsed.teams {
        if !is_valid_team_name(&entry.team) {
            return Err(LaunchHistoryErr::Invalid {
                path: path.to_owned(),
                reason: format!("invalid team name `{}`", entry.team),
            });
        }
        validate_row(path, &mut seen, &entry.team, &entry.usage, "team")?;
    }
    Ok(parsed)
}

fn is_valid_team_name(team: &str) -> bool {
    !team.is_empty() && team.trim() == team
}

pub(crate) fn advance_score(score: &mut f64, score_at: &mut Timestamp, now: Timestamp) {
    if now < *score_at {
        *score += decayed_score(1.0, now, *score_at);
    } else {
        *score = decayed_score(*score, *score_at, now) + 1.0;
        *score_at = now;
    }
}

fn ranking_stats_cmp(left: &CombinationStats, right: &CombinationStats) -> Ordering {
    right
        .current_score
        .total_cmp(&left.current_score)
        .then_with(|| right.last_used.cmp(&left.last_used))
        .then_with(|| right.count.cmp(&left.count))
}

pub(crate) fn decayed_score(score: f64, score_at: Timestamp, now: Timestamp) -> f64 {
    let elapsed_secs = now.duration_since(score_at).as_secs_f64();
    if elapsed_secs <= 0.0 {
        score
    } else {
        score * 2.0_f64.powf(-elapsed_secs / HALF_LIFE_SECS)
    }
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
mod tests;
