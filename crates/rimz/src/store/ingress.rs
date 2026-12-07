//! Hook ingress frames and the drainer's boot-aware byte cursor.
//!
//! Appends share the blocking ingress lock, cursor writes the workspace lock. Length snapshots and
//! truncation take ingress exclusively; truncation holds both, workspace then ingress. Ingress is
//! pending work, separate from the event log that readers fold; only a fully applied and unclaimed
//! tail may be truncated.
//!
//! Known same-boot claims and applications are cache-class; unknown boots keep
//! durable cursor writes. Other-boot frames are dropped before application.
//! Skips, drops and the reset after synced truncation are cache-class too.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic;
use crate::disk::lock::{SharedAppendLock, WorkspaceLock};
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, EventId};

use super::event_log::{self, EventLogErr, LogExtent};
use super::snapshot::HookDrainLag;

const CURSOR_VERSION: u32 = 1;

pub(crate) struct DrainerStop {
    _spawn: WorkspaceLock,
    _lifetime: WorkspaceLock,
}

pub(crate) fn stop_drainer(runtime: &RuntimePaths) -> Result<DrainerStop, EventLogErr> {
    use crate::disk::lock::{LOCK_TIMEOUT, LockErr};
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let spawn = WorkspaceLock::acquire(&runtime.hook_drainer_spawn_lock())
        .map_err(|error| io_error(&runtime.hook_drainer_spawn_lock(), io::Error::other(error)))?;
    let path = runtime.hook_drainer_lock();
    let started = Instant::now();
    let lifetime = loop {
        if let Some(lock) = WorkspaceLock::try_acquire(&path)
            .map_err(|error| io_error(&path, io::Error::other(error)))?
        {
            break lock;
        }
        let remaining = LOCK_TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(io_error(
                &path,
                io::Error::other(LockErr::Timeout {
                    path: path.clone(),
                    waited: started.elapsed(),
                }),
            ));
        }
        if let Ok(mut stream) = UnixStream::connect(runtime.hook_drainer_socket_path()) {
            stream
                .set_write_timeout(Some(Duration::from_millis(200)))
                .map_err(|error| io_error(&runtime.hook_drainer_socket_path(), error))?;
            let request = serde_json::json!({"through": 0, "reply_for": null, "stop": true});
            let _ = writeln!(stream, "{request}");
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining));
    };
    Ok(DrainerStop {
        _spawn: spawn,
        _lifetime: lifetime,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookIngress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    pub schema_version: String,
    pub event_id: EventId,
    pub ts: Timestamp,
    pub source: AgentKind,
    pub event: Option<String>,
    pub payload: String,
    pub cwd: PathBuf,
    pub hook_pid: u32,
    pub env: BTreeMap<String, String>,
    /// The smart-compaction reminder rung this hook claimed and attached, for the apply side to
    /// record. Older binaries ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_compact_claim: Option<crate::store::event::SoftCompactClaim>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainCursor {
    pub version: u32,
    pub applied: u64,
    pub claimed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_event_id: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_event_id: Option<EventId>,
    pub log_extent_at_claim: LogExtent,
    /// Frames the applied offset has moved past since the log was last
    /// truncated, applied, skipped and dropped alike. An older drainer drops
    /// it, a truncation resets it to zero, and a reset clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_frames: Option<u64>,
}

impl Default for HookDrainCursor {
    fn default() -> Self {
        Self {
            version: CURSOR_VERSION,
            applied: 0,
            claimed: 0,
            applied_event_id: None,
            claimed_event_id: None,
            log_extent_at_claim: LogExtent {
                generation: 0,
                offset: 0,
            },
            applied_frames: None,
        }
    }
}

/// Append a hook frame while the caller shares `paths.hook_ingress_lock`, returning the log length
/// after it (possibly including concurrent appends).
#[must_use = "durability barrier; check the result"]
pub fn append(
    paths: &StatePaths,
    frame: &HookIngress,
    _lock: &SharedAppendLock,
) -> Result<u64, EventLogErr> {
    event_log::append(&paths.hook_ingress_log, frame)?;
    log_len(paths)
}

/// Read frames through an ingress-locked length snapshot, returning the last complete offset;
/// torn-tail and middle-corruption rules match the event log. The drainer holds the workspace lock
/// to exclude truncation while reading, but releases the ingress lock before parsing.
pub fn read_from_offset(
    paths: &StatePaths,
    start: u64,
) -> Result<(Vec<(HookIngress, u64)>, u64), EventLogErr> {
    let through = {
        let _lock = WorkspaceLock::acquire(&paths.hook_ingress_lock)
            .map_err(|error| io_error(&paths.hook_ingress_lock, io::Error::other(error)))?;
        log_len(paths)?
    };
    let mut frames = Vec::new();
    let end = event_log::visit_records_through_offset(
        &paths.hook_ingress_log,
        start,
        through,
        |frame, end| {
            frames.push((frame, end));
        },
    )?;
    Ok((frames, end))
}

/// Repair and read pending ingress while holding workspace, then exclusive ingress. Corrupt
/// terminated rows retain their offsets and become skipped records; an unterminated tail is cut
/// before application.
pub fn repair_and_read(
    paths: &StatePaths,
    start: u64,
    _workspace: &WorkspaceLock,
    wait: std::time::Duration,
    diag: &crate::diag::DiagSink,
) -> Result<Vec<(Option<HookIngress>, u64)>, EventLogErr> {
    use crate::diag::record::DiagEvent;

    let _ingress = WorkspaceLock::acquire_with_timeout(&paths.hook_ingress_lock, wait)
        .map_err(|error| io_error(&paths.hook_ingress_lock, io::Error::other(error)))?;
    let mut records = Vec::new();
    for (at, terminated, bytes) in event_log::frame::read_rows(&paths.hook_ingress_log, start)? {
        let end = at + bytes.len() as u64 + u64::from(terminated);
        if !terminated {
            atomic::truncate_file(&paths.hook_ingress_log, at)?;
            diag.emit(DiagEvent::HookIngressTruncated { start: at, end });
            break;
        }
        match event_log::frame::decode_record(at, terminated, &bytes) {
            Ok(frame) => records.push((Some(frame), end)),
            Err(error) if error.is_corruption() => {
                let fused = fused_frame(at, &bytes);
                diag.emit(DiagEvent::HookIngressSkipped {
                    start: at,
                    end: fused.as_ref().map_or(end, |(start, _)| *start),
                    error: error.to_string(),
                });
                records.push((fused.map(|(_, frame)| frame), end));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(records)
}

/// The whole frame a later appender wrote straight after a torn one, which shares its line.
fn fused_frame(at: u64, row: &[u8]) -> Option<(u64, HookIngress)> {
    (1..row.len())
        .filter(|&start| row[start].is_ascii_digit())
        .find_map(|start| {
            let start_at = at + start as u64;
            let frame = event_log::frame::decode_record(start_at, true, &row[start..]).ok()?;
            Some((start_at, frame))
        })
}

/// A missing cursor or one whose offsets no longer end at the recorded frame IDs starts at zero;
/// malformed or unsupported cursors remain errors.
pub fn read_cursor(paths: &StatePaths) -> Result<HookDrainCursor, EventLogErr> {
    Ok(read_valid_cursor(paths)?.unwrap_or_default())
}

/// The cursor as recorded, `None` where [`read_cursor`] would reset it to zero.
fn read_valid_cursor(paths: &StatePaths) -> Result<Option<HookDrainCursor>, EventLogErr> {
    let path = &paths.hook_drain_cursor;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(HookDrainCursor::default()));
        }
        Err(source) => return Err(io_error(path, source)),
    };
    let cursor: HookDrainCursor =
        serde_json::from_slice(&bytes).map_err(atomic::AtomicErr::Json)?;
    if cursor.version != CURSOR_VERSION {
        return Err(io_error(
            path,
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported hook drain cursor version {}", cursor.version),
            ),
        ));
    }
    let len = log_len(paths)?;
    if cursor.applied > len || cursor.claimed > len {
        return Ok(None);
    }
    for (end, expected_id) in [
        (cursor.applied, &cursor.applied_event_id),
        (cursor.claimed, &cursor.claimed_event_id),
    ] {
        if end == 0 {
            if expected_id.is_some() {
                return Ok(None);
            }
            continue;
        }
        let Some((at, bytes)) = event_log::frame::read_row_ending_at(&paths.hook_ingress_log, end)?
        else {
            return Ok(None);
        };
        let id = match event_log::frame::decode_record::<HookIngress>(at, true, &bytes) {
            Ok(frame) => Some(frame.event_id),
            Err(error) if error.is_corruption() => {
                fused_frame(at, &bytes).map(|(_, frame)| frame.event_id)
            }
            Err(error) => return Err(error),
        };
        if *expected_id != id {
            return Ok(None);
        }
    }
    Ok(Some(cursor))
}

