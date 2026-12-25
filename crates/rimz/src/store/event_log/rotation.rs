use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use crate::disk::atomic::{self, sync_dir};

use super::{EventLogErr, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RotationOutcome {
    Skipped {
        current_bytes: u64,
    },
    Rotated {
        archive_path: PathBuf,
        bytes_rotated: u64,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PruneOutcome {
    pub files_removed: usize,
    pub bytes_removed: u64,
}

impl RotationOutcome {
    pub fn is_rotated(&self) -> bool {
        matches!(self, Self::Rotated { .. })
    }
}

#[must_use = "durability barrier; check the result"]
pub fn rotate(events_log: &Path, archive_dir: &Path, min_bytes: u64) -> Result<RotationOutcome> {
    let current_bytes = super::log_len(events_log)?;
    if current_bytes == 0 || current_bytes < min_bytes {
        return Ok(RotationOutcome::Skipped { current_bytes });
    }

    fs::create_dir_all(archive_dir).map_err(EventLogErr::io(archive_dir))?;

    atomic::sync_file_data(events_log)?;
    let name = format!("events.{}.jsonl", Uuid::now_v7().simple());
    let archive_path = archive_dir.join(&name);
    fs::rename(events_log, &archive_path).map_err(EventLogErr::io(events_log))?;
    if let Some(parent) = events_log.parent() {
        sync_dir(parent)?;
    }
    sync_dir(archive_dir)?;

    Ok(RotationOutcome::Rotated {
        archive_path,
        bytes_rotated: current_bytes,
    })
}

#[must_use = "maintenance report; surface it to the caller"]
pub fn prune_archive(archive_dir: &Path, older_than: Duration) -> Result<PruneOutcome> {
    let paths = archive_paths(archive_dir)?;
    let now = SystemTime::now();
    let mut report = PruneOutcome::default();
    for path in paths {
        let path = path?;
        let metadata = fs::symlink_metadata(&path).map_err(EventLogErr::io(&path))?;
        let modified = metadata.modified().map_err(EventLogErr::io(&path))?;
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age < older_than {
            continue;
        }
        let bytes = metadata.len();
        fs::remove_file(&path).map_err(EventLogErr::io(&path))?;
        report.files_removed += 1;
        report.bytes_removed = report.bytes_removed.saturating_add(bytes);
    }
    Ok(report)
}

fn archive_paths(archive_dir: &Path) -> Result<impl Iterator<Item = Result<PathBuf>> + '_> {
    let entries = match fs::read_dir(archive_dir) {
        Ok(entries) => Some(entries),
        Err(source) if source.kind() == io::ErrorKind::NotFound => None,
        Err(source) => return Err(EventLogErr::io(archive_dir)(source)),
    };
    Ok(entries
        .into_iter()
        .flatten()
        .filter_map(move |entry| match entry {
            Ok(entry) => {
                let path = entry.path();
                if !is_archive_name(&path) {
                    return None;
                }
                match entry.file_type() {
                    Ok(kind) if kind.is_file() => Some(Ok(path)),
                    Ok(_) => None,
                    Err(source) if source.kind() == io::ErrorKind::NotFound => None,
                    Err(source) => Some(Err(EventLogErr::io(&path)(source))),
                }
            }
            Err(source) => Some(Err(EventLogErr::io(archive_dir)(source))),
        }))
}

pub(in crate::store) fn is_archive_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("events."))
        .and_then(|rest| rest.strip_suffix(".jsonl"))
        .is_some_and(|hex| {
            hex.len() == 32
                && hex
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

pub fn newest_archives(archive_dir: &Path, limit: usize) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = archive_paths(archive_dir)?.collect::<Result<_>>()?;
    paths.sort();
    if paths.len() > limit {
        paths.drain(..paths.len() - limit);
    }
    Ok(paths)
}
