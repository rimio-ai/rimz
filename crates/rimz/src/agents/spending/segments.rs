use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use jiff::civil::Date;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::disk::atomic::{self, AtomicErr};
use crate::disk::parse_cache::KeyedParseCache;
use crate::disk::paths::SpendingHistoryPaths;

pub(super) struct SegmentMemo<T>(LazyLock<Mutex<KeyedParseCache<Vec<T>>>>);

impl<T: DeserializeOwned> SegmentMemo<T> {
    pub(super) const fn new() -> Self {
        Self(LazyLock::new(|| Mutex::new(KeyedParseCache::default())))
    }

    pub(super) fn read(&self, path: &Path) -> Arc<Vec<T>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_with(path, |bytes| Some(decode(bytes)))
            .ok()
            .flatten()
            .unwrap_or_default()
    }
}

pub(super) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Vec<T> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect()
}

pub(super) fn daily(directory: &Path, now_secs: u64) -> Result<Vec<(PathBuf, Date)>, AtomicErr> {
    let Some(today) = super::closed_days::utc_day(now_secs) else {
        return Ok(Vec::new());
    };
    Ok(super::history::segments(directory)?
        .into_iter()
        .filter_map(|path| {
            let date = super::history::segment_date(&path)?;
            (date <= today).then_some((path, date))
        })
        .collect())
}

pub(super) fn remove(
    directory: &Path,
    expired: impl IntoIterator<Item = PathBuf>,
) -> Result<(), AtomicErr> {
    let mut removed = false;
    for path in expired {
        match std::fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(AtomicErr::Io { path, source }),
        }
    }
    if removed {
        atomic::sync_dir(directory)?;
    }
    Ok(())
}

pub(super) fn append<T: Serialize>(
    paths: &SpendingHistoryPaths,
    path: &Path,
    record: &T,
) -> Result<(), AtomicErr> {
    let mut bytes = Vec::new();
    if has_unfinished_tail(path) {
        bytes.push(b'\n');
    }
    serde_json::to_writer(&mut bytes, record)?;
    bytes.push(b'\n');
    super::history::append(paths, path, &bytes)
}

fn has_unfinished_tail(path: &Path) -> bool {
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