/// Whether hook ingress holds unapplied bytes past the applied cursor, read
/// without taking any lock. An error (unreadable cursor or metadata) or a
/// concurrent truncation between reads (`len != cursor.applied`) lets
/// fail-closed callers drain or hold instead of trusting a potentially stale
/// snapshot.
pub fn has_pending_ingress(paths: &StatePaths) -> Result<bool, EventLogErr> {
    let cursor = read_cursor(paths)?;
    let len = log_len(paths)?;
    Ok(len != cursor.applied)
}

/// The frames past the applied cursor, read without taking the ingress lock (used by
/// `harness::run::settle_stranded_park` so polling checks do not contend with feed appends).
/// An append in flight is missed and a truncation racing the read can fail it, so a caller reads
/// an error as frames pending.
pub fn peek_pending(paths: &StatePaths) -> Result<Vec<HookIngress>, EventLogErr> {
    let start = read_cursor(paths)?.applied;
    let mut frames = Vec::new();
    event_log::visit_records_through_offset(
        &paths.hook_ingress_log,
        start,
        log_len(paths)?,
        |frame, _| frames.push(frame),
    )?;
    Ok(frames)
}

/// When the oldest unapplied frame was fed, beside the cursor's frame count.
/// Takes no lock and reads that one frame whatever the backlog. A frame that
/// cannot be dated (torn, corrupt, or behind a cursor [`read_cursor`] would
/// reset) reads as no lag.
pub fn drain_lag(paths: &StatePaths) -> Result<Option<HookDrainLag>, EventLogErr> {
    let Some(cursor) = read_valid_cursor(paths)? else {
        return Ok(None);
    };
    let Some(row) =
        event_log::frame::read_row_starting_at(&paths.hook_ingress_log, cursor.applied)?
    else {
        return Ok(None);
    };
    let Ok(frame) = event_log::frame::decode_record::<HookIngress>(cursor.applied, true, &row)
    else {
        return Ok(None);
    };
    Ok(Some(HookDrainLag {
        since: frame.ts,
        applied_frames: cursor.applied_frames,
    }))
}

