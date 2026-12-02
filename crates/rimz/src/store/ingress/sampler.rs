//! Runtime-cache sampler for high-rate tool hook frames.
//!
//! Each `(kind, session)` keeps one cache-class timestamp file per sampling
//! class under `RuntimePaths::live_path("hook-sample")`. A sampled frame writes
//! only its own class entry before queueing, and a classless frame removes
//! every class entry for the session after queueing. Every error fails open so
//! sampling never affects hook exit codes or stdout.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::disk::atomic;
use crate::disk::paths::RuntimePaths;
use crate::ids::AgentKind;
use crate::store::sidecar;

const SAMPLE_DIR: &str = "hook-sample";

#[derive(Serialize, Deserialize)]
struct SampleEntry {
    queued_at: Timestamp,
}

fn session_dir(runtime: &RuntimePaths, kind: &AgentKind, session: &str) -> PathBuf {
    runtime
        .live_path(SAMPLE_DIR)
        .join(sidecar::digest(kind.as_str(), session))
}

fn entry_path(runtime: &RuntimePaths, kind: &AgentKind, session: &str, class: &str) -> PathBuf {
    session_dir(runtime, kind, session).join(format!("{}.json", sidecar::digest("class", class)))
}

fn is_within_window(queued_at: Timestamp, now: Timestamp, window: Duration) -> bool {
    if now < queued_at {
        return false;
    }
    let Ok(window) = SignedDuration::try_from(window) else {
        return false;
    };
    now.duration_since(queued_at) < window
}

fn write_entry(path: &Path, now: Timestamp) {
    if let Err(error) = atomic::write_temp_then_rename_cache(path, &SampleEntry { queued_at: now })
    {
        debug!(%error, path = %path.display(), "hook sampler: failed to write class entry");
    }
}

/// Whether a sampled frame of `class` in `(kind, session)` should be queued at
/// `now` under `window`. When admitted, records `now` for `class` before
/// returning `true`.
pub fn admit_sampled(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    session: &str,
    class: &str,
    now: Timestamp,
    window: Duration,
) -> bool {
    let path = entry_path(runtime, kind, session, class);
    if !window.is_zero()
        && let Ok(bytes) = fs::read(&path)
        && let Ok(entry) = serde_json::from_slice::<SampleEntry>(&bytes)
        && is_within_window(entry.queued_at, now, window)
    {
        return false;
    }
    write_entry(&path, now);
    true
}

/// Record a queued sampled frame's timestamp for `class` in `(kind, session)`
/// without shedding it (for example when the frame carries a reminder claim).
pub fn record_sampled(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    session: &str,
    class: &str,
    now: Timestamp,
) {
    let path = entry_path(runtime, kind, session, class);
    write_entry(&path, now);
}

/// Clear every sampled class entry for `(kind, session)` after a classless
/// frame is queued.
pub fn clear_sampled(runtime: &RuntimePaths, kind: &AgentKind, session: &str) {
    let dir = session_dir(runtime, kind, session);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            debug!(%error, path = %dir.display(), "hook sampler: failed to read session dir");
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Err(error) = fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
        {
            debug!(%error, path = %path.display(), "hook sampler: failed to remove class entry");
        }
    }
    let _ = fs::remove_dir(&dir);
}
