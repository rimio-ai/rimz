use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic::{self, AtomicErr};
use crate::disk::lock::WorkspaceLock;
use crate::disk::paths;

pub const MAX_ENTRIES: usize = 200;
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;

const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptEntry {
    #[serde(with = "jiff::fmt::serde::timestamp::second::required")]
    pub at: Timestamp,
    pub text: String,
    pub to: String,
}

#[derive(Debug, thiserror::Error)]
pub enum PromptHistoryErr {
    #[error("preparing prompt history directory {path}: {source}")]
    Dir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("reading prompt history {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("locking prompt history {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: crate::disk::lock::LockErr,
    },
    #[error("writing prompt history {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: AtomicErr,
    },
    #[error("deleting prompt history {path}: {source}")]
    Delete {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub fn is_enabled() -> bool {
    is_enabled_under(&paths::rimz_home())
}

pub fn is_enabled_under(home: &Path) -> bool {
    crate::config::MachineConfig::load_palette_from(&home.join("config.toml"))
        .unwrap_or_default()
        .prompt_history
}

pub fn load() -> Result<Vec<PromptEntry>, PromptHistoryErr> {
    load_under(&paths::rimz_home())
}

pub fn load_under(home: &Path) -> Result<Vec<PromptEntry>, PromptHistoryErr> {
    let mut entries = read_chronological(&paths::prompt_history_path_under(home))?;
    entries.reverse();
    Ok(entries)
}

pub fn record(text: &str, to: &str, now: Timestamp) -> Result<bool, PromptHistoryErr> {
    record_under(&paths::rimz_home(), text, to, now)
}

pub fn record_under(
    home: &Path,
    text: &str,
    to: &str,
    now: Timestamp,
) -> Result<bool, PromptHistoryErr> {
    if text.is_empty() || text.len() > MAX_PROMPT_BYTES || !is_enabled_under(home) {
        return Ok(false);
    }
    mutate_under(home, |entries| {
        if !is_enabled_under(home) {
            return (false, false);
        }
        entries.retain(|entry| entry.text != text);
        entries.push(PromptEntry {
            at: now,
            text: text.to_owned(),
            to: to.to_owned(),
        });
        if entries.len() > MAX_ENTRIES {
            let drop_count = entries.len() - MAX_ENTRIES;
            entries.drain(..drop_count);
        }
        (true, true)
    })
}

pub fn forget(text: &str) -> Result<bool, PromptHistoryErr> {
    forget_under(&paths::rimz_home(), text)
}

pub fn forget_under(home: &Path, text: &str) -> Result<bool, PromptHistoryErr> {
    let path = paths::prompt_history_path_under(home);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(PromptHistoryErr::Read { path, source }),
    }
    mutate_under(home, |entries| {
        let before = entries.len();
        entries.retain(|entry| entry.text != text);
        let removed = entries.len() != before;
        (removed, removed)
    })
}

pub fn delete() -> Result<bool, PromptHistoryErr> {
    delete_under(&paths::rimz_home())
}

pub fn delete_under(home: &Path) -> Result<bool, PromptHistoryErr> {
    let path = paths::prompt_history_path_under(home);
    let file_exists = match std::fs::symlink_metadata(&path) {
        Ok(_) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(source) => return Err(PromptHistoryErr::Delete { path, source }),
    };
    if !file_exists && !has_temp_siblings(&path) {
        return Ok(false);
    }
    let lock_path = paths::prompt_history_lock_under(home);
    let _guard = WorkspaceLock::acquire(&lock_path).map_err(|source| PromptHistoryErr::Lock {
        path: lock_path,
        source,
    })?;
    let removed_file = match std::fs::remove_file(&path) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(source) => return Err(PromptHistoryErr::Delete { path, source }),
    };
    let removed_siblings = atomic::sweep_stale_temp_siblings(&path, std::time::Duration::ZERO);
    let removed_any = removed_file || removed_siblings > 0;
    if removed_any && let Some(dir) = path.parent() {
        atomic::sync_dir(dir).map_err(|err| match err {
            AtomicErr::Io { path, source } => PromptHistoryErr::Delete { path, source },
            other => PromptHistoryErr::Delete {
                path: dir.to_path_buf(),
                source: std::io::Error::other(other),
            },
        })?;
    }
    Ok(removed_any)
}

fn has_temp_siblings(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let prefix = format!("{file_name}.tmp.");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .any(|name| name.starts_with(&prefix))
}

fn mutate_under<T>(
    home: &Path,
    edit: impl FnOnce(&mut Vec<PromptEntry>) -> (T, bool),
) -> Result<T, PromptHistoryErr> {
    let path = paths::prompt_history_path_under(home);
    if let Some(dir) = path.parent() {
        ensure_history_dir(dir)?;
    }
    let lock_path = paths::prompt_history_lock_under(home);
    let _guard = WorkspaceLock::acquire(&lock_path).map_err(|source| PromptHistoryErr::Lock {
        path: lock_path,
        source,
    })?;
    let mut entries = read_chronological(&path)?;
    let (result, changed) = edit(&mut entries);
    if changed {
        let encoded = encode_capped(&entries, &path)?;
        atomic::write_bytes_atomically_mode(&path, &encoded, FILE_MODE).map_err(|source| {
            PromptHistoryErr::Write {
                path: path.clone(),
                source,
            }
        })?;
    }
    Ok(result)
}

fn ensure_history_dir(dir: &Path) -> Result<(), PromptHistoryErr> {
    atomic::create_dir_all_mode(dir, DIR_MODE).map_err(|err| match err {
        AtomicErr::Io { path, source } => PromptHistoryErr::Dir { path, source },
        other => PromptHistoryErr::Dir {
            path: dir.to_path_buf(),
            source: std::io::Error::other(other),
        },
    })?;
    let mode = std::fs::metadata(dir)
        .map_err(|source| PromptHistoryErr::Dir {
            path: dir.to_path_buf(),
            source,
        })?
        .permissions()
        .mode();
    if (mode & 0o7777) != DIR_MODE {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(DIR_MODE)).map_err(
            |source| PromptHistoryErr::Dir {
                path: dir.to_path_buf(),
                source,
            },
        )?;
    }
    Ok(())
}

fn read_chronological(path: &Path) -> Result<Vec<PromptEntry>, PromptHistoryErr> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(PromptHistoryErr::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    Ok(bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_slice::<PromptEntry>(line).ok())
        .collect())
}

fn encode_capped(entries: &[PromptEntry], path: &Path) -> Result<Vec<u8>, PromptHistoryErr> {
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut line = serde_json::to_vec(entry).map_err(|source| PromptHistoryErr::Write {
            path: path.to_owned(),
            source: AtomicErr::Json(source),
        })?;
        line.push(b'\n');
        lines.push(line);
    }
    let mut total_bytes: usize = lines.iter().map(Vec::len).sum();
    let mut start = 0;
    while total_bytes > MAX_FILE_BYTES && start + 1 < lines.len() {
        total_bytes -= lines[start].len();
        start += 1;
    }
    let mut out = Vec::with_capacity(total_bytes);
    for line in &lines[start..] {
        out.extend_from_slice(line);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
