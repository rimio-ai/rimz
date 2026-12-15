use std::cmp::Ordering;
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic::AtomicErr;
use crate::disk::paths;

const FORMAT_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 200;
const RECORD_LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const DIR_MODE: u32 = 0o700;

pub const TARGET_SLOT: &str = "{target}";

#[derive(Clone, Debug, PartialEq)]
pub struct CommandUse {
    pub argv: Vec<String>,
    pub count: u64,
    pub first_used: Timestamp,
    pub last_used: Timestamp,
    pub current_score: f64,
}

impl CommandUse {
    pub fn has_target_slot(&self) -> bool {
        self.argv.iter().any(|word| word == TARGET_SLOT)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommandHistoryErr {
    #[error("reading command history {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("decoding command history {path}: {source}")]
    Decode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid command history {path}: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error(
        "command history {path} has format version {found}; this binary supports up to {supported}"
    )]
    Newer {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error("locking command history {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: crate::disk::lock::LockErr,
    },
    #[error("writing command history {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: crate::disk::atomic::AtomicErr,
    },
}

impl CommandHistoryErr {
    pub fn path(&self) -> &Path {
        match self {
            Self::Read { path, .. }
            | Self::Decode { path, .. }
            | Self::Invalid { path, .. }
            | Self::Newer { path, .. }
            | Self::Lock { path, .. }
            | Self::Write { path, .. } => path,
        }
    }
}

pub fn normalize_argv(argv: &[String], target: Option<&str>) -> Vec<String> {
    let target = target.filter(|target| !target.is_empty());
    argv.iter()
        .map(|word| match target {
            Some(target) if word == target => TARGET_SLOT.to_owned(),
            _ => word.clone(),
        })
        .collect()
}

pub fn record(
    argv: &[String],
    target: Option<&str>,
    now: Timestamp,
) -> Result<(), CommandHistoryErr> {
    record_under(&paths::rimz_home(), argv, target, now)
}

pub fn view(now: Timestamp) -> Result<Vec<CommandUse>, CommandHistoryErr> {
    view_under(&paths::rimz_home(), now)
}

pub fn forget(argv: &[String]) -> Result<bool, CommandHistoryErr> {
    forget_under(&paths::rimz_home(), argv)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CommandHistoryFile {
    version: u32,
    commands: Vec<CommandRecord>,
}

impl CommandHistoryFile {
    fn empty() -> Self {
        Self {
            version: FORMAT_VERSION,
            commands: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CommandRecord {
    argv: Vec<String>,
    count: u64,
    first_used: Timestamp,
    last_used: Timestamp,
    score: f64,
    score_at: Timestamp,
}

impl CommandRecord {
    fn first_hit(argv: Vec<String>, now: Timestamp) -> Self {
        Self {
            argv,
            count: 1,
            first_used: now,
            last_used: now,
            score: 1.0,
            score_at: now,
        }
    }

    fn record_hit(&mut self, now: Timestamp) {
        crate::launch_history::advance_score(&mut self.score, &mut self.score_at, now);
        self.count = self.count.saturating_add(1);
        if now < self.first_used {
            self.first_used = now;
        }
        if now > self.last_used {
            self.last_used = now;
        }
    }

    fn to_use(&self, now: Timestamp) -> CommandUse {
        CommandUse {
            argv: self.argv.clone(),
            count: self.count,
            first_used: self.first_used,
            last_used: self.last_used,
            current_score: crate::launch_history::decayed_score(self.score, self.score_at, now),
        }
    }

    fn has_valid_score(&self) -> bool {
        self.score.is_finite() && self.score >= 0.0
    }
}

fn record_under(
    home: &Path,
    argv: &[String],
    target: Option<&str>,
    now: Timestamp,
) -> Result<(), CommandHistoryErr> {
    record_under_with_timeout(home, argv, target, now, Some(RECORD_LOCK_TIMEOUT))
}

fn record_under_with_timeout(
    home: &Path,
    argv: &[String],
    target: Option<&str>,
    now: Timestamp,
    lock_timeout: Option<Duration>,
) -> Result<(), CommandHistoryErr> {
    if !is_valid_argv(argv) {
        return Err(CommandHistoryErr::Invalid {
            path: paths::command_history_path_under(home),
            reason: "command argv must start with a non-empty word".to_owned(),
        });
    }
    let normalized = normalize_argv(argv, target);
    mutate_under(home, lock_timeout, |file| {
        if let Some(entry) = file
            .commands
            .iter_mut()
            .find(|entry| entry.argv == normalized)
        {
            entry.record_hit(now);
        } else {
            file.commands
                .push(CommandRecord::first_hit(normalized.clone(), now));
        }
        while file.commands.len() > MAX_ENTRIES {
            let Some((victim, _)) = file
                .commands
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.argv != normalized)
                .min_by(|(_, left), (_, right)| eviction_order(left, right, now))
            else {
                break;
            };
            file.commands.remove(victim);
        }
        ((), true)
    })
}

fn view_under(home: &Path, now: Timestamp) -> Result<Vec<CommandUse>, CommandHistoryErr> {
    let path = paths::command_history_path_under(home);
    let history = load_from(&path)?;
    let mut ranked: Vec<CommandUse> = history
        .commands
        .iter()
        .map(|entry| entry.to_use(now))
        .collect();
    ranked.sort_by(ranking_order);
    Ok(ranked)
}

fn forget_under(home: &Path, argv: &[String]) -> Result<bool, CommandHistoryErr> {
    let path = paths::command_history_path_under(home);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(CommandHistoryErr::Read { path, source }),
    }
    mutate_under(home, None, |file| {
        let before = file.commands.len();
        file.commands.retain(|entry| entry.argv != argv);
        let removed = file.commands.len() != before;
        (removed, removed)
    })
}

fn mutate_under<T>(
    home: &Path,
    lock_timeout: Option<Duration>,
    edit: impl FnOnce(&mut CommandHistoryFile) -> (T, bool),
) -> Result<T, CommandHistoryErr> {
    let path = paths::command_history_path_under(home);
    ensure_history_dir(&path)?;
    let lock_path = paths::command_history_lock_under(home);
    let lock = match lock_timeout {
        Some(timeout) => {
            crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock_path, timeout)
        }
        None => crate::disk::lock::WorkspaceLock::acquire(&lock_path),
    };
    let _guard = lock.map_err(|source| CommandHistoryErr::Lock {
        path: lock_path,
        source,
    })?;
    let mut file = load_from(&path)?;
    let (result, changed) = edit(&mut file);
    if changed {
        crate::disk::atomic::write_private_temp_then_rename(&path, &file).map_err(|source| {
            CommandHistoryErr::Write {
                path: path.clone(),
                source,
            }
        })?;
    }
    Ok(result)
}

fn ensure_history_dir(path: &Path) -> Result<(), CommandHistoryErr> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    crate::disk::atomic::create_dir_all_mode(dir, DIR_MODE).map_err(|source| {
        CommandHistoryErr::Write {
            path: dir.to_path_buf(),
            source,
        }
    })?;
    let mode = std::fs::metadata(dir)
        .map_err(|source| CommandHistoryErr::Write {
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
            |source| CommandHistoryErr::Write {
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

fn load_from(path: &Path) -> Result<CommandHistoryFile, CommandHistoryErr> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CommandHistoryFile::empty());
        }
        Err(source) => {
            return Err(CommandHistoryErr::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    let decode = |source| CommandHistoryErr::Decode {
        path: path.to_owned(),
        source,
    };
    let Versioned { version } = serde_json::from_slice(&bytes).map_err(decode)?;
    if version > FORMAT_VERSION {
        return Err(CommandHistoryErr::Newer {
            path: path.to_owned(),
            found: version,
            supported: FORMAT_VERSION,
        });
    }
    if version == 0 {
        return Err(CommandHistoryErr::Invalid {
            path: path.to_owned(),
            reason: "format version must be >= 1".to_owned(),
        });
    }
    let parsed: CommandHistoryFile = serde_json::from_slice(&bytes).map_err(decode)?;
    let mut seen: HashSet<&[String]> = HashSet::with_capacity(parsed.commands.len());
    for entry in &parsed.commands {
        if !is_valid_argv(&entry.argv) {
            return Err(CommandHistoryErr::Invalid {
                path: path.to_owned(),
                reason: "command argv must start with a non-empty word".to_owned(),
            });
        }
        if !entry.has_valid_score() {
            return Err(CommandHistoryErr::Invalid {
                path: path.to_owned(),
                reason: format!("invalid score {} for `{:?}`", entry.score, entry.argv),
            });
        }
        if !seen.insert(entry.argv.as_slice()) {
            return Err(CommandHistoryErr::Invalid {
                path: path.to_owned(),
                reason: format!("duplicate command `{:?}`", entry.argv),
            });
        }
    }
    Ok(parsed)
}

fn is_valid_argv(argv: &[String]) -> bool {
    argv.first().is_some_and(|head| !head.trim().is_empty())
}

fn ranking_order(left: &CommandUse, right: &CommandUse) -> Ordering {
    right
        .current_score
        .total_cmp(&left.current_score)
        .then_with(|| right.last_used.cmp(&left.last_used))
        .then_with(|| right.count.cmp(&left.count))
        .then_with(|| left.argv.cmp(&right.argv))
}

fn eviction_order(left: &CommandRecord, right: &CommandRecord, now: Timestamp) -> Ordering {
    crate::launch_history::decayed_score(left.score, left.score_at, now)
        .total_cmp(&crate::launch_history::decayed_score(
            right.score,
            right.score_at,
            now,
        ))
        .then_with(|| left.last_used.cmp(&right.last_used))
        .then_with(|| left.count.cmp(&right.count))
        .then_with(|| right.argv.cmp(&left.argv))
}

#[cfg(test)]
mod tests;
