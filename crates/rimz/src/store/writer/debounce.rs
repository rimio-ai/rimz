use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use tracing::warn;

use crate::disk::{atomic, paths::StatePaths};

pub(super) fn stamp_due(path: &std::path::Path, interval: Duration) -> bool {
    let Some(age) = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
    else {
        return true;
    };
    age >= interval
}

pub(super) fn touch_stamp(path: &std::path::Path) {
    let _ = std::fs::write(path, b"");
}

pub(super) fn claim(path: &std::path::Path, interval: Duration) -> bool {
    let due = stamp_due(path, interval);
    if due {
        touch_stamp(path);
    }
    due
}

const LOG_SYNC_INTERVAL: Duration = Duration::from_secs(1);

fn log_sync_stamp(paths: &StatePaths) -> PathBuf {
    paths.cache_dir.join("log-sync.stamp")
}

pub(super) fn sync_log_debounced(paths: &StatePaths) {
    if !stamp_due(&log_sync_stamp(paths), LOG_SYNC_INTERVAL) {
        return;
    }
    match atomic::sync_file_data(&paths.events_log) {
        Ok(()) => touch_stamp(&log_sync_stamp(paths)),
        Err(atomic::AtomicErr::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => warn!(error = %err, "event-log group sync failed; the next write retries"),
    }
}