/// Publish the cursor durably while the caller holds `paths.workspace_lock`.
/// The drainer uses this for claims and applications without a known matching boot.
#[must_use = "durability barrier; check the result"]
pub fn write_cursor(
    paths: &StatePaths,
    cursor: &HookDrainCursor,
    _lock: &WorkspaceLock,
) -> Result<(), EventLogErr> {
    let path = &paths.hook_drain_cursor;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
    }
    atomic::write_temp_then_rename(path, cursor)?;
    Ok(())
}

/// Publish a cursor that is safe to lose, without fsync, under the workspace lock.
#[must_use = "atomicity barrier; check the result"]
pub(crate) fn write_cursor_cache(
    paths: &StatePaths,
    cursor: &HookDrainCursor,
    _lock: &WorkspaceLock,
) -> Result<(), EventLogErr> {
    atomic::write_temp_then_rename_cache(&paths.hook_drain_cursor, cursor)?;
    Ok(())
}

/// Truncate in place with fdatasync, then reset the cursor cache-class under the
/// workspace lock, acquiring ingress second. Only `applied == claimed == len`
/// permits truncation; empty or unfinished logs return `false`.
#[must_use = "durability barrier; check the result"]
pub fn truncate_drained(paths: &StatePaths, lock: &WorkspaceLock) -> Result<bool, EventLogErr> {
    let _ingress = WorkspaceLock::acquire(&paths.hook_ingress_lock)
        .map_err(|error| io_error(&paths.hook_ingress_lock, io::Error::other(error)))?;
    let len = log_len(paths)?;
    if len == 0 {
        return Ok(false);
    }
    let cursor = read_cursor(paths)?;
    if cursor.applied != len || cursor.claimed != len {
        return Ok(false);
    }
    atomic::truncate_file(&paths.hook_ingress_log, 0)?;
    // Only the counting drainer truncates, so a drained log restarts the count
    // at zero, and a backlog that builds next reads a rate of 0 frames per
    // second rather than no rate.
    let reset = HookDrainCursor {
        applied_frames: Some(0),
        ..HookDrainCursor::default()
    };
    write_cursor_cache(paths, &reset, lock)?;
    Ok(true)
}

fn log_len(paths: &StatePaths) -> Result<u64, EventLogErr> {
    match fs::metadata(&paths.hook_ingress_log) {
        Ok(metadata) => Ok(metadata.len()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(source) => Err(io_error(&paths.hook_ingress_log, source)),
    }
}

fn io_error(path: &Path, source: io::Error) -> EventLogErr {
    EventLogErr::Io {
        path: path.to_path_buf(),
        source,
    }
}

mod sampler;
#[cfg(test)]
mod tests;

pub use sampler::{admit_sampled, clear_sampled, record_sampled};
